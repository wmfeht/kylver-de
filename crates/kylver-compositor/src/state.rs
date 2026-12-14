//! Shared Smithay Wayland protocol state wired to [`kylver_core`].

use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{BufRead, BufReader, Write},
    os::unix::{
        io::{AsFd, OwnedFd},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use kylver_core::{
    Action, AudioAction, BrightnessAction, BrightnessTarget, CloseOverviewMode,
    CompositorState as CoreState, DEFAULT_OVERVIEW_LABEL_GAP, DpmsMode, Effect, GesturePhase,
    KeyChord, KeyModifiers, MediaAction, NotificationAction, OVERVIEW_FILTER_HUD_INSET, OutputId,
    OutputInsets, OverviewDirection, OverviewItemId, Rect, ResizeEdges, Size, SpringConfig,
    SpringReconciler, StashSuspendState, WindowDecorationContext, WindowId, WindowPose,
    hit_test_card_or_label_scrolled,
};
use kylver_gpu::{
    CaptureDmabufFormat, ClientBufferId, DrmFormatModifier, PanelId, ScanoutFormatModifier,
    capture_dmabuf_formats_from_modifiers,
};
use kylver_luau::{
    DecorationPluginRegistry, FocusPolicy, KeybindOverrides, LayoutPluginRegistry, PluginWatcher,
    WorkflowContext, WorkflowRegistry, WorkspaceLayoutConfig,
};
use kylver_protocol::{
    ipc::{
        AppCatalogWireEntry, CaptureAction, CaptureAudioMode, CaptureEventPayload,
        CaptureOverlayMode, CaptureTarget, CompositorSnapshot, CursorSnapshot, InputDeviceSummary,
        InputSnapshot, KeyboardLayoutSnapshot, KeyboardLockState, NightLightCommand,
        NightLightSnapshot, OutputSummary, OverviewSnapshot, WindowSummary, WorkspaceSnapshot,
    },
    wayland::server::{
        kylver_rune_surface_manager_v1::KylverRuneSurfaceManagerV1,
        kylver_shell_manager_v1::{
            KeyboardInteractivity, KylverShellManagerV1, PanelLayer, PanelRole,
        },
    },
};
use kylver_ssd::{DEFAULT_LABEL_HEIGHT, SsdEngine, hit_test_tab_segment, quantize_label_width};
use kylver_tokens::{
    DEFAULT_SCROLL_FACTOR, InputConfig, InputConfigOverride, InputConfigSnapshot, InputConfigStore,
    KeyboardConfig, MAX_SCROLL_FACTOR, MIN_SCROLL_FACTOR, ThemeOverride, ThemeSnapshot, ThemeStore,
    WallpaperEntry, WallpaperFit, discover_wallpapers_in_dirs, is_supported_wallpaper_path,
};
use smithay::{
    backend::{
        allocator::{Format, dmabuf::Dmabuf},
        drm::DrmDeviceFd,
        input::{
            AbsolutePositionEvent, Axis, AxisSource, ButtonState, Device, Event, GestureBeginEvent,
            GestureEndEvent, GesturePinchUpdateEvent, GestureSwipeUpdateEvent, InputBackend,
            InputEvent, KeyState, KeyboardKeyEvent, Keycode, PointerAxisEvent, PointerButtonEvent,
            PointerMotionEvent, ProximityState, Switch, SwitchState, SwitchToggleEvent,
            TabletToolButtonEvent, TabletToolDescriptor, TabletToolEvent, TabletToolProximityEvent,
            TabletToolTipEvent, TabletToolTipState, TouchEvent, TouchSlot,
        },
        renderer::{
            sync::Fence,
            utils::{on_commit_buffer_handler, with_renderer_surface_state},
        },
    },
    delegate_compositor, delegate_content_type, delegate_cursor_shape, delegate_dmabuf,
    delegate_drm_syncobj, delegate_foreign_toplevel_list, delegate_fractional_scale,
    delegate_idle_inhibit, delegate_output, delegate_pointer_constraints,
    delegate_pointer_gestures, delegate_presentation, delegate_relative_pointer, delegate_seat,
    delegate_shm, delegate_single_pixel_buffer, delegate_viewporter, delegate_xdg_activation,
    delegate_xdg_decoration, delegate_xdg_dialog, delegate_xdg_shell, delegate_xdg_system_bell,
    delegate_xwayland_keyboard_grab, delegate_xwayland_shell,
    desktop::{
        PopupKeyboardGrab, PopupKind, PopupManager, PopupPointerGrab, PopupUngrabStrategy,
        find_popup_root_surface, utils::under_from_surface_tree,
    },
    input::{
        Seat, SeatHandler, SeatState,
        keyboard::{
            FilterResult, KeyboardHandle, KeyboardTarget, Keysym, KeysymHandle, Layout, LedState,
            ModifiersState, XkbConfig, xkb,
        },
        pointer::{
            AxisFrame, ButtonEvent, CursorImageStatus, Focus,
            GestureHoldBeginEvent as PointerGestureHoldBeginEvent,
            GestureHoldEndEvent as PointerGestureHoldEndEvent,
            GesturePinchBeginEvent as PointerGesturePinchBeginEvent,
            GesturePinchEndEvent as PointerGesturePinchEndEvent,
            GesturePinchUpdateEvent as PointerGesturePinchUpdateEvent,
            GestureSwipeBeginEvent as PointerGestureSwipeBeginEvent,
            GestureSwipeEndEvent as PointerGestureSwipeEndEvent,
            GestureSwipeUpdateEvent as PointerGestureSwipeUpdateEvent, MotionEvent, PointerHandle,
            RelativeMotionEvent,
        },
        touch::{
            DownEvent as TouchDownEventData, MotionEvent as TouchMotionEventData, TouchHandle,
            TouchTarget, UpEvent as TouchUpEventData,
        },
    },
    output::Output,
    reexports::{
        calloop::LoopHandle,
        wayland_protocols::{
            wp::{
                content_type::v1::server::wp_content_type_v1,
                tablet::zv2::server::{
                    zwp_tablet_manager_v2::{self, ZwpTabletManagerV2},
                    zwp_tablet_seat_v2::{self, ZwpTabletSeatV2},
                    zwp_tablet_tool_v2::ZwpTabletToolV2,
                    zwp_tablet_v2::ZwpTabletV2,
                },
            },
            xdg::{
                decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
                shell::server::xdg_toplevel,
            },
        },
        wayland_protocols_wlr::{
            gamma_control::v1::server::zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1,
            output_management::v1::server::zwlr_output_manager_v1::ZwlrOutputManagerV1,
            screencopy::v1::server::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, Resource,
            backend::{ClientData, ClientId, DisconnectReason, ObjectId},
            delegate_dispatch, delegate_global_dispatch,
            protocol::{
                wl_buffer, wl_data_device_manager::DndAction, wl_data_source::WlDataSource,
                wl_output, wl_seat, wl_surface::WlSurface,
            },
        },
    },
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Serial},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            BufferAssignment, CompositorClientState, CompositorHandler, CompositorState,
            SubsurfaceCachedState, SurfaceAttributes, SurfaceData, TraversalAction, add_blocker,
            add_pre_commit_hook, get_parent, with_states, with_surface_tree_downward,
        },
        content_type::{ContentTypeState, ContentTypeSurfaceCachedState},
        cursor_shape::CursorShapeManagerState,
        dmabuf::{DmabufFeedback, DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        drm_syncobj::{
            DrmSyncPointSource, DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState,
        },
        foreign_toplevel_list::{ForeignToplevelListHandler, ForeignToplevelListState},
        fractional_scale::{
            FractionalScaleHandler, FractionalScaleManagerState, with_fractional_scale,
        },
        idle_inhibit::IdleInhibitManagerState,
        output::{OutputHandler, OutputManagerState},
        pointer_constraints::{
            PointerConstraint, PointerConstraintsHandler, PointerConstraintsState,
            with_pointer_constraint,
        },
        pointer_gestures::PointerGesturesState,
        presentation::{PresentationFeedbackCachedState, PresentationState},
        relative_pointer::RelativePointerManagerState,
        seat::WaylandFocus,
        security_context::{SecurityContext, SecurityContextListenerSource, SecurityContextState},
        selection::{
            SelectionHandler, SelectionSource, SelectionTarget,
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
                default_action_chooser, set_data_device_focus,
            },
            ext_data_control::DataControlState as ExtDataControlState,
            primary_selection::{
                PrimarySelectionHandler, PrimarySelectionState, set_primary_focus,
            },
            wlr_data_control::DataControlState as WlrDataControlState,
        },
        shell::xdg::{
            PopupSurface, PositionerState, SurfaceCachedState, ToplevelSurface, XdgShellHandler,
            XdgShellState, XdgToplevelSurfaceData,
            decoration::{XdgDecorationHandler, XdgDecorationState},
            dialog::{XdgDialogHandler, XdgDialogState},
        },
        shm::{ShmHandler, ShmState},
        single_pixel_buffer::{SinglePixelBufferState, get_single_pixel_buffer},
        tablet_manager::{
            TabletDescriptor, TabletManagerState, TabletSeatHandler, TabletSeatTrait,
            TabletSeatUserData, TabletToolHandle, TabletToolUserData, TabletUserData,
        },
        viewporter::{ViewportCachedState, ViewporterState},
        xdg_activation::{
            XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
        },
        xdg_system_bell::{XdgSystemBellHandler, XdgSystemBellState},
        xwayland_keyboard_grab::XWaylandKeyboardGrabState,
        xwayland_shell::XWaylandShellState,
    },
    xwayland::{X11Surface, X11Wm, XWaylandClientData, xwm::XwmId},
};
use tracing::{debug, info, warn};

use crate::{
    capture::{CaptureActionOutcome, CaptureManager},
    data_control::ClipboardPersistenceStore,
    focus::FocusTarget,
    foreign_toplevel::ForeignToplevelRegistry,
    gamma_control::{ColorControlArbiter, GammaControlState, OutputColorPlan, PendingGammaUpdate},
    idle::IdleTracker,
    image_capture::ImageCopyCaptureManager,
    ime::{ImeKeyRouting, ImeState},
    monitors::{MonitorConfigStore, PendingOutputChange, SavedMonitorConfig, TearingPolicy},
    night_light::NightLightManager,
    output_management::{self, OutputManagementState},
    output_registry::{ManagedOutput, OutputRegistry},
    perf::PerfMonitor,
    presentation::{
        CLOCK_MONOTONIC_ID, LastVBlankSample, TearingControlState, surface_content_type,
    },
    rune_surface::{RuneSurfaceRecord, RuneSurfaceState},
    security_context::{
        GuardedSecurityContextSource, MAX_SECURITY_CONTEXT_LISTENERS,
        MAX_SECURITY_CONTEXT_LISTENERS_PER_CLIENT, SecurityContextRegistry,
        can_view_privileged_desktop,
    },
    session_lock::SessionLockRuntime,
    shell_protocol::{ShellPanelRecord, ShellProtocolState, panel_layer_rank},
    shell_supervisor::{ShellOwnershipMode, SupervisorStatus},
    stash::{
        OverviewConfig, StashConfig, StashEvalDecision, StashSuspendManager, StashWindowContext,
        open_pidfd,
    },
    syncobj::{
        SyncobjInitStatus, build_vulkan_dmabuf_feedback, clear_surface_sync_points,
        evaluate_syncobj_readiness, snapshot_surface_sync_points,
        surface_has_unsignaled_acquire_point,
    },
    theme_watch::ThemeWatcher,
    xkb_state::XkbRuntimeState,
    xwayland::{ManagedWindow, XWaylandScaleMode},
};

pub use crate::syncobj::{SurfaceSyncPoints, vulkan_dmabuf_formats};

/// Minimum number of workspace slots included in [`CompositorSnapshot`] broadcasts.
const MIN_WORKSPACE_SLOTS: u32 = 5;

/// Minimum elapsed time between accepted `xdg_system_bell_v1::ring` requests per client (or for
/// unattributed / global visual bell pulses) to prevent bell storms from misbehaving clients.
pub const BELL_MIN_INTERVAL: Duration = Duration::from_millis(150);

/// Maximum window after an overview `xdg_toplevel::close` request during which a transient modal
/// dialog (`xdg_toplevel::set_parent`) or `xdg_activation_v1` request triggers automatic
/// `"Save changes?"` modal rescue out of overview/Stash.
const OVERVIEW_CLOSE_RESCUE_WINDOW: Duration = Duration::from_secs(10);

/// Visual decay duration for a compositor visual bell pulse.
pub const VISUAL_BELL_DURATION: Duration = Duration::from_millis(180);

/// Maximum parent/child traversal depth when resolving transitive `xdg_dialog_v1` modal chains
/// (protects against pathological or cyclic parent graphs).
const MAX_MODAL_CHAIN_DEPTH: usize = 32;

/// Maximum number of active per-client entries retained in the system bell rate-limit map.
const MAX_BELL_RATE_LIMIT_CLIENTS: usize = 256;

/// Classification of the `wl_surface::attach` buffer assignment pending on the current commit,
/// recorded in a pre-commit hook before `pending` merges into `current`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum PendingBufferCommitKind {
    #[default]
    None,
    NewBuffer,
    Removed,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct PendingCommitInfo {
    kind: PendingBufferCommitKind,
    visual_dirty: bool,
    input_region_changed: bool,
}

#[derive(Debug, Default)]
struct PendingCommitBufferFlag {
    commits: Mutex<VecDeque<PendingCommitInfo>>,
}

/// Per-surface tracked output membership and last-emitted scale/transform preferences stored in
/// Smithay [`SurfaceData::data_map`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceOutputState {
    /// Non-mirrored enabled outputs this surface currently overlaps.
    pub entered: Vec<OutputId>,
    /// Last preferred fractional scale (in 1/120th units) pushed to this surface, or `0` before
    /// the first scale preference is emitted.
    pub last_scale_120: u32,
    /// Last preferred buffer transform quarter-turn (`0..=3`) pushed to this surface, or
    /// `u8::MAX` before the first transform preference is emitted.
    pub last_transform: u8,
}

impl Default for SurfaceOutputState {
    fn default() -> Self {
        Self {
            entered: Vec::new(),
            last_scale_120: 0,
            last_transform: u8::MAX,
        }
    }
}

/// Canonical Wayland `app_id` for the standalone Kylver Desktop Settings application.
pub const SETTINGS_APP_ID: &str = "org.kylver.Settings";

/// Canonical executable name for the standalone Kylver Desktop Settings application.
pub const SETTINGS_BIN_NAME: &str = "kylver-settings";

/// Single-instance Unix socket filename for `kylver-settings`.
const SETTINGS_SOCKET_NAME: &str = "kylver-settings.sock";

/// Bounded timeout for non-blocking background focus pings to `kylver-settings.sock`.
const SETTINGS_SOCKET_TIMEOUT: Duration = Duration::from_millis(250);

/// Outcome of handling a settings launch/focus request in the compositor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsLaunchOutcome {
    /// Focused an already-open `org.kylver.Settings` window and queued an async focus/navigation
    /// message over its single-instance Unix socket.
    Focused {
        /// Stable compositor window ID that received focus.
        window_id: WindowId,
    },
    /// Spawned a new `kylver-settings` process via [`Action::Spawn`].
    Spawned {
        /// Resolved executable path or binary name.
        program: String,
        /// Positional CLI arguments forwarded to `kylver-settings`.
        args: Vec<String>,
    },
}

/// Resolves the `kylver-settings` executable using `KYLVER_SETTINGS_BIN`, a sibling binary next to
/// `std::env::current_exe()`, or falling back to `"kylver-settings"` on `$PATH`.
#[must_use]
pub fn resolve_settings_binary() -> String {
    let env_override = std::env::var("KYLVER_SETTINGS_BIN").ok();
    let current_exe = std::env::current_exe().ok();
    resolve_settings_binary_with(env_override.as_deref(), current_exe.as_deref())
}

/// Deterministic helper backing [`resolve_settings_binary`] for isolated unit tests.
#[must_use]
pub fn resolve_settings_binary_with(
    env_override: Option<&str>,
    current_exe: Option<&Path>,
) -> String {
    if let Some(bin) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return bin.to_owned();
    }
    if let Some(sibling) = current_exe
        .and_then(Path::parent)
        .map(|dir| dir.join(SETTINGS_BIN_NAME))
        .filter(|path| path.is_file())
    {
        return sibling.to_string_lossy().into_owned();
    }
    SETTINGS_BIN_NAME.to_owned()
}

/// Maximum age accepted for an `xdg_activation_v1` token or its originating seat input serial.
pub const MAX_ACTIVATION_TOKEN_AGE: Duration = Duration::from_secs(10);

/// Maximum number of live `xdg_activation_v1` tokens retained concurrently so a malicious client
/// cannot exhaust compositor memory via token spam.
pub const MAX_ACTIVATION_TOKENS: usize = 128;

/// Maximum number of live `xdg_activation_v1` tokens retained concurrently for any single
/// non-shell Wayland client.
pub const MAX_ACTIVATION_TOKENS_PER_CLIENT: usize = 16;

/// Sub-cap on untrusted client tokens within [`MAX_ACTIVATION_TOKENS`] so a coordinated flood of
/// untrusted tokens never starves focused regular clients, trusted shell, or compositor launches.
const MAX_UNTRUSTED_ACTIVATION_TOKENS: usize = MAX_ACTIVATION_TOKENS / 2;

/// Maximum number of recent seat input press serials retained for `xdg_activation_v1` validation.
const MAX_RECENT_INPUT_SERIALS: usize = 32;

/// Creation-time validation verdict stored in [`XdgActivationTokenData::user_data`] by
/// [`XdgActivationHandler::token_created`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivationTokenVerdict {
    /// `true` when the requesting client held valid activation authority at creation time (a
    /// trusted non-sandboxed shell peer, or a currently focused client presenting a recent seat
    /// input serial).
    pub trusted: bool,
}

/// Resolves the single-instance Unix socket path for `kylver-settings`
/// (`$XDG_RUNTIME_DIR/kylver-settings.sock`, falling back to
/// `$TMPDIR/kylver-runtime-<uid>/kylver-settings.sock`).
#[must_use]
pub fn settings_socket_path() -> PathBuf {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    settings_socket_path_with(runtime_dir.as_deref())
}

/// Deterministic helper backing [`settings_socket_path`] for isolated unit tests.
#[must_use]
pub fn settings_socket_path_with(xdg_runtime_dir: Option<&Path>) -> PathBuf {
    settings_socket_path_with_uid(xdg_runtime_dir, rustix::process::geteuid().as_raw())
}

/// Deterministic helper backing [`settings_socket_path`] accepting an explicit effective UID for
/// the private `0700` fallback runtime directory.
#[must_use]
pub fn settings_socket_path_with_uid(xdg_runtime_dir: Option<&Path>, uid: u32) -> PathBuf {
    let non_empty = xdg_runtime_dir.filter(|p| {
        p.to_str()
            .map_or_else(|| !p.as_os_str().is_empty(), |s| !s.trim().is_empty())
    });
    match non_empty {
        Some(dir) => dir.join(SETTINGS_SOCKET_NAME),
        None => kylver_protocol::ipc::private_fallback_runtime_dir_with_uid(uid)
            .join(SETTINGS_SOCKET_NAME),
    }
}

fn send_settings_focus_async(socket_path: PathBuf, page: Option<String>) {
    let _ = std::thread::Builder::new()
        .name("kylver-settings-focus".to_owned())
        .spawn(move || {
            let Ok(mut stream) = UnixStream::connect(&socket_path) else {
                return;
            };
            let _ = stream.set_write_timeout(Some(SETTINGS_SOCKET_TIMEOUT));
            let _ = stream.set_read_timeout(Some(SETTINGS_SOCKET_TIMEOUT));
            let payload = serde_json::json!({
                "op": "focus",
                "page": page,
            });
            let Ok(mut encoded) = serde_json::to_vec(&payload) else {
                return;
            };
            encoded.push(b'\n');
            if stream.write_all(&encoded).is_err() || stream.flush().is_err() {
                return;
            }
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
        });
}

/// Active client-supplied drag-and-drop preview surface and accumulated hotspot offset.
#[derive(Debug, Clone)]
pub struct DndIcon {
    /// Drag preview `wl_surface` supplied to `wl_data_device::start_drag`.
    pub surface: WlSurface,
    /// Accumulated surface attach/offset delta relative to the pointer hotspot.
    pub offset: Point<i32, Logical>,
}

/// Axis latched once an overview 3-finger swipe crosses the deadzone threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwipeAxis {
    Horizontal,
    Vertical,
}

/// Active multi-finger touchpad swipe gesture tracking accumulators and smoothed velocity.
#[derive(Debug, Clone, Copy)]
struct ActiveSwipeGesture {
    fingers: u32,
    accum_dx: f64,
    accum_dy: f64,
    last_time_ms: u32,
    vx: f64,
    vy: f64,
    locked_axis: Option<SwipeAxis>,
}

/// Ownership decision recorded when a multi-finger touchpad gesture begins, ensuring updates and
/// completion events stay routed consistently to either the compositor or the focused Wayland
/// client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveGestureOwner {
    /// Compositor-owned workspace / layout swipe (`config.gestures.workspace_swipe_fingers`).
    CompositorWorkspace,
    /// Compositor-owned overview toggle / pan swipe (`config.gestures.overview_swipe_fingers`).
    CompositorOverview,
    /// Client-owned `zwp_pointer_gesture_swipe_v1` swipe forwarded via [`PointerHandle`].
    ClientSwipe,
    /// Client-owned `zwp_pointer_gesture_pinch_v1` pinch forwarded via [`PointerHandle`].
    ClientPinch,
    /// Client-owned `zwp_pointer_gesture_hold_v1` hold forwarded via [`PointerHandle`].
    ClientHold,
}

/// Originating hardware device context supplied by backend input loops (such as `libinput` on DRM)
/// alongside [`InputEvent`]s.
#[derive(Debug, Clone, PartialEq)]
pub struct InputDeviceContext {
    /// Kernel sysfs device name (e.g. `"event4"`), if known.
    pub sysname: Option<String>,
    /// Effective scroll delta multiplier for this device (clamped to `0.1..=10.0`).
    pub scroll_factor: f64,
    /// Optional Wayland output connector name mapped to this touchscreen or graphics tablet.
    pub mapped_output: Option<String>,
}

impl Default for InputDeviceContext {
    fn default() -> Self {
        Self {
            sysname: None,
            scroll_factor: DEFAULT_SCROLL_FACTOR,
            mapped_output: None,
        }
    }
}

/// Outcome of handling a key press while global overview mode is active.
enum OverviewKeyOutcome {
    Actions(Vec<Action>),
    CloseWindow(WindowId),
    Swallow,
}

/// Ownership tag attached to compositor-managed Wayland selections
/// (`SelectionHandler::SelectionUserData`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionOrigin {
    /// Selection bridged from an active XWayland [`XwmId`] instance.
    XWayland(XwmId),
    /// Selection persisted in-memory by the compositor under a monotonic generation counter.
    CompositorPersisted(u64),
}

/// Per-client Wayland state attached to each connected client.
#[derive(Default)]
pub struct ClientState {
    /// Smithay compositor state tracked per Wayland client.
    pub compositor_state: CompositorClientState,
    /// Whether this Wayland client is the privileged out-of-process `kylver-shell` daemon
    /// allowed to see and bind `kylver_shell_manager_v1`.
    pub is_trusted_shell: bool,
    /// Verified peer PID when authenticated externally via `SO_PEERCRED` in
    /// [`ShellOwnershipMode::ExternalSystemd`] mode.
    pub trusted_shell_pid: Option<i32>,
    /// Optional `wp_security_context_v1` sandbox identity attached to clients accepted over a
    /// security-context listener socket (e.g. Flatpak or container sandboxes).
    pub security_context: Option<SecurityContext>,
    /// Per-client liveness flag set to `true` when [`ClientData::disconnected`] fires, allowing
    /// O(1) lock-free and syscall-free ownership tracking for clipboard persistence.
    disconnected: Arc<std::sync::atomic::AtomicBool>,
}

impl ClientState {
    /// Constructs a privileged [`ClientState`] for a trusted `kylver-shell` connection.
    #[must_use]
    pub fn trusted_shell() -> Self {
        Self {
            compositor_state: CompositorClientState::default(),
            is_trusted_shell: true,
            trusted_shell_pid: None,
            security_context: None,
            disconnected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Constructs a privileged [`ClientState`] for an externally authenticated
    /// `kylver-shell.service` peer identified by `SO_PEERCRED`.
    #[must_use]
    pub fn trusted_external_shell(pid: i32) -> Self {
        Self {
            compositor_state: CompositorClientState::default(),
            is_trusted_shell: true,
            trusted_shell_pid: Some(pid),
            security_context: None,
            disconnected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Constructs a sandboxed [`ClientState`] tagged with a `wp_security_context_v1`
    /// [`SecurityContext`]. Sandboxed clients are never marked as trusted shell peers.
    #[must_use]
    pub fn sandboxed(context: SecurityContext) -> Self {
        Self {
            compositor_state: CompositorClientState::default(),
            is_trusted_shell: false,
            trusted_shell_pid: None,
            security_context: Some(context),
            disconnected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Returns `true` when this client connected through a `wp_security_context_v1` sandboxed
    /// listener socket.
    #[must_use]
    pub const fn is_sandboxed(&self) -> bool {
        self.security_context.is_some()
    }

    /// Returns a shared handle to this client's per-client disconnect flag.
    #[must_use]
    pub(crate) fn disconnect_flag(&self) -> Arc<std::sync::atomic::AtomicBool> {
        Arc::clone(&self.disconnected)
    }
}

/// Returns `true` when `client` is sandboxed via `wp_security_context_v1` or lacks a
/// [`ClientState`] attachment (fail-closed, blocking XWayland and untrusted sockets from
/// privileged Wayland globals).
#[must_use]
pub fn client_is_sandboxed(client: &Client) -> bool {
    client
        .get_data::<ClientState>()
        .is_none_or(ClientState::is_sandboxed)
}

impl ClientData for ClientState {
    fn initialized(&self, client_id: ClientId) {
        debug!(?client_id, "wayland client connected");
    }

    fn disconnected(&self, client_id: ClientId, reason: DisconnectReason) {
        self.disconnected
            .store(true, std::sync::atomic::Ordering::Release);
        if self.is_trusted_shell {
            warn!(
                ?client_id,
                trusted_shell_pid = ?self.trusted_shell_pid,
                ?reason,
                "trusted kylver-shell Wayland client disconnected"
            );
        } else if matches!(reason, DisconnectReason::ProtocolError(_)) {
            warn!(
                ?client_id,
                ?reason,
                "wayland client disconnected due to protocol error"
            );
        } else {
            debug!(?client_id, ?reason, "wayland client disconnected");
        }
    }
}

/// Upper bound on catch-up key-repeat dispatches executed within a single event-loop poll so a
/// transient stall or suspend/resume gap cannot flood `kylver-shell` with a burst of steps.
const MAX_KEY_REPEAT_TICKS_PER_POLL: usize = 8;

/// Active compositor-side auto-repeat schedule for a held repeatable hardware or compositor key
/// (e.g. `XF86AudioRaiseVolume`, `XF86MonBrightnessUp`, `XF86KbdBrightnessUp`, `ResizeFocused`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveKeyRepeat {
    keycode: Keycode,
    chord: KeyChord,
    next_fire: Instant,
    interval: Duration,
}

/// TTL for pending ghost-card launch workspace affinity entries (`15 s`).
const GHOST_LAUNCH_AFFINITY_TTL: Duration = Duration::from_secs(15);
/// Maximum concurrent pending ghost-card launch affinity entries tracked by [`KylverState`].
const MAX_PENDING_GHOST_LAUNCH_AFFINITIES: usize = 16;

/// Short-lived launch affinity recorded when executing [`Effect::LaunchDesktopApp`] so slow-starting
/// applications still map onto the workspace where the user triggered the ghost launch even if the
/// user switches workspaces during startup.
#[derive(Debug, Clone)]
struct PendingGhostLaunchAffinity {
    desktop_id: String,
    app_id: String,
    exec_basename: String,
    target_workspace: u32,
    target_output: OutputId,
    expires_at: Instant,
}

impl PendingGhostLaunchAffinity {
    fn matches_app_id(&self, incoming_app_id: &str) -> bool {
        let needle = incoming_app_id.trim();
        if needle.is_empty() {
            return false;
        }
        let needle_leaf = needle.rsplit('.').next().unwrap_or(needle);
        let check = |cand: &str| {
            let trimmed = cand.trim();
            if trimmed.is_empty() {
                return false;
            }
            if trimmed.eq_ignore_ascii_case(needle) {
                return true;
            }
            let cand_leaf = trimmed.rsplit('.').next().unwrap_or(trimmed);
            !cand_leaf.is_empty()
                && (cand_leaf.eq_ignore_ascii_case(needle)
                    || cand_leaf.eq_ignore_ascii_case(needle_leaf))
        };
        check(&self.app_id) || check(&self.desktop_id) || check(&self.exec_basename)
    }
}

/// Cached desktop application metadata synced from `kylver-shell` over `kylver_shell_v1` v6 for
/// ghost card rendering (icon lookup, display name) and disconnected-shell fallback execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedGhostAppMeta {
    /// Canonical `.desktop` entry ID (e.g. `"org.gimp.GIMP"`).
    pub desktop_id: String,
    /// Localized display name (e.g. `"GIMP"`).
    pub name: String,
    /// Wayland `app_id` / `StartupWMClass`.
    pub app_id: String,
    /// Basename of the `.desktop` executable (e.g. `"gimp"`, `"firefox"`).
    pub exec_basename: String,
    /// Raw `.desktop` `Icon=` name.
    pub icon_name: String,
    /// Resolved absolute path to the PNG/SVG icon file on disk, if available.
    pub icon_path: Option<String>,
    /// Fallback command argv used when `kylver-shell` is disconnected.
    pub exec_argv: Vec<String>,
    /// Whether the `.desktop` entry specifies `Terminal=true`.
    pub terminal: bool,
}

/// Tracks an unmapped Wayland `xdg_toplevel` until its first buffer commit or explicit user move
/// so a subsequent `xdg_toplevel::set_parent` can relocate the child onto its parent's workspace
/// and output while cleanly restoring focus and any temporarily exited fullscreen state on the
/// previously active workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingToplevelPlacement {
    initial_workspace: u32,
    prev_focus: Option<WindowId>,
    exited_fullscreen: Vec<WindowId>,
    prev_last_fullscreen_focus: Option<WindowId>,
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
    /// Sandboxed Luau window decoration pack registry (`kylver.default` by default).
    pub decoration_registry: DecorationPluginRegistry,
    /// Stateful Rune SSD engine (token look cache, spring transitions, Instance compiler).
    pub ssd_engine: SsdEngine,
    /// Set to `true` whenever decoration-relevant window, layout, theme, or plugin state changes.
    pub(crate) decorations_dirty: bool,
    /// Monotonic revision bumped whenever managed window membership, metadata (`app_id`/`title`),
    /// or floating state changes (used by the O(1) `sync_window_decorations` fast-path skip key).
    metadata_revision: u64,
    /// Counts `sync_window_decorations_state` invocations in unit tests.
    #[cfg(test)]
    decoration_sync_count: usize,
    /// Counts `refresh_tab_badge_cache` invocations in unit tests.
    #[cfg(test)]
    tab_badge_refresh_count: usize,
    /// Live `notify` filesystem watcher for `.luau` layout, decoration, and workflow hot-reloads.
    pub plugin_watcher: Option<PluginWatcher>,
    /// Live `notify` filesystem watcher for `~/.config/kylver/keybinds.toml` hot-reloads.
    pub keybinds_watcher: Option<ThemeWatcher>,
    /// Path to persisted per-workspace layout selections (`~/.config/kylver/layouts.toml`).
    workspace_layouts_path: Option<PathBuf>,
    /// Live `notify` filesystem watcher for `~/.config/kylver/layouts.toml` hot-reloads.
    layouts_config_watcher: Option<ThemeWatcher>,
    /// Live `notify` filesystem watcher for layered `theme.toml` and `themes/*.toml` reloads.
    pub theme_watcher: Option<ThemeWatcher>,
    /// Atomic layered TOML theme store shared with control IPC and `kylver_shell_v1`.
    pub theme_store: ThemeStore,
    /// Layered `input.toml` configuration store (keyboard, touchpad, pointer, cursor, gestures,
    /// and per-device overrides).
    pub input_store: InputConfigStore,
    /// Tracks whether [`Self::input_store`] was explicitly injected (e.g. by a hermetic test), so
    /// headless mode without an explicit store stays in-memory and never writes to `~/.config`.
    input_store_explicit: bool,
    /// Live `notify` filesystem watcher for layered `input.toml` hot-reloads.
    pub input_watcher: Option<ThemeWatcher>,
    /// Runtime XKB layout engine, short-code snapshot cache, and held-key tracker for VT hygiene.
    pub xkb_runtime: XkbRuntimeState,
    /// Cached summaries of connected `libinput` devices synchronized from the hardware backend.
    pub device_summaries: Vec<InputDeviceSummary>,
    /// Set to `true` whenever `input.toml` changes so the DRM backend re-applies `libinput`
    /// settings across all connected devices on the next loop tick.
    pub pending_device_reconfig: bool,
    /// Monotonically increasing counter bumped whenever effective `(cursor_theme, cursor_size)`
    /// changes so DRM hardware cursors and software cursor caches reload cleanly.
    pub cursor_generation: u64,
    /// Last effective `(cursor_theme, cursor_size)` applied by [`Self::apply_input_config`].
    last_applied_cursor: (String, u32),
    /// Last normalized [`KeyboardConfig`] applied by [`Self::apply_input_config`].
    last_applied_keyboard: KeyboardConfig,
    /// Per-device resolved scroll speed multipliers keyed by kernel sysname (`"event4"`, ...).
    pub device_scroll_factors: HashMap<String, f64>,
    /// Per-device resolved Wayland output connector mappings keyed by kernel sysname.
    pub device_mapped_outputs: HashMap<String, String>,
    /// Privileged `kylver_shell_v1` protocol server state for out-of-process `kylver-shell`.
    pub shell: ShellProtocolState,
    /// Active shell ownership mode reported in [`CompositorSnapshot`].
    pub shell_ownership_mode: ShellOwnershipMode,
    /// Live shell supervisor state reported in [`CompositorSnapshot`].
    pub shell_supervisor_status: SupervisorStatus,
    /// Cumulative number of compositor-initiated `kylver-shell` restarts in this session.
    pub shell_restart_count: u32,
    /// Cumulative number of compositor-initiated XWayland restarts in this session.
    pub xwayland_restart_count: u32,
    /// Set to `true` when `ControlRequest::ShellRestart` requests an immediate supervised
    /// `kylver-shell` restart in [`ShellOwnershipMode::CompositorOwned`] mode.
    pub pending_shell_restart: bool,
    /// Unprivileged `kylver_rune_surface_v1` protocol server state for standalone GPU-free
    /// `xdg_toplevel` apps rendering via `memfd` Rune rings.
    pub rune_surfaces: RuneSurfaceState,
    /// Native compositor screen/video capture engine and `zwlr_screencopy_manager_v1` state.
    pub capture: CaptureManager,
    /// Modern `ext-image-capture-source-v1` + `ext-image-copy-capture-v1` server state.
    pub image_capture: ImageCopyCaptureManager,
    /// Live presented FPS and compositor process CPU% sampler.
    pub perf: PerfMonitor,
    /// Persisted `~/.config/kylver/monitors.toml` display configuration store.
    pub monitor_store: MonitorConfigStore,
    /// Multi-output registry owning all connected Smithay `wl_output` globals and logical geometry.
    pub outputs: OutputRegistry,
    /// Standard `zwlr_output_management_v1` (v4) protocol server state.
    pub output_management: OutputManagementState,
    /// Standard `zwlr_gamma_control_v1` (v1) protocol server state and queued [`PendingGammaUpdate`]s.
    pub gamma_control: GammaControlState,
    /// Pure Gamma ↔ Night Light arbitration policy evaluator.
    pub color_arbiter: ColorControlArbiter,
    /// Compositor Night Light scheduler, persisted `night_light.toml` store, and toggle ramp.
    pub night_light: NightLightManager,
    /// Last timestamp when a mid-ramp Night Light `CompositorSnapshot` was broadcast to
    /// `kylver-shell` (throttled to ~100ms during the 1200ms toggle ramp).
    last_night_light_snapshot_push: Option<Instant>,
    /// Whether this compositor instance is running in `--backend headless` (no Vulkan/GPU context).
    pub headless_mode: bool,
    /// Monotonic revision bumped whenever compositor snapshot state changes (used by D-Bus sync).
    pub state_revision: u64,
    /// Default top strut inset used when no out-of-process `kylver-shell` panels are mounted.
    pub default_top_inset: i32,
    /// Most recent primary output refresh rate in millihertz (for `OutputSummary`).
    pub last_output_refresh_mhz: i32,
    /// Latest keyboard modifier state (used for `Mod+LeftClick` / `Mod+RightClick` grabs).
    pub modifiers: ModifiersState,
    /// Latest XKB locked modifier flags (`Caps Lock`, `Num Lock`) mirrored into
    /// [`CompositorSnapshot::keyboard_locks`].
    pub keyboard_locks: KeyboardLockState,
    /// Latest XKB keyboard LED state (`Caps Lock`, `Num Lock`, `Scroll Lock`) reported by Smithay.
    led_state: LedState,
    /// Pending XKB keyboard LED state update awaiting application to physical `libinput`
    /// keyboard devices on the DRM backend.
    pending_led_state: Option<LedState>,
    /// Active compositor-side key-repeat timer for a held repeatable hardware/compositor shortcut.
    active_key_repeat: Option<ActiveKeyRepeat>,
    /// Hardware keycodes whose `KeyState::Pressed` event was intercepted by the compositor
    /// (keybind, overview, VT switch, DnD cancel, or locked-session allowlist) so their matching
    /// `KeyState::Released` event is also suppressed instead of leaking to clients.
    suppressed_keys: HashSet<Keycode>,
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
    /// `xdg_wm_dialog_v1` global state for modal dialog hints.
    pub xdg_dialog_state: XdgDialogState,
    /// `xdg_system_bell_v1` global state for client system bell requests.
    pub xdg_system_bell_state: XdgSystemBellState,
    /// `ext_foreign_toplevel_list_v1` global state (filtered to non-sandboxed clients).
    pub foreign_toplevel_list: ForeignToplevelListState,
    /// Registry mapping managed [`WindowId`]s to their `ext_foreign_toplevel_handle_v1` handles.
    pub foreign_toplevels: ForeignToplevelRegistry,
    /// Set of currently modal `xdg_dialog_v1` managed windows.
    pub modal_windows: HashSet<WindowId>,
    /// Newly created unmapped Wayland toplevels eligible for parent-workspace placement on
    /// `xdg_toplevel::set_parent`.
    pending_toplevel_placement: HashMap<WindowId, PendingToplevelPlacement>,
    /// Timestamp of the most recent visual bell pulse (for scene flash and shell hooks).
    pub last_visual_bell: Option<Instant>,
    /// Cumulative number of accepted `xdg_system_bell_v1::ring` requests.
    system_bell_count: u64,
    /// Latest pending system bell notification `(Option<WindowId>)` awaiting shell/audio pickup.
    pending_bell_event: Option<Option<WindowId>>,
    /// Bounded per-client timestamps enforcing [`BELL_MIN_INTERVAL`] rate-limiting.
    bell_last_ring_by_client: HashMap<ClientId, Instant>,
    /// Timestamp of the most recent unattributed (`surface: None`) system bell ring.
    bell_last_unattributed_ring: Option<Instant>,
    /// `wl_shm` global state.
    pub shm_state: ShmState,
    /// `zwp_linux_dmabuf_v1` global state (enabled by GPU-backed backends).
    pub dmabuf_state: DmabufState,
    /// Active `zwp_linux_dmabuf_v1` global handle, destroyed before re-advertising on GPU reset or
    /// software fallback so clients never observe duplicate globals.
    dmabuf_global: Option<DmabufGlobal>,
    /// Renderable 8-bit Linux DRM `(fourcc, modifiers)` formats supported for zero-copy
    /// GPU-to-DMA-BUF screen capture (empty on software Vulkan / headless fallback).
    capture_dmabuf_formats: Vec<CaptureDmabufFormat>,
    /// DRM render/primary node `dev_t` advertised via
    /// `ext_image_copy_capture_session_v1::dmabuf_device` when DMA-BUF capture is available.
    capture_dmabuf_dev_t: Option<u64>,
    /// `wp_linux_drm_syncobj_manager_v1` explicit synchronization state (enabled when both Vulkan
    /// explicit sync and DRM kernel `syncobj_eventfd` are available).
    pub drm_syncobj_state: Option<DrmSyncobjState>,
    /// Queued explicit-sync acquire-point `calloop` sources produced by surface pre-commit hooks.
    pending_syncobj_sources: Vec<(Client, DrmSyncPointSource)>,
    /// `wl_output` / `xdg_output` global state.
    pub output_manager_state: OutputManagerState,
    /// `wl_seat` global state.
    pub seat_state: SeatState<Self>,
    /// `wl_data_device_manager` global state.
    pub data_device_state: DataDeviceState,
    /// `zwp_primary_selection_device_manager_v1` global state (middle-click paste).
    pub primary_selection_state: PrimarySelectionState,
    /// `ext_data_control_manager_v1` global state (gated to unsandboxed clients).
    pub ext_data_control_state: ExtDataControlState,
    /// `zwlr_data_control_manager_v1` global state (gated to unsandboxed clients).
    pub wlr_data_control_state: WlrDataControlState,
    /// Bounded compositor-side clipboard persistence store with `x-kde-passwordManagerHint`
    /// zero-leak protection.
    pub clipboard_persistence: ClipboardPersistenceStore,
    /// Hybrid Window Stash suspension manager (`WaylandSuspended` + `systemd --user`
    /// `FreezeUnit`/`ThawUnit`).
    pub stash: StashSuspendManager,
    /// Cached synced Start Menu app catalog metadata & fallback `exec_argv` keyed by `desktop_id`.
    app_catalog_cache: HashMap<String, CachedGhostAppMeta>,
    /// Short-lived workspace affinities for recently launched overview ghost apps (`15 s` TTL).
    pending_ghost_launches: Vec<PendingGhostLaunchAffinity>,
    /// Newly mapped windows that have not yet received their first non-empty `app_id` (or an
    /// explicit `xdg_activation_v1` routing), eligible once for ghost-launch workspace affinity.
    unrouted_new_windows: HashSet<WindowId>,
    /// Captured `(pid, pidfd)` per native Wayland toplevel window (recorded on `new_toplevel` to
    /// prevent PID-reuse TOCTOU windows between window creation and stashing).
    wayland_window_pidfds: HashMap<WindowId, (u32, OwnedFd)>,
    /// Wayland client currently owning the clipboard (`wl_data_source` / data-control), if any.
    pub(crate) clipboard_owner_client: Option<ClientId>,
    /// Exact Wayland source `ObjectId` backing `clipboard_owner_client`, if known.
    pub(crate) clipboard_owner_source:
        Option<smithay::reexports::wayland_server::backend::ObjectId>,
    /// Wayland client currently owning the primary selection (`zwp_primary_selection_source_v1`),
    /// if any.
    pub(crate) primary_selection_owner_client: Option<ClientId>,
    /// Exact Wayland source `ObjectId` backing `primary_selection_owner_client`, if known.
    pub(crate) primary_selection_owner_source:
        Option<smithay::reexports::wayland_server::backend::ObjectId>,
    /// Transient selection-owner `(ClientId, ObjectId)` captured from the exact Wayland selection
    /// source resource during `SetSelection` / `SetPrimarySelection`.
    pub(crate) pending_selection_owner_client: Option<(
        ClientId,
        smithay::reexports::wayland_server::backend::ObjectId,
    )>,
    /// Recent overview `xdg_toplevel::close` requests tracked for `"Save changes?"` modal rescue.
    pub(crate) recent_overview_close_requests: HashMap<WindowId, Instant>,
    /// Test-only set of windows simulated to have unsignaled `linux-drm-syncobj-v1` acquire points.
    #[cfg(test)]
    pub test_unsignaled_sync_windows: HashSet<WindowId>,
    /// `wp_viewporter` global state (critical for Chromium video/canvas/HiDPI scaling).
    pub viewporter_state: ViewporterState,
    /// `wp_single_pixel_buffer_v1` global state (used heavily by Chromium Ozone solid quads).
    pub single_pixel_buffer_state: SinglePixelBufferState,
    /// `wp_fractional_scale_manager_v1` global state.
    pub fractional_scale_state: FractionalScaleManagerState,
    /// `xdg_activation_v1` global state (focus/link activation across apps).
    pub xdg_activation_state: XdgActivationState,
    /// Bounded ring buffer of recent seat input press serials (`(serial, client_id, timestamp)`)
    /// actually delivered to clients, used to validate `xdg_activation_v1` tokens.
    recent_input_serials: VecDeque<(Serial, ClientId, Instant)>,
    /// `wp_security_context_v1` global state (gated to non-sandboxed clients).
    pub security_context_state: SecurityContextState,
    /// Shared RAII accounting registry bounding live `wp_security_context_v1` listeners.
    pub security_context_registry: SecurityContextRegistry,
    /// Queued error-isolated `wp_security_context_v1` listener sources awaiting registration on
    /// the backend loop.
    pending_security_contexts: Vec<GuardedSecurityContextSource>,
    /// `wp_cursor_shape_manager_v1` global state.
    pub cursor_shape_state: CursorShapeManagerState,
    /// `zwp_relative_pointer_manager_v1` global state (raw mouse deltas for FPS/3D games).
    pub relative_pointer_state: RelativePointerManagerState,
    /// `zwp_pointer_constraints_v1` global state (pointer lock & confinement for games).
    pub pointer_constraints_state: PointerConstraintsState,
    /// `zwp_idle_inhibit_manager_v1` global state.
    pub idle_inhibit_state: IdleInhibitManagerState,
    /// `wp_presentation` global state (`wp_presentation_time`).
    pub presentation_state: PresentationState,
    /// Active POSIX clock ID advertised by `wp_presentation` (`CLOCK_MONOTONIC` = `1` by default,
    /// or `CLOCK_REALTIME` = `0` on legacy DRM drivers).
    presentation_clock_id: u32,
    /// `wp_tearing_control_manager_v1` global state for async page-flip hints.
    pub tearing_control_state: TearingControlState,
    /// `wp_content_type_manager_v1` global state for per-surface content-type hints.
    pub content_type_state: ContentTypeState,
    /// Most recent hardware/nested VBlank `(timestamp, sequence)` recorded per output (consumed by
    /// screen-capture protocols such as `ext_image_copy_capture_frame_v1::presentation_time`).
    last_output_vblanks: HashMap<OutputId, LastVBlankSample>,
    /// Runtime `ext-idle-notify-v1` (v2) notification timers and reference-counted inhibiting
    /// surfaces.
    pub idle_tracker: IdleTracker,
    /// Runtime `ext-session-lock-v1` session tracker, per-output lock surfaces, and locked key
    /// policy.
    pub session_lock: SessionLockRuntime,
    /// Server-side Wayland IME stack state (`zwp_text_input_v3`, `zwp_input_method_v2`,
    /// `zwp_virtual_keyboard_manager_v1`) and tracked candidate popups.
    pub ime: ImeState,
    /// Optional connector name captured from `kylver_shell_manager_v1.set_dpms` while dispatching
    /// `Action::SetDpms`.
    pending_dpms_target_output: Option<String>,
    /// Latest `(powered, optional_output_name)` DPMS transition emitted by `Effect::ApplyDpms` for
    /// hardware/nested backends to consume.
    pending_dpms_apply: Option<(bool, Option<String>)>,
    /// Last `(locked, secure)` tuple broadcast via `kylver_shell_manager_v1.lock_state_changed`.
    last_broadcast_lock_state: (bool, bool),
    /// Last DPMS power state broadcast per output name via `kylver_shell_manager_v1.dpms_changed`.
    last_broadcast_dpms: HashMap<String, bool>,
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
    /// Set by `XWaylandEvent::Error` or `XwmHandler::disconnected` when XWayland needs a
    /// supervised restart.
    pub xwayland_needs_restart: bool,
    /// Policy controlling how XWayland HiDPI client scaling is derived from active output scales.
    pub xwayland_scale_mode: XWaylandScaleMode,
    /// Most recent `Xft.dpi` integer pushed to X11 `RESOURCE_MANAGER` via `xrdb -merge`, used to
    /// avoid redundant child spawns across unrelated output changes.
    pub(crate) last_xwayland_xft_dpi: Option<i32>,
    /// Smithay `xdg_popup` tracker, geometry unconstrainer, and grab manager.
    pub popups: PopupManager,
    /// Primary Wayland seat.
    pub seat: Seat<Self>,
    /// Keyboard handle on the primary seat.
    pub keyboard: KeyboardHandle<Self>,
    /// Pointer handle on the primary seat.
    pub pointer: PointerHandle<Self>,
    /// Multi-touch handle on the primary seat (`wl_touch`).
    pub touch: TouchHandle<Self>,
    /// `zwp_pointer_gestures_v1` global state (swipe, pinch, and hold touchpad gestures).
    pub pointer_gestures_state: PointerGesturesState,
    /// `zwp_tablet_v2` global state (graphics tablet and stylus tools).
    pub tablet_manager_state: TabletManagerState,
    /// Active `wl_touch` contact slots mapped to their hit-tested target on `TouchDown`.
    pub active_touch_points: HashMap<TouchSlot, FocusTarget>,
    /// Surface logical origins associated with active `wl_touch` slots.
    active_touch_origins: HashMap<TouchSlot, Point<f64, Logical>>,
    /// Active touch slots with events not yet finalized by `wl_touch::frame` (used to guarantee
    /// `wl_touch::cancel` delivery after `touch.frame()` in Smithay 0.7).
    touch_unframed_slots: HashSet<TouchSlot>,
    /// Tracks whether at least one lock-surface touch event was delivered since lock entry so
    /// `handle_touch_frame` never forwards stale pre-lock `wl_touch::frame` events to background
    /// clients while locked.
    lock_touch_frame_pending: bool,
    /// Active multi-finger touchpad gesture ownership (compositor vs. focused Wayland client).
    pub active_gesture_owner: Option<ActiveGestureOwner>,
    /// Ref-counted clients currently holding a live `zwp_tablet_seat_v2` object.
    tablet_seat_clients: HashMap<ClientId, usize>,
    /// Tracks whether a synthetic fallback left-mouse button is currently held by a tablet stylus
    /// tip targeting a surface whose client has not bound `zwp_tablet_v2`.
    tablet_fallback_tip_down: bool,
    /// Active synthetic pointer button codes currently pressed via tablet stylus fallback so
    /// releases always match prior presses across surface transitions.
    tablet_fallback_buttons: HashSet<u32>,
    /// Tablet tools currently in proximity so session lock / VT pause can cleanly emit
    /// `proximity_out`.
    active_tablet_tools: Vec<TabletToolDescriptor>,
    /// Current client-requested cursor image status (`Default`, `Named`, `Surface`, `Hidden`).
    pub cursor_status: CursorImageStatus,
    /// Whether a client-initiated Wayland drag-and-drop grab is currently active.
    pub dnd_active: bool,
    /// Active drag-and-drop preview icon surface (if supplied by the drag source client).
    pub dnd_icon: Option<DndIcon>,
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
    /// Surface-local pointer coordinates last delivered to `self.pointer`'s current focus, used
    /// by [`Self::sync_pointer_focus_if_changed`] to avoid redundant `wl_pointer.motion` events
    /// when neither the surface under the cursor nor its surface-local coordinates changed.
    pub(crate) last_pointer_surface_local: Option<Point<f64, Logical>>,
    /// Compositor start instant for Wayland millisecond timestamps.
    pub start_time: Instant,
    /// Set to `true` when the compositor should exit its event loop.
    pub should_quit: bool,
    /// Set to `true` whenever a visible Wayland client commits a visual change or compositor
    /// state changes.
    pub needs_redraw: bool,
    /// Set to `true` when an inactive-workspace window commits a new buffer so the DRM backend can
    /// signal its explicit-sync release point without triggering a full-screen redraw.
    inactive_sync_commit: bool,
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
    /// Whether a right-button drag pan is currently active inside overview mode.
    overview_pan_drag: bool,
    /// Active libinput multi-finger touchpad swipe gesture state.
    active_swipe: Option<ActiveSwipeGesture>,
    /// Cached `(1-based tab index, total tabs)` per `(workspace, window_id)` snapshotted before
    /// overview mode strips per-column `tab_strip` metadata.
    tab_badge_cache: HashMap<(u32, WindowId), (usize, usize)>,
    /// Optional override for the `kylver-settings` single-instance Unix socket path (primarily
    /// for isolated tests; defaults to `$XDG_RUNTIME_DIR/kylver-settings.sock` when `None`).
    pub(crate) settings_socket_override: Option<PathBuf>,
    /// Test-only override for the `kylver-settings` binary path.
    #[cfg(test)]
    pub(crate) settings_bin_override: Option<String>,
    /// Test-only log of `(program, args)` dispatched through [`Effect::SpawnProcess`].
    #[cfg(test)]
    pub(crate) spawned_commands: Vec<(String, Vec<String>)>,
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
        Self::new_with_theme_store(
            display_handle,
            socket_name,
            initial_size,
            track_renderer_buffers,
            layouts_dir,
            workflows_dir,
            active_layout,
            ThemeStore::load_default(),
        )
    }

    /// Initializes Smithay protocol globals and the pure [`kylver_core`] model with an explicit
    /// [`ThemeStore`] (useful for isolated tests or custom theme paths).
    ///
    /// # Errors
    /// Returns an error if adding the XKB keyboard to the primary seat fails.
    #[expect(
        clippy::too_many_arguments,
        reason = "compositor startup wires explicit backend paths and theme store"
    )]
    pub fn new_with_theme_store(
        display_handle: DisplayHandle,
        socket_name: String,
        initial_size: Size,
        track_renderer_buffers: bool,
        layouts_dir: Option<&Path>,
        workflows_dir: Option<&Path>,
        active_layout: Option<&str>,
        theme_store: ThemeStore,
    ) -> anyhow::Result<Self> {
        Self::new_with_config_paths(
            display_handle,
            socket_name,
            initial_size,
            track_renderer_buffers,
            layouts_dir,
            workflows_dir,
            active_layout,
            theme_store,
            None,
            None,
        )
    }

    /// Initializes Smithay protocol globals and the pure [`kylver_core`] model with explicit
    /// theme, `keybinds.toml`, and `kylver-settings` socket paths.
    ///
    /// # Errors
    /// Returns an error if adding the XKB keyboard to the primary seat fails.
    #[expect(
        clippy::too_many_arguments,
        reason = "compositor startup wires explicit backend paths and theme store"
    )]
    pub fn new_with_config_paths(
        display_handle: DisplayHandle,
        socket_name: String,
        initial_size: Size,
        track_renderer_buffers: bool,
        layouts_dir: Option<&Path>,
        workflows_dir: Option<&Path>,
        active_layout: Option<&str>,
        theme_store: ThemeStore,
        keybinds_path: Option<PathBuf>,
        settings_socket_path: Option<PathBuf>,
    ) -> anyhow::Result<Self> {
        let initial_theme = theme_store.snapshot();

        let mut theme_files = Vec::new();
        if let Some(p) = theme_store.system_path() {
            theme_files.push(p.to_path_buf());
        }
        if let Some(p) = theme_store.user_path() {
            theme_files.push(p.to_path_buf());
        }
        if let Some(p) = theme_store.wallpaper_state_path() {
            theme_files.push(p.to_path_buf());
        }
        let theme_watcher = if theme_files.is_empty() && theme_store.themes_dirs().is_empty() {
            None
        } else {
            match ThemeWatcher::new(theme_files, theme_store.themes_dirs().to_vec()) {
                Ok(watcher) => Some(watcher),
                Err(err) => {
                    warn!(error = %err, "failed to initialize theme.toml hot-reload watcher");
                    None
                }
            }
        };

        let layout_roots = LayoutPluginRegistry::default_roots(layouts_dir);
        let layout_registry = LayoutPluginRegistry::discover(layout_roots, active_layout);

        let keybinds_path = keybinds_path.or_else(KeybindOverrides::default_path);
        let workflow_roots = WorkflowRegistry::default_roots(workflows_dir);
        let workflow_registry =
            WorkflowRegistry::discover_with_keybinds_path(workflow_roots, keybinds_path.clone());
        let keybinds_watcher =
            keybinds_path.and_then(|path| match ThemeWatcher::new(vec![path], Vec::new()) {
                Ok(watcher) => Some(watcher),
                Err(err) => {
                    warn!(error = %err, "failed to initialize keybinds.toml hot-reload watcher");
                    None
                }
            });

        let decoration_roots = DecorationPluginRegistry::default_roots(None);
        let decoration_registry = DecorationPluginRegistry::discover(
            decoration_roots,
            Some(&initial_theme.tokens.decoration),
        );
        let ssd_engine = SsdEngine::new(&initial_theme.tokens, initial_theme.revision);

        let mut watch_roots = layout_registry.roots().to_vec();
        watch_roots.extend(workflow_registry.roots().iter().cloned());
        watch_roots.extend(decoration_registry.roots().iter().cloned());
        let plugin_watcher = match PluginWatcher::new(watch_roots) {
            Ok(watcher) => Some(watcher),
            Err(err) => {
                warn!(error = %err, "failed to initialize Luau plugin hot-reload watcher");
                None
            }
        };

        let compositor_state = CompositorState::new_v6::<Self>(&display_handle);
        let xdg_shell_state = XdgShellState::new::<Self>(&display_handle);
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&display_handle);
        let xdg_dialog_state = XdgDialogState::new::<Self>(&display_handle);
        let xdg_system_bell_state = XdgSystemBellState::new::<Self>(&display_handle);
        let foreign_toplevel_list =
            ForeignToplevelListState::new_with_filter::<Self>(&display_handle, |client| {
                !client_is_sandboxed(client)
            });
        let foreign_toplevels = ForeignToplevelRegistry::new();
        let shm_state = ShmState::new::<Self>(
            &display_handle,
            vec![
                smithay::reexports::wayland_server::protocol::wl_shm::Format::Abgr8888,
                smithay::reexports::wayland_server::protocol::wl_shm::Format::Xbgr8888,
            ],
        );
        let dmabuf_state = DmabufState::new();
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&display_handle);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(&display_handle);
        let primary_selection_state = PrimarySelectionState::new::<Self>(&display_handle);
        let ext_data_control_state = ExtDataControlState::new::<Self, _>(
            &display_handle,
            Some(&primary_selection_state),
            |client| !client_is_sandboxed(client),
        );
        let wlr_data_control_state = WlrDataControlState::new::<Self, _>(
            &display_handle,
            Some(&primary_selection_state),
            |client| !client_is_sandboxed(client),
        );
        let clipboard_persistence = ClipboardPersistenceStore::new();
        let viewporter_state = ViewporterState::new::<Self>(&display_handle);
        let single_pixel_buffer_state = SinglePixelBufferState::new::<Self>(&display_handle);
        let fractional_scale_state = FractionalScaleManagerState::new::<Self>(&display_handle);
        let xdg_activation_state = XdgActivationState::new::<Self>(&display_handle);
        let security_context_state =
            SecurityContextState::new::<Self, _>(&display_handle, can_view_privileged_desktop);
        let cursor_shape_state = CursorShapeManagerState::new::<Self>(&display_handle);
        let relative_pointer_state = RelativePointerManagerState::new::<Self>(&display_handle);
        let pointer_constraints_state = PointerConstraintsState::new::<Self>(&display_handle);
        let pointer_gestures_state = PointerGesturesState::new::<Self>(&display_handle);
        let tablet_manager_state = TabletManagerState::new::<Self>(&display_handle);
        let idle_inhibit_state = IdleInhibitManagerState::new::<Self>(&display_handle);
        let presentation_clock_id = CLOCK_MONOTONIC_ID;
        let presentation_state =
            PresentationState::new::<Self>(&display_handle, presentation_clock_id);
        let tearing_control_state = TearingControlState::new::<Self>(&display_handle);
        let content_type_state = ContentTypeState::new::<Self>(&display_handle);
        crate::idle::register_idle_notify_global(&display_handle);
        let idle_tracker = IdleTracker::new();
        crate::session_lock::register_session_lock_global(&display_handle);
        let session_lock = SessionLockRuntime::new();
        let ime = ImeState::new_with_globals(&display_handle);
        let xwayland_shell_state = XWaylandShellState::new::<Self>(&display_handle);
        let xwayland_keyboard_grab_state = XWaylandKeyboardGrabState::new::<Self>(&display_handle);
        let _shell_manager_global =
            display_handle.create_global::<Self, KylverShellManagerV1, ()>(6, ());
        let _rune_surface_manager_global =
            display_handle.create_global::<Self, KylverRuneSurfaceManagerV1, ()>(1, ());
        let _screencopy_global =
            display_handle.create_global::<Self, ZwlrScreencopyManagerV1, ()>(3, ());
        crate::image_capture::register_image_capture_globals(&display_handle);
        let _output_management_global =
            display_handle.create_global::<Self, ZwlrOutputManagerV1, ()>(4, ());
        let _gamma_control_global =
            display_handle.create_global::<Self, ZwlrGammaControlManagerV1, ()>(1, ());
        let popups = PopupManager::default();
        let shell = ShellProtocolState::new();
        let rune_surfaces = RuneSurfaceState::new();
        let capture = CaptureManager::new();
        let image_capture = ImageCopyCaptureManager::new();

        #[cfg(test)]
        let stash = StashSuspendManager::offline(StashConfig::default());
        #[cfg(not(test))]
        let stash = StashSuspendManager::with_systemd(StashConfig::load_default());

        #[cfg(test)]
        let input_store = InputConfigStore::in_memory(InputConfig::default());
        #[cfg(not(test))]
        let input_store = InputConfigStore::load_default();
        let input_watcher = build_input_watcher(&input_store);
        let initial_input_cfg = input_store.snapshot().config;
        let initial_kb_cfg = initial_input_cfg.keyboard.clone().normalized();
        let (raw_initial_cursor_theme, initial_cursor_size) =
            crate::cursor_theme::effective_cursor_config(&initial_input_cfg.cursor);
        let initial_cursor = (
            crate::xwayland::sanitize_cursor_theme(&raw_initial_cursor_theme).to_owned(),
            initial_cursor_size,
        );

        let mut seat = seat_state.new_wl_seat(&display_handle, "seat-0");
        let initial_xkb_options =
            (!initial_kb_cfg.options.is_empty()).then(|| initial_kb_cfg.options.clone());
        let initial_xkb_config = XkbConfig {
            rules: &initial_kb_cfg.rules,
            model: &initial_kb_cfg.model,
            layout: &initial_kb_cfg.layout,
            variant: &initial_kb_cfg.variant,
            options: initial_xkb_options,
        };
        let (keyboard, effective_kb_cfg) = match seat.add_keyboard(
            initial_xkb_config,
            initial_kb_cfg.repeat_delay,
            initial_kb_cfg.repeat_rate,
        ) {
            Ok(kbd) => (kbd, initial_kb_cfg),
            Err(err) => {
                warn!(
                    error = %err,
                    layout = %initial_kb_cfg.layout,
                    variant = %initial_kb_cfg.variant,
                    "failed to compile configured startup XKB keymap; falling back to default"
                );
                let fallback_kb = KeyboardConfig {
                    repeat_delay: initial_kb_cfg.repeat_delay,
                    repeat_rate: initial_kb_cfg.repeat_rate,
                    ..KeyboardConfig::default()
                };
                let kbd = seat
                    .add_keyboard(
                        XkbConfig::default(),
                        fallback_kb.repeat_delay,
                        fallback_kb.repeat_rate,
                    )
                    .map_err(|fallback_err| {
                        anyhow::anyhow!("failed to initialize xkb keyboard: {fallback_err}")
                    })?;
                (kbd, fallback_kb)
            }
        };
        let xkb_runtime = XkbRuntimeState::from_keyboard_handle(&keyboard, effective_kb_cfg);
        let last_applied_keyboard = xkb_runtime.config().clone();
        let initial_led_state = keyboard.led_state();
        let pointer = seat.add_pointer();
        let touch = seat.add_touch();

        let initial_w = u32::try_from(initial_size.width.max(1)).unwrap_or(1);
        let initial_h = u32::try_from(initial_size.height.max(1)).unwrap_or(1);
        let initial_output_info = OutputSummary {
            name: "kylver-0".to_owned(),
            width: initial_w,
            height: initial_h,
            refresh_mhz: 60_000,
            scale_120: 120,
            focused: true,
            x: 0,
            y: 0,
            transform: 0,
            physical_width_mm: 0,
            physical_height_mm: 0,
            internal: false,
            make: "Kylver".to_owned(),
            model: "Virtual".to_owned(),
            description: "Kylver Virtual".to_owned(),
            mirror_of: None,
            available_modes: vec![kylver_protocol::ipc::OutputModeSummary {
                width: initial_w,
                height: initial_h,
                refresh_mhz: 60_000,
            }],
            ..OutputSummary::default()
        };

        let mut outputs = OutputRegistry::new();
        let primary_id = outputs.register_output(&display_handle, initial_output_info);

        let terminal_cmd =
            std::env::var("KYLVER_DEV_TERMINAL").unwrap_or_else(|_| "foot".to_owned());

        let mut core = CoreState::new(initial_size);
        if let Some(primary) = outputs.get(primary_id) {
            let core_spec = primary.to_core_state(1, 1, OutputInsets::default());
            let _ = kylver_core::reduce(&mut core, Action::OutputUpdated(core_spec));
        }
        let available_layouts = layout_registry.ordered_layout_ids();
        let default_layout = layout_registry.active_id().to_owned();
        let _ = kylver_core::reduce(
            &mut core,
            Action::SetAvailableLayouts {
                layouts: available_layouts,
                default_layout,
            },
        );
        let workspace_layouts_path = theme_store
            .user_path()
            .and_then(Path::parent)
            .map(|dir| dir.join("layouts.toml"));
        let layouts_config_watcher = workspace_layouts_path.as_ref().and_then(|path| {
            match ThemeWatcher::new(vec![path.clone()], Vec::new()) {
                Ok(watcher) => Some(watcher),
                Err(err) => {
                    warn!(error = %err, "failed to initialize layouts.toml hot-reload watcher");
                    None
                }
            }
        });
        if let Some(ref path) = workspace_layouts_path {
            match WorkspaceLayoutConfig::load_from_path(path) {
                Ok(cfg) => {
                    let mut restored = cfg.resolve_against(core.available_layouts());
                    if active_layout.is_some() {
                        // Explicit CLI or test `--layout` override takes precedence on workspace 1.
                        restored.remove(&1);
                    }
                    if !restored.is_empty() {
                        let _ =
                            kylver_core::reduce(&mut core, Action::SetWorkspaceLayouts(restored));
                    }
                }
                Err(err) => {
                    warn!(
                        path = %path.display(),
                        error = %err,
                        "failed to load layouts.toml; starting with default workspace layouts"
                    );
                }
            }
        }

        #[cfg(test)]
        let overview_cfg = OverviewConfig::default();
        #[cfg(not(test))]
        let overview_cfg = OverviewConfig::load_default();
        core.set_overview_config(overview_cfg.cell_size, overview_cfg.max_ghost_cards);

        let now = Instant::now();
        let spring_config = SpringConfig {
            workspace_slide_gap: initial_theme.tokens.motion.workspace_slide_gap,
            ..SpringConfig::default()
        };
        let output_management = OutputManagementState::from_registry(&outputs);
        let gamma_control = GammaControlState::new();
        let color_arbiter = ColorControlArbiter;
        let night_light = NightLightManager::load_default();
        Ok(Self {
            core,
            reconciler: SpringReconciler::new(spring_config),
            last_tick: now,
            last_plugin_poll: now,
            layout_registry,
            workflow_registry,
            decoration_registry,
            ssd_engine,
            decorations_dirty: true,
            metadata_revision: 0,
            #[cfg(test)]
            decoration_sync_count: 0,
            #[cfg(test)]
            tab_badge_refresh_count: 0,
            plugin_watcher,
            keybinds_watcher,
            workspace_layouts_path,
            layouts_config_watcher,
            theme_watcher,
            theme_store,
            input_store,
            input_store_explicit: false,
            input_watcher,
            xkb_runtime,
            device_summaries: Vec::new(),
            pending_device_reconfig: false,
            cursor_generation: 0,
            last_applied_cursor: initial_cursor,
            last_applied_keyboard,
            device_scroll_factors: HashMap::new(),
            device_mapped_outputs: HashMap::new(),
            shell,
            shell_ownership_mode: ShellOwnershipMode::Disabled,
            shell_supervisor_status: SupervisorStatus::Disabled,
            shell_restart_count: 0,
            xwayland_restart_count: 0,
            pending_shell_restart: false,
            rune_surfaces,
            capture,
            image_capture,
            perf: PerfMonitor::new(),
            monitor_store: MonitorConfigStore::load_default(),
            outputs,
            output_management,
            gamma_control,
            color_arbiter,
            night_light,
            last_night_light_snapshot_push: None,
            headless_mode: false,
            state_revision: 1,
            default_top_inset: 0,
            last_output_refresh_mhz: 60_000,
            modifiers: ModifiersState::default(),
            keyboard_locks: KeyboardLockState::default(),
            led_state: initial_led_state,
            pending_led_state: None,
            active_key_repeat: None,
            suppressed_keys: HashSet::new(),
            display_handle,
            socket_name,
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            xdg_dialog_state,
            xdg_system_bell_state,
            foreign_toplevel_list,
            foreign_toplevels,
            modal_windows: HashSet::new(),
            pending_toplevel_placement: HashMap::new(),
            last_visual_bell: None,
            system_bell_count: 0,
            pending_bell_event: None,
            bell_last_ring_by_client: HashMap::new(),
            bell_last_unattributed_ring: None,
            shm_state,
            dmabuf_state,
            dmabuf_global: None,
            capture_dmabuf_formats: Vec::new(),
            capture_dmabuf_dev_t: None,
            drm_syncobj_state: None,
            pending_syncobj_sources: Vec::new(),
            output_manager_state,
            seat_state,
            data_device_state,
            primary_selection_state,
            ext_data_control_state,
            wlr_data_control_state,
            clipboard_persistence,
            stash,
            app_catalog_cache: HashMap::new(),
            pending_ghost_launches: Vec::new(),
            unrouted_new_windows: HashSet::new(),
            wayland_window_pidfds: HashMap::new(),
            clipboard_owner_client: None,
            clipboard_owner_source: None,
            primary_selection_owner_client: None,
            primary_selection_owner_source: None,
            pending_selection_owner_client: None,
            recent_overview_close_requests: HashMap::new(),
            #[cfg(test)]
            test_unsignaled_sync_windows: HashSet::new(),
            viewporter_state,
            single_pixel_buffer_state,
            fractional_scale_state,
            xdg_activation_state,
            recent_input_serials: VecDeque::with_capacity(MAX_RECENT_INPUT_SERIALS),
            security_context_state,
            security_context_registry: SecurityContextRegistry::new(),
            pending_security_contexts: Vec::new(),
            cursor_shape_state,
            relative_pointer_state,
            pointer_constraints_state,
            idle_inhibit_state,
            presentation_state,
            presentation_clock_id,
            tearing_control_state,
            content_type_state,
            last_output_vblanks: HashMap::new(),
            idle_tracker,
            session_lock,
            ime,
            pending_dpms_target_output: None,
            pending_dpms_apply: None,
            last_broadcast_lock_state: (false, false),
            last_broadcast_dpms: HashMap::new(),
            xwayland_shell_state,
            xwayland_keyboard_grab_state,
            xwm: None,
            xwayland_display: None,
            xwayland_client: None,
            xwayland_loop_handle: None,
            xwayland_needs_restart: false,
            xwayland_scale_mode: XWaylandScaleMode::Auto,
            last_xwayland_xft_dpi: None,
            popups,
            seat,
            keyboard,
            pointer,
            touch,
            pointer_gestures_state,
            tablet_manager_state,
            active_touch_points: HashMap::new(),
            active_touch_origins: HashMap::new(),
            touch_unframed_slots: HashSet::new(),
            lock_touch_frame_pending: false,
            active_gesture_owner: None,
            tablet_seat_clients: HashMap::new(),
            tablet_fallback_tip_down: false,
            tablet_fallback_buttons: HashSet::new(),
            active_tablet_tools: Vec::new(),
            cursor_status: CursorImageStatus::default_named(),
            dnd_active: false,
            dnd_icon: None,
            windows: HashMap::new(),
            surface_to_window: HashMap::new(),
            x11_to_window: HashMap::new(),
            override_redirect_windows: Vec::new(),
            pointer_location: (0.0, 0.0).into(),
            last_pointer_surface_local: None,
            start_time: now,
            should_quit: false,
            needs_redraw: true,
            inactive_sync_commit: false,
            pending_vt_switch: None,
            track_renderer_buffers,
            next_client_buffer_id: 1,
            buffer_ids: HashMap::new(),
            evicted_client_buffers: Vec::new(),
            terminal_cmd,
            overview_pan_drag: false,
            active_swipe: None,
            tab_badge_cache: HashMap::new(),
            settings_socket_override: settings_socket_path,
            #[cfg(test)]
            settings_bin_override: None,
            #[cfg(test)]
            spawned_commands: Vec::new(),
        })
    }

    /// Returns the POSIX clock identifier currently advertised by `wp_presentation`
    /// (`CLOCK_MONOTONIC` = `1` by default, or `CLOCK_REALTIME` = `0` on legacy DRM drivers).
    #[must_use]
    pub const fn presentation_clock_id(&self) -> u32 {
        self.presentation_clock_id
    }

    /// Updates the POSIX clock identifier advertised by `wp_presentation`, replacing the global if
    /// `clk_id` differs from the current clock ID (intended for DRM startup before Wayland clients
    /// connect).
    pub fn set_presentation_clock_id(&mut self, clk_id: u32) {
        if self.presentation_clock_id == clk_id {
            return;
        }
        let old_global = self.presentation_state.global();
        self.display_handle.remove_global::<Self>(old_global);
        self.presentation_clock_id = clk_id;
        self.presentation_state = PresentationState::new::<Self>(&self.display_handle, clk_id);
    }

    /// Records the latest presentation VBlank `(timestamp, sequence)` for `output_id`.
    pub fn record_output_vblank(
        &mut self,
        output_id: OutputId,
        timestamp: Duration,
        sequence: u64,
    ) {
        self.last_output_vblanks.insert(
            output_id,
            LastVBlankSample {
                timestamp,
                sequence,
            },
        );
    }

    /// Returns the latest recorded VBlank timing sample for `output_id`, if any.
    #[must_use]
    pub fn last_output_vblank(&self, output_id: OutputId) -> Option<LastVBlankSample> {
        self.last_output_vblanks.get(&output_id).copied()
    }

    /// Removes any retained VBlank timing sample for a disconnected or removed output.
    pub fn clear_output_vblank(&mut self, output_id: OutputId) {
        self.last_output_vblanks.remove(&output_id);
    }

    /// Returns the committed `wp_content_type_v1::Type` of the active fullscreen surface on
    /// `output_id`, or [`wp_content_type_v1::Type::None`] when the session is locked or no
    /// fullscreen window is visible on `output_id`.
    #[must_use]
    pub fn active_fullscreen_content_type(&self, output_id: OutputId) -> wp_content_type_v1::Type {
        if self.core.is_locked() {
            return wp_content_type_v1::Type::None;
        }
        self.core
            .windows_back_to_front_on_output(output_id)
            .into_iter()
            .rev()
            .find(|w| w.fullscreen)
            .and_then(|w| self.windows.get(&w.id))
            .and_then(ManagedWindow::wl_surface)
            .map_or(wp_content_type_v1::Type::None, |wl| {
                surface_content_type(&wl)
            })
    }

    /// Returns the committed `wp_content_type_v1::Type` of the active fullscreen or focused
    /// visible surface on `output_id`, or [`wp_content_type_v1::Type::None`] when locked or unset.
    #[must_use]
    pub fn active_output_content_type(&self, output_id: OutputId) -> wp_content_type_v1::Type {
        if self.core.is_locked() {
            return wp_content_type_v1::Type::None;
        }
        let visible = self.core.windows_back_to_front_on_output(output_id);
        if let Some(fullscreen_win) = visible.iter().rev().find(|w| w.fullscreen)
            && let Some(wl) = self
                .windows
                .get(&fullscreen_win.id)
                .and_then(ManagedWindow::wl_surface)
        {
            return surface_content_type(&wl);
        }
        if let Some(focused_id) = self.core.focused_window()
            && visible.iter().any(|w| w.id == focused_id)
            && let Some(wl) = self
                .windows
                .get(&focused_id)
                .and_then(ManagedWindow::wl_surface)
        {
            return surface_content_type(&wl);
        }
        wp_content_type_v1::Type::None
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
        self.capture_dmabuf_formats =
            capture_dmabuf_formats_from_modifiers(modifiers, !modifiers.is_empty());
        if formats.is_empty() {
            self.capture_dmabuf_formats.clear();
            self.capture_dmabuf_dev_t = None;
            if let Some(prev) = self.dmabuf_global.take() {
                self.dmabuf_state
                    .destroy_global::<Self>(&self.display_handle, prev);
            }
            debug!("skipping zwp_linux_dmabuf_v1 advertisement: no sampleable Vulkan formats");
            return false;
        }
        self.capture_dmabuf_dev_t = main_device_rdev;
        info!(
            format_count = formats.len(),
            capture_dmabuf_format_count = self.capture_dmabuf_formats.len(),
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

    /// Returns the renderable 8-bit Linux DRM `(fourcc, modifiers)` formats supported for zero-copy
    /// GPU-to-DMA-BUF screen capture (`zwlr_screencopy_v1` v3 and `ext-image-copy-capture-v1`).
    ///
    /// Empty on software Vulkan (`llvmpipe`) and headless fallback contexts.
    #[must_use]
    pub fn capture_dmabuf_formats(&self) -> &[CaptureDmabufFormat] {
        &self.capture_dmabuf_formats
    }

    /// Replaces the advertised zero-copy GPU-to-DMA-BUF capture format list (typically populated
    /// from [`kylver_gpu::VulkanHostContext::capture_dmabuf_formats`]).
    pub fn set_capture_dmabuf_formats(&mut self, formats: Vec<CaptureDmabufFormat>) {
        self.capture_dmabuf_formats = formats;
    }

    /// Returns the DRM primary/render node `dev_t` advertised via
    /// `ext_image_copy_capture_session_v1::dmabuf_device` when zero-copy DMA-BUF capture is
    /// available.
    #[must_use]
    pub const fn capture_dmabuf_dev_t(&self) -> Option<u64> {
        self.capture_dmabuf_dev_t
    }

    /// Sets the DRM primary/render node `dev_t` advertised via
    /// `ext_image_copy_capture_session_v1::dmabuf_device`.
    pub const fn set_capture_dmabuf_dev_t(&mut self, dev_t: Option<u64>) {
        self.capture_dmabuf_dev_t = dev_t;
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
        // Never collide with `StageBSceneHost`'s reserved internal texture sentinels (`u64::MAX - 16..=u64::MAX`).
        if self.next_client_buffer_id >= u64::MAX - 16 {
            self.next_client_buffer_id = 1;
        }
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

    /// Drains any explicit-sync acquire-point event sources queued by surface pre-commit hooks so
    /// the active `calloop` event loop can register them and unblock transactions on signal.
    pub fn take_pending_syncobj_sources(&mut self) -> Vec<(Client, DrmSyncPointSource)> {
        std::mem::take(&mut self.pending_syncobj_sources)
    }

    /// Queues a `wp_security_context_v1` listener source created by a non-sandboxed Wayland client
    /// for registration on the active backend event loop, enforcing global and per-client caps.
    pub(crate) fn queue_security_context(
        &mut self,
        source: SecurityContextListenerSource,
        context: SecurityContext,
    ) {
        let Some(slot) = self
            .security_context_registry
            .try_acquire(context.creator_client_id.clone())
        else {
            warn!(
                sandbox_engine = ?context.sandbox_engine,
                app_id = ?context.app_id,
                instance_id = ?context.instance_id,
                creator_client_id = ?context.creator_client_id,
                total_active = self.security_context_registry.active_count(),
                client_active = self
                    .security_context_registry
                    .client_count(&context.creator_client_id),
                max_total = MAX_SECURITY_CONTEXT_LISTENERS,
                max_per_client = MAX_SECURITY_CONTEXT_LISTENERS_PER_CLIENT,
                "rejecting wp_security_context_v1 listener: cap exceeded"
            );
            drop(source);
            return;
        };
        debug!(
            sandbox_engine = ?context.sandbox_engine,
            app_id = ?context.app_id,
            instance_id = ?context.instance_id,
            creator_client_id = ?context.creator_client_id,
            "queued wp_security_context_v1 listener"
        );
        self.pending_security_contexts
            .push(GuardedSecurityContextSource::new(source, context, slot));
    }

    /// Drains all queued error-isolated `wp_security_context_v1` listener sources so the active
    /// backend (`drm`, `nested`, or `headless`) can register them and accept sandboxed clients.
    pub fn take_pending_security_contexts(&mut self) -> Vec<GuardedSecurityContextSource> {
        std::mem::take(&mut self.pending_security_contexts)
    }

    /// Records a user-initiated input press serial actually delivered to `client_id` into the
    /// bounded ring buffer checked by `xdg_activation_v1`.
    pub(crate) fn record_input_serial(
        &mut self,
        serial: Serial,
        client_id: ClientId,
        now: Instant,
    ) {
        self.prune_expired_input_serials(now);
        while self.recent_input_serials.len() >= MAX_RECENT_INPUT_SERIALS {
            let _ = self.recent_input_serials.pop_front();
        }
        self.recent_input_serials
            .push_back((serial, client_id, now));
    }

    fn prune_expired_input_serials(&mut self, now: Instant) {
        while let Some((_, _, ts)) = self.recent_input_serials.front() {
            if now.saturating_duration_since(*ts) > MAX_ACTIVATION_TOKEN_AGE {
                let _ = self.recent_input_serials.pop_front();
            } else {
                break;
            }
        }
    }

    fn is_recent_input_serial(&self, serial: Serial, client_id: &ClientId, now: Instant) -> bool {
        self.recent_input_serials
            .iter()
            .rev()
            .any(|(recorded, owner, ts)| {
                *recorded == serial
                    && owner == client_id
                    && now.saturating_duration_since(*ts) <= MAX_ACTIVATION_TOKEN_AGE
            })
    }

    fn is_client_id_trusted_shell(&self, client_id: &ClientId) -> bool {
        self.display_handle
            .backend_handle()
            .get_client_data(client_id.clone())
            .ok()
            .and_then(|data| {
                (*data)
                    .downcast_ref::<ClientState>()
                    .map(|cs| cs.is_trusted_shell && !cs.is_sandboxed())
            })
            .unwrap_or(false)
    }

    fn is_requester_focused(&self, data: &XdgActivationTokenData) -> bool {
        let kbd_focus_client = self
            .keyboard
            .current_focus()
            .and_then(|focus| focus.wl_surface().and_then(|s| s.client()).map(|c| c.id()));
        let ptr_focus_client = self
            .pointer
            .current_focus()
            .and_then(|focus| focus.wl_surface().and_then(|s| s.client()).map(|c| c.id()));
        let core_focus_client = self
            .focused_window_target()
            .and_then(|focus| focus.wl_surface().and_then(|s| s.client()).map(|c| c.id()));

        let client_matches_focus = |cid: &ClientId| -> bool {
            kbd_focus_client.as_ref() == Some(cid)
                || ptr_focus_client.as_ref() == Some(cid)
                || (kbd_focus_client.is_none()
                    && ptr_focus_client.is_none()
                    && core_focus_client.as_ref() == Some(cid))
        };

        if let Some(ref req_surface) = data.surface {
            let Some(surf_client) = req_surface.client().map(|c| c.id()) else {
                return false;
            };
            if data
                .client_id
                .as_ref()
                .is_some_and(|cid| cid != &surf_client)
            {
                return false;
            }
            return client_matches_focus(&surf_client);
        }

        data.client_id.as_ref().is_some_and(client_matches_focus)
    }

    fn token_is_trusted(data: &XdgActivationTokenData) -> bool {
        data.user_data
            .get::<ActivationTokenVerdict>()
            .is_some_and(|v| v.trusted)
    }

    fn token_is_untrusted_client(data: &XdgActivationTokenData) -> bool {
        data.client_id.is_some() && !Self::token_is_trusted(data)
    }

    fn oldest_token_matching(
        &self,
        pred: impl Fn(&XdgActivationTokenData) -> bool,
    ) -> Option<XdgActivationToken> {
        self.xdg_activation_state
            .tokens()
            .filter(|(_, d)| pred(d))
            .min_by_key(|(_, d)| d.timestamp)
            .map(|(tok, _)| tok.clone())
    }

    /// Mints a compositor-owned external `xdg_activation_v1` token (`client_id: None`) for newly
    /// spawned processes so user-initiated app launches focus cleanly, while respecting
    /// [`MAX_ACTIVATION_TOKENS`] via strict priority eviction (untrusted client -> non-external
    /// client -> external).
    pub fn mint_external_activation_token(&mut self, app_id: Option<String>) -> String {
        self.xdg_activation_state
            .retain_tokens(|_, d| d.timestamp.elapsed() <= MAX_ACTIVATION_TOKEN_AGE);
        while self.xdg_activation_state.tokens().count() >= MAX_ACTIVATION_TOKENS {
            let evict = self
                .oldest_token_matching(Self::token_is_untrusted_client)
                .or_else(|| self.oldest_token_matching(|d| d.client_id.is_some()))
                .or_else(|| self.oldest_token_matching(|_| true));
            if let Some(evict) = evict {
                self.xdg_activation_state.remove_token(&evict);
            } else {
                break;
            }
        }
        let data = XdgActivationTokenData {
            app_id,
            ..XdgActivationTokenData::default()
        };
        let (token, _) = self.xdg_activation_state.create_external_token(data);
        token.as_str().to_owned()
    }

    /// Returns a monotonic revision counter bumped whenever managed window membership,
    /// `app_id`/`title` metadata, or floating state changes.
    #[must_use]
    pub(crate) const fn metadata_revision(&self) -> u64 {
        self.metadata_revision
    }

    /// Dispatches an [`Action`] through [`kylver_core::reduce_with_layout`] using the active Luau
    /// layout plugin and executes emitted [`Effect`]s.
    pub fn dispatch(&mut self, mut action: Action) {
        let prev_focus = self.core.focused_window();
        let focus_cycle_action = match action {
            Action::FocusNext => Some(Action::FocusNext),
            Action::FocusPrev => Some(Action::FocusPrev),
            _ => None,
        };
        if !self.core.is_locked()
            && let Action::FocusWindow { id } = action
            && let Some(modal_id) = self.topmost_modal_descendant(id)
        {
            action = Action::FocusWindow { id: modal_id };
            self.record_visual_bell_pulse(Instant::now());
        }
        let was_overview = self.core.is_overview_active();
        let entering_overview =
            !was_overview && matches!(action, Action::OpenOverview | Action::ToggleOverview);
        if entering_overview {
            self.refresh_tab_badge_cache();
        }
        if entering_overview
            && let Some(swipe) = self.active_swipe.take()
            && swipe.fingers == 3
        {
            let cancel_effects = kylver_core::reduce_with_layout(
                &mut self.core,
                Action::LayoutGesture {
                    phase: GesturePhase::Cancel,
                    fingers: 3,
                    dx: 0.0,
                    dy: 0.0,
                    vx: 0.0,
                    vy: 0.0,
                },
                Some(&mut self.layout_registry),
            );
            self.execute_effects(cancel_effects);
        }
        if !self.core.is_locked() {
            match &action {
                Action::MoveFocusedToWorkspace(_) => {
                    if let Some(focused) = self.core.focused_window() {
                        self.pending_toplevel_placement.remove(&focused);
                    }
                }
                Action::MoveWindowsToWorkspace { windows, .. } => {
                    for id in windows {
                        self.pending_toplevel_placement.remove(id);
                    }
                }
                Action::MoveWindowToOutput { window, .. } => {
                    self.pending_toplevel_placement.remove(window);
                }
                _ => {}
            }
        }
        if matches!(
            action,
            Action::WindowMetadataChanged { .. }
                | Action::WindowAdded { .. }
                | Action::WindowAddedOnWorkspace { .. }
                | Action::RelocateWindowToWorkspace { .. }
                | Action::WindowRemoved { .. }
                | Action::ToggleFloating { .. }
                | Action::ToggleFocusedFloating
                | Action::SetFloatingRect { .. }
                | Action::SetMaximized { .. }
                | Action::ToggleMaximize
                | Action::SetUrgent { .. }
                | Action::StashFocused
                | Action::StashWindow(_)
                | Action::UnstashWindow { .. }
                | Action::ToggleStashSelectedInOverview
                | Action::WindowSuspendStateChanged { .. }
        ) {
            self.metadata_revision = self.metadata_revision.wrapping_add(1);
        }
        let skip_tab_badge_refresh = matches!(
            action,
            Action::FocusWindow { .. }
                | Action::UpdateGrab { .. }
                | Action::WindowCommittedSize { .. }
                | Action::OverviewHoverItem(_)
                | Action::OverviewHoverWindow(_)
                | Action::OverviewPanCamera(_)
                | Action::OverviewScrollY(_)
                | Action::OverviewFilterAppend(_)
                | Action::OverviewFilterPop
                | Action::OverviewFilterPopWord
                | Action::OverviewFilterClear
                | Action::OverviewSetFilter(_)
                | Action::LayoutGesture {
                    phase: GesturePhase::Update,
                    ..
                }
        );
        let should_broadcast = !matches!(
            action,
            Action::UpdateGrab { .. }
                | Action::WindowCommittedSize { .. }
                | Action::OverviewHoverItem(_)
                | Action::OverviewHoverWindow(_)
                | Action::OverviewPanCamera(_)
                | Action::OverviewScrollY(_)
                | Action::LayoutGesture {
                    phase: GesturePhase::Update,
                    ..
                }
        );
        let persist_layout_change = matches!(
            action,
            Action::CycleWorkspaceLayout | Action::SetWorkspaceLayout(_)
        );
        let prev_workspace_layouts =
            persist_layout_change.then(|| self.core.workspace_layouts().clone());
        let added_window_id = match action {
            Action::WindowAdded { id } => Some(id),
            _ => None,
        };
        let metadata_app_id = match &action {
            Action::WindowMetadataChanged { id, app_id, .. } if !app_id.trim().is_empty() => {
                Some((*id, app_id.clone()))
            }
            _ => None,
        };
        let removed_window_id = match action {
            Action::WindowRemoved { id } => Some(id),
            _ => None,
        };
        let effects = kylver_core::reduce_with_layout(
            &mut self.core,
            action,
            Some(&mut self.layout_registry),
        );
        if let Some(prev_layouts) = prev_workspace_layouts
            && *self.core.workspace_layouts() != prev_layouts
        {
            self.persist_workspace_layouts();
        }
        self.execute_effects(effects);
        if let Some(added_id) = added_window_id {
            self.unrouted_new_windows.insert(added_id);
        }
        if let Some((meta_id, app_id)) = metadata_app_id
            && self.unrouted_new_windows.remove(&meta_id)
        {
            self.try_apply_ghost_launch_affinity(meta_id, &app_id, Instant::now());
        }
        if let Some(removed_id) = removed_window_id {
            self.unrouted_new_windows.remove(&removed_id);
            self.image_capture.handle_window_removed(removed_id);
        }
        if !self.core.is_locked() && self.image_capture.has_damage_tracking_sessions() {
            self.image_capture.mark_all_content_dirty();
            self.sync_image_copy_constraints();
        }
        if !self.core.is_locked()
            && !self.core.is_overview_active()
            && let Some(focused) = self.core.focused_window()
            && let Some(modal_id) = self.topmost_modal_descendant(focused)
        {
            let mut resolved = Some(modal_id);
            if let Some(cycle_action) = focus_cycle_action
                && prev_focus == Some(modal_id)
            {
                let max_steps = self.core.window_order().len();
                for _ in 0..max_steps {
                    let step_effects = kylver_core::reduce_with_layout(
                        &mut self.core,
                        cycle_action.clone(),
                        Some(&mut self.layout_registry),
                    );
                    self.execute_effects(step_effects);
                    let Some(cur) = self.core.focused_window() else {
                        resolved = None;
                        break;
                    };
                    if let Some(next_modal) = self.topmost_modal_descendant(cur) {
                        if next_modal == modal_id {
                            continue;
                        }
                        resolved = Some(next_modal);
                        break;
                    }
                    resolved = None;
                    break;
                }
            }
            if let Some(target_modal) = resolved {
                let modal_effects = kylver_core::reduce_with_layout(
                    &mut self.core,
                    Action::FocusWindow { id: target_modal },
                    Some(&mut self.layout_registry),
                );
                self.execute_effects(modal_effects);
            }
        }
        let now_overview = self.core.is_overview_active();
        if was_overview != now_overview
            && let Some(swipe) = self.active_swipe.take()
            && !was_overview
            && swipe.fingers == 3
        {
            let cancel_effects = kylver_core::reduce_with_layout(
                &mut self.core,
                Action::LayoutGesture {
                    phase: GesturePhase::Cancel,
                    fingers: 3,
                    dx: 0.0,
                    dy: 0.0,
                    vx: 0.0,
                    vy: 0.0,
                },
                Some(&mut self.layout_registry),
            );
            self.execute_effects(cancel_effects);
        }
        if now_overview {
            self.deactivate_pointer_constraint();
        } else {
            self.overview_pan_drag = false;
            if !skip_tab_badge_refresh {
                self.refresh_tab_badge_cache();
            }
        }
        // Keep visual state synchronized immediately for snapped live drags and newly opened windows.
        let animations_enabled = self.theme_store.snapshot().tokens.motion.animations_enabled;
        let _ = self
            .reconciler
            .reconcile_with_animations(&self.core, 0.0, animations_enabled);
        self.sync_x11_geometries();
        self.sync_pointer_focus_if_changed(self.elapsed_ms());
        if should_broadcast {
            self.sync_all_window_output_memberships();
            self.push_shell_state_snapshot();
        }
        self.sync_lock_state_broadcast();
        self.recompute_idle_inhibition(Instant::now());
        self.decorations_dirty = true;
        self.needs_redraw = true;
    }

    fn refresh_tab_badge_cache(&mut self) {
        #[cfg(test)]
        {
            self.tab_badge_refresh_count += 1;
        }
        let ws = self.core.active_workspace();
        self.tab_badge_cache.retain(|&(cached_ws, id), _| {
            cached_ws != ws
                && self
                    .core
                    .window(id)
                    .is_some_and(|w| w.workspace == cached_ws)
        });
        for &id in self.core.window_order() {
            let Some(win) = self.core.window(id) else {
                continue;
            };
            if win.workspace != ws {
                continue;
            }
            if let Some(ref strip) = win.desired_pose.tab_strip
                && strip.tabs.len() > 1
            {
                let total = strip.tabs.len();
                for (idx, entry) in strip.tabs.iter().enumerate() {
                    self.tab_badge_cache
                        .insert((ws, entry.id), (idx + 1, total));
                }
            }
        }
    }

    /// Computes the optional overview label badge text (`"Float"` or `"Tab N/M"`) for `id`.
    #[must_use]
    pub(crate) fn overview_badge_for_window(&self, id: WindowId) -> Option<String> {
        let win = self.core.window(id)?;
        if win.floating {
            return Some("Float".to_owned());
        }
        if let Some(ref strip) = win.desired_pose.tab_strip
            && strip.tabs.len() > 1
            && let Some(pos) = strip.tabs.iter().position(|t| t.id == id)
        {
            return Some(format!("Tab {}/{}", pos + 1, strip.tabs.len()));
        }
        self.tab_badge_cache
            .get(&(win.workspace, id))
            .map(|&(idx, total)| format!("Tab {idx}/{total}"))
    }

    /// Synchronizes Wayland `app_id`/`title` or X11 `class`/`title` into [`Self::core`] whenever
    /// it differs from the cached [`kylver_core::WindowState`] metadata.
    pub(crate) fn sync_window_metadata(&mut self, id: WindowId) -> bool {
        let Some(managed) = self.windows.get(&id) else {
            return false;
        };
        let (app_id, title) = managed_window_metadata(managed);
        self.foreign_toplevels.update_metadata(id, &title, &app_id);
        let changed = self
            .core
            .window(id)
            .is_some_and(|w| w.app_id != app_id || w.title != title);
        if changed {
            self.dispatch(Action::WindowMetadataChanged { id, app_id, title });
            true
        } else {
            false
        }
    }

    /// Builds a structured [`CompositorSnapshot`] reflecting live workspaces, layouts, open
    /// windows, outputs, theme metadata, and mounted `kylver-shell` panels.
    #[must_use]
    pub fn compositor_snapshot(&self) -> CompositorSnapshot {
        let theme = self.theme_store.snapshot();
        let roundness_percent = (theme.tokens.roundness * 100.0).round().clamp(0.0, 200.0) as u16;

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
                urgent: self.core.workspace_has_urgent(ws.id),
            })
            .collect();

        let outputs = self.ordered_output_summaries();
        let perf_snap = self.perf.snapshot();
        let overview = if self.core.is_overview_active() {
            let ov = self.core.overview();
            let ghost_app_ids: Vec<String> = ov
                .filtered_items
                .iter()
                .filter_map(|item| item.ghost_app_id().map(str::to_owned))
                .collect();
            let selected_ghost_app_id = ov
                .selected_item
                .as_ref()
                .and_then(|item| item.ghost_app_id().map(str::to_owned));
            Some(OverviewSnapshot {
                active: ov.active,
                workspace: ov.workspace,
                selected_window_id: ov.selected.map(|id| id.0),
                window_ids: ov.items.iter().map(|id| id.0).collect(),
                filter_query: ov.filter_query.clone(),
                total_window_count: ov.all_items.len(),
                ghost_app_ids,
                selected_ghost_app_id,
                scroll_x: ov.camera_x,
                scroll_y: ov.camera_y,
                stashed_window_count: self.core.stash_len(),
            })
        } else {
            None
        };

        CompositorSnapshot {
            wayland_display: self.socket_name.clone(),
            xwayland_display: self.xwayland_display.clone(),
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
            overview,
            night_light: Some(self.night_light_snapshot()),
            compositor_fps: perf_snap.fps,
            compositor_cpu_tenths: perf_snap.cpu_tenths,
            shell_ownership_mode: Some(self.shell_ownership_mode.as_str().to_owned()),
            shell_supervisor_state: Some(self.shell_supervisor_status.as_str().to_owned()),
            shell_restart_count: Some(self.shell_restart_count),
            xwayland_restart_count: Some(self.xwayland_restart_count),
            locked: self.core.is_locked(),
            dpms_on: self.core.is_dpms_on(),
            input: {
                let (cursor_theme, cursor_size) = self.effective_cursor_config();
                InputSnapshot {
                    keyboard: self.xkb_runtime.snapshot().clone(),
                    cursor: CursorSnapshot {
                        theme: cursor_theme,
                        size: cursor_size,
                    },
                    devices: self.device_summaries.clone(),
                }
            },
            keyboard_locks: self.keyboard_locks,
        }
    }

    /// Returns `true` while the compositor session is in any locked phase (`Locking`, `Locked`, or
    /// `LockedCrashed`).
    #[must_use]
    pub const fn is_session_locked(&self) -> bool {
        self.core.is_locked()
    }

    /// Builds a security-redacted [`CompositorSnapshot`] suitable for external control IPC and
    /// session D-Bus consumers.
    ///
    /// While the session is locked (`Locking`, `Locked`, or `LockedCrashed`), open window titles,
    /// app IDs, focused window ID, overview state, and connected input devices are redacted so
    /// background processes cannot enumerate desktop contents or attached hardware (keyboard layout
    /// state remains available for lock-screen indicators).
    #[must_use]
    pub fn public_compositor_snapshot(&self) -> CompositorSnapshot {
        let mut snapshot = self.compositor_snapshot();
        if self.core.is_locked() {
            snapshot.windows.clear();
            snapshot.focused_window_id = None;
            snapshot.overview = None;
            snapshot.input.devices.clear();
            snapshot.locked = true;
        }
        snapshot
    }

    /// Returns a cloned snapshot of the active normalized [`InputConfig`].
    #[must_use]
    pub fn input_config(&self) -> InputConfig {
        self.input_store.snapshot().config
    }

    /// Resolves the effective `(cursor_theme, cursor_size)` from the active `input.toml`
    /// `[cursor]` table with `$XCURSOR_THEME` / `$XCURSOR_SIZE` fallbacks.
    #[must_use]
    pub fn effective_cursor_config(&self) -> (String, u32) {
        let cfg = self.input_store.snapshot().config;
        let (theme, size) = crate::cursor_theme::effective_cursor_config(&cfg.cursor);
        (
            crate::xwayland::sanitize_cursor_theme(&theme).to_owned(),
            size,
        )
    }

    /// Returns the monotonically increasing cursor reload generation counter (bumped whenever
    /// effective `(cursor_theme, cursor_size)` changes).
    #[must_use]
    pub const fn cursor_generation(&self) -> u64 {
        self.cursor_generation
    }

    /// Consumes and returns the `pending_device_reconfig` flag set whenever `input.toml` changes
    /// so `drm.rs` can re-apply `libinput` settings across connected devices.
    #[must_use]
    pub fn take_pending_device_reconfig(&mut self) -> bool {
        std::mem::take(&mut self.pending_device_reconfig)
    }

    /// Returns the latest XKB keyboard LED state reported by Smithay.
    #[must_use]
    pub const fn current_led_state(&self) -> LedState {
        self.led_state
    }

    /// Consumes and returns any pending XKB keyboard LED state update awaiting application to
    /// physical `libinput` keyboard devices on the DRM backend.
    #[must_use]
    pub fn take_pending_led_state(&mut self) -> Option<LedState> {
        self.pending_led_state.take()
    }

    /// Records an updated XKB [`LedState`] and marks it pending for hardware keyboard LED sync.
    pub(crate) fn record_led_state(&mut self, led_state: LedState) {
        self.led_state = led_state;
        self.pending_led_state = Some(led_state);
    }

    /// Reconciles cached LED state against Smithay's [`KeyboardHandle::led_state`], queueing a
    /// pending LED sync whenever the state changed outside [`SeatHandler::led_state_changed`]
    /// (for example via [`KeyboardHandle::set_modifier_state`]).
    pub fn sync_led_state_from_keyboard(&mut self) -> bool {
        let current = self.keyboard.led_state();
        if current != self.led_state {
            self.record_led_state(current);
            true
        } else {
            false
        }
    }

    /// Replaces the cached connected input device summaries (and derives `device_mapped_outputs`
    /// from any `mapped_output` fields), pushing a fresh [`CompositorSnapshot`] if the device list
    /// changed.
    pub fn set_input_devices(&mut self, summaries: Vec<InputDeviceSummary>) {
        let mapped_outputs: HashMap<String, String> = summaries
            .iter()
            .filter_map(|dev| {
                dev.mapped_output
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|out| (dev.sysname.clone(), out.to_owned()))
            })
            .collect();
        self.device_mapped_outputs = mapped_outputs;
        if self.device_summaries != summaries {
            self.device_summaries = summaries;
            self.push_shell_state_snapshot();
        }
    }

    /// Synchronizes full `DeviceRegistry` state (`summaries`, `scroll_factors`, and
    /// `mapped_outputs`) from a live hardware backend such as DRM `libinput` into [`KylverState`].
    pub fn sync_device_registry_state(
        &mut self,
        summaries: Vec<InputDeviceSummary>,
        scroll_factors: HashMap<String, f64>,
        mapped_outputs: HashMap<String, String>,
    ) {
        self.device_scroll_factors = scroll_factors;
        self.device_mapped_outputs = mapped_outputs;
        if self.device_summaries != summaries {
            self.device_summaries = summaries;
            self.push_shell_state_snapshot();
        }
    }

    /// Replaces [`Self::input_store`] with an explicit store (rebuilding [`Self::input_watcher`]
    /// and immediately applying the loaded configuration). Intended for hermetic tests and custom
    /// configuration paths.
    pub fn set_input_store(&mut self, store: InputConfigStore) {
        self.input_watcher = build_input_watcher(&store);
        self.input_store = store;
        self.input_store_explicit = true;
        self.apply_input_config();
    }

    /// Reloads layered `input.toml` files from disk and applies any updated keyboard, device,
    /// gesture, and cursor configuration live.
    ///
    /// Returns `Ok(true)` if the effective [`InputConfig`] changed on disk, `Ok(false)` if
    /// unchanged (still flagging `pending_device_reconfig = true` so hardware devices re-sync).
    ///
    /// # Errors
    /// Returns a human-readable error if an existing `input.toml` file cannot be read or parsed
    /// (preserving the last known-good configuration).
    pub fn reload_input_config(&mut self) -> Result<bool, String> {
        let changed = self.input_store.reload().map_err(|err| err.to_string())?;
        self.apply_input_config();
        Ok(changed)
    }

    /// Atomically updates and persists per-user `input.toml` overrides, drains
    /// [`Self::input_watcher`] to avoid redundant self-reloads, and applies the updated
    /// configuration live.
    ///
    /// In `headless_mode` without an explicitly injected [`InputConfigStore`], operates purely in
    /// memory so tests never mutate the real user's `~/.config/kylver/input.toml`.
    ///
    /// # Errors
    /// Returns a human-readable error if reading, serializing, or atomically writing `input.toml`
    /// fails.
    pub fn update_input_override(
        &mut self,
        mutate: impl FnOnce(&mut InputConfigOverride),
    ) -> Result<InputConfigSnapshot, String> {
        if self.headless_mode && !self.input_store_explicit {
            let current = self.input_store.snapshot().config;
            self.input_store = InputConfigStore::in_memory(current);
            self.input_watcher = None;
        }
        let snapshot = self
            .input_store
            .update_user_override(mutate)
            .map_err(|err| err.to_string())?;
        if let Some(watcher) = &self.input_watcher {
            let _ = watcher.poll_changed();
        }
        self.apply_input_config();
        Ok(snapshot)
    }

    /// Live-applies a candidate [`KeyboardConfig`] to the seat's XKB keymap and repeat parameters
    /// without persisting to disk, returning the resulting [`KeyboardLayoutSnapshot`] on success.
    ///
    /// # Errors
    /// Returns a descriptive error if `xkbcommon` fails to compile the requested keymap (leaving
    /// the previous keymap untouched).
    pub fn apply_keyboard_config_live(
        &mut self,
        cfg: &KeyboardConfig,
    ) -> Result<KeyboardLayoutSnapshot, String> {
        let mut xkb_runtime = std::mem::take(&mut self.xkb_runtime);
        let keyboard = self.keyboard.clone();
        let result = xkb_runtime.apply_keyboard_config(self, &keyboard, cfg);
        self.xkb_runtime = xkb_runtime;
        match result {
            Ok(snapshot) => {
                self.last_applied_keyboard = self.xkb_runtime.config().clone();
                self.push_shell_state_snapshot();
                self.needs_redraw = true;
                Ok(snapshot)
            }
            Err(err) => Err(err.to_string()),
        }
    }

    /// Applies the current [`Self::input_store`] snapshot live across XKB keyboard settings,
    /// `libinput` device reconfiguration (`pending_device_reconfig`), XWayland/D-Bus cursor
    /// propagation, and `kylver_shell_v1` state snapshots.
    pub fn apply_input_config(&mut self) {
        let cfg = self.input_store.snapshot().config;

        if cfg.keyboard != self.last_applied_keyboard {
            let mut xkb_runtime = std::mem::take(&mut self.xkb_runtime);
            let keyboard = self.keyboard.clone();
            let result = xkb_runtime.apply_keyboard_config(self, &keyboard, &cfg.keyboard);
            self.xkb_runtime = xkb_runtime;
            match result {
                Ok(_) => {
                    self.last_applied_keyboard = cfg.keyboard.clone();
                }
                Err(err) => {
                    warn!(
                        error = %err,
                        layout = %cfg.keyboard.layout,
                        variant = %cfg.keyboard.variant,
                        "failed to apply updated keyboard XKB config; keeping previous keymap"
                    );
                }
            }
        }

        self.pending_device_reconfig = true;

        let effective_cursor = self.effective_cursor_config();
        if effective_cursor != self.last_applied_cursor {
            self.last_applied_cursor = effective_cursor.clone();
            self.cursor_generation = self.cursor_generation.saturating_add(1);
            self.sync_xwayland_cursor();
            if !self.headless_mode && !cfg!(test) {
                crate::xwayland::sync_cursor_activation_environment(
                    &effective_cursor.0,
                    effective_cursor.1,
                );
            }
            self.needs_redraw = true;
        }

        self.push_shell_state_snapshot();
    }

    /// Cycles the active XKB keyboard layout group by `delta` (`+1` next, `-1` previous) and
    /// broadcasts the updated [`CompositorSnapshot`] to `kylver-shell`.
    ///
    /// Works identically on both unlocked and locked sessions.
    pub fn cycle_keyboard_layout(&mut self, delta: i32) -> KeyboardLayoutSnapshot {
        let mut xkb_runtime = std::mem::take(&mut self.xkb_runtime);
        let keyboard = self.keyboard.clone();
        let snapshot = xkb_runtime.cycle_layout(self, &keyboard, delta);
        self.xkb_runtime = xkb_runtime;
        self.push_shell_state_snapshot();
        self.needs_redraw = true;
        snapshot
    }

    /// Activates the 0-based XKB keyboard layout group `index` and broadcasts the updated
    /// [`CompositorSnapshot`] to `kylver-shell`.
    ///
    /// # Errors
    /// Returns a human-readable error if `index` is out of range for the live keymap.
    pub fn set_keyboard_layout_index(
        &mut self,
        index: u32,
    ) -> Result<KeyboardLayoutSnapshot, String> {
        let mut xkb_runtime = std::mem::take(&mut self.xkb_runtime);
        let keyboard = self.keyboard.clone();
        let result = xkb_runtime.set_layout_index(self, &keyboard, index);
        self.xkb_runtime = xkb_runtime;
        if result.is_ok() {
            self.push_shell_state_snapshot();
            self.needs_redraw = true;
        }
        result
    }

    /// Activates an XKB keyboard layout group matching `target` (numeric 0-based index, layout
    /// code, indicator short code, or layout name/prefix) and broadcasts the updated
    /// [`CompositorSnapshot`] to `kylver-shell`.
    ///
    /// # Errors
    /// Returns a descriptive error if `target` is empty, out of range, ambiguous, or unmatched.
    pub fn set_keyboard_layout_by_target(
        &mut self,
        target: &str,
    ) -> Result<KeyboardLayoutSnapshot, String> {
        let mut xkb_runtime = std::mem::take(&mut self.xkb_runtime);
        let keyboard = self.keyboard.clone();
        let result = xkb_runtime.set_layout_by_target(self, &keyboard, target);
        self.xkb_runtime = xkb_runtime;
        if result.is_ok() {
            self.push_shell_state_snapshot();
            self.needs_redraw = true;
        }
        result
    }

    /// Synchronizes live [`crate::shell_supervisor::ShellSupervisor`] ownership mode, status, and
    /// restart count into [`KylverState`] telemetry fields exposed by [`Self::compositor_snapshot`].
    pub fn sync_shell_supervisor_telemetry(
        &mut self,
        mode: ShellOwnershipMode,
        status: SupervisorStatus,
        restart_count: u32,
    ) {
        self.shell_ownership_mode = mode;
        self.shell_supervisor_status = status;
        self.shell_restart_count = restart_count;
    }

    /// Consumes and returns any queued `ControlRequest::ShellRestart` request.
    #[must_use]
    pub fn take_pending_shell_restart(&mut self) -> bool {
        std::mem::take(&mut self.pending_shell_restart)
    }

    /// Returns structured summaries of all managed top-level windows across all workspaces.
    #[must_use]
    pub fn window_summaries(&self) -> Vec<WindowSummary> {
        let focused = self.core.focused_window();
        self.core
            .window_order()
            .iter()
            .copied()
            .chain(self.core.stashed_window_order())
            .filter_map(|id| {
                let win_state = self.core.window(id)?;
                let (app_id, title) = self
                    .windows
                    .get(&id)
                    .map(managed_window_metadata)
                    .unwrap_or_default();
                let pose = self
                    .visual_pose(id)
                    .unwrap_or_else(|| win_state.desired_pose.clone());
                let vis_w_f = (pose.rect.width * pose.scale).max(0.0);
                let vis_h_f = (pose.rect.height * pose.scale).max(0.0);
                let vis_x_f = pose.rect.x + (pose.rect.width - vis_w_f) * pose.anchor.x;
                let vis_y_f = pose.rect.y + (pose.rect.height - vis_h_f) * pose.anchor.y;
                let geometry = [
                    vis_x_f.round() as i32,
                    vis_y_f.round() as i32,
                    (vis_w_f.round() as i32).max(0),
                    (vis_h_f.round() as i32).max(0),
                ];
                Some(WindowSummary {
                    id: id.0,
                    app_id,
                    title,
                    workspace_id: win_state.workspace,
                    focused: focused == Some(id),
                    floating: win_state.floating,
                    fullscreen: win_state.fullscreen,
                    maximized: win_state.maximized,
                    urgent: win_state.urgent,
                    geometry,
                    stashed: win_state.stashed,
                    suspend_state: win_state.stash_suspend_state.as_str().to_owned(),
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

    /// Synchronizes motion tokens (such as `motion.workspace_slide_gap`) from the active theme
    /// snapshot into [`Self::reconciler`]'s [`SpringConfig`].
    pub fn sync_motion_config(&mut self) {
        let gap = self
            .theme_store
            .snapshot()
            .tokens
            .motion
            .workspace_slide_gap;
        let mut cfg = self.reconciler.config();
        if (cfg.workspace_slide_gap - gap).abs() > f32::EPSILON {
            cfg.workspace_slide_gap = gap;
            self.reconciler.set_config(cfg);
        }
    }

    /// Reloads layered system/user theme TOML files and broadcasts `theme_changed` +
    /// `state_snapshot` to any connected `kylver-shell`.
    pub fn reload_theme(&mut self) -> Arc<ThemeSnapshot> {
        let snap = self.theme_store.reload();
        self.sync_motion_config();
        self.decoration_registry
            .sync_from_theme(&snap.tokens.decoration);
        let payload = toml::to_string_pretty(&snap.tokens).unwrap_or_default();
        self.shell.broadcast_theme_changed(&payload);
        self.push_shell_state_snapshot();
        self.decorations_dirty = true;
        self.needs_redraw = true;
        snap
    }

    /// Switches the active theme to a recognized custom theme (`~/.config/kylver/themes/*.toml`)
    /// or bundled preset (e.g. `"everforest"`, `"nord"`, `"tokyo-night"`), persists `preset` into
    /// the configured user `theme.toml`, and broadcasts `theme_changed` + `state_snapshot`.
    ///
    /// # Errors
    /// Returns an error string if `name` does not match any custom or built-in theme.
    pub fn set_theme_preset(&mut self, name: &str) -> Result<Arc<ThemeSnapshot>, String> {
        let Some((slug, _)) = self.theme_store.resolve_theme(name) else {
            return Err(format!("unknown theme preset `{name}`"));
        };
        let persisted = if self.theme_store.user_path().is_some() {
            match self.theme_store.persist_user_preset(&slug) {
                Ok(()) => {
                    if let Some(watcher) = &self.theme_watcher {
                        watcher.drain();
                    }
                    true
                }
                Err(err) => {
                    warn!(
                        preset = %slug,
                        error = %err,
                        "failed to persist theme preset to theme.toml; applying in memory"
                    );
                    false
                }
            }
        } else {
            false
        };
        let snap = if persisted {
            self.theme_store.reload()
        } else {
            self.theme_store
                .set_theme(&slug)
                .map_err(|err| err.to_string())?
        };
        self.sync_motion_config();
        self.decoration_registry
            .sync_from_theme(&snap.tokens.decoration);
        let payload = toml::to_string_pretty(&snap.tokens).unwrap_or_default();
        self.shell.broadcast_theme_changed(&payload);
        self.push_shell_state_snapshot();
        self.decorations_dirty = true;
        self.needs_redraw = true;
        Ok(snap)
    }

    /// Switches the active `.luau` window decoration pack by ID or short alias (e.g. `"neon"` ->
    /// `"kylver.neon"`), persists `decoration` into user `theme.toml`, synchronizes the active
    /// theme token snapshot, and triggers a redraw.
    ///
    /// # Errors
    /// Returns an error message if no matching decoration pack exists or loading fails.
    pub fn set_decoration_pack(&mut self, requested: &str) -> Result<String, String> {
        let canonical = self
            .decoration_registry
            .set_active(requested)
            .map_err(|err| err.to_string())?;
        if let Err(err) = self.theme_store.persist_user_decoration(&canonical) {
            warn!(
                decoration = %canonical,
                error = %err,
                "failed to persist decoration pack to theme.toml; applying in memory"
            );
        } else if let Some(watcher) = &self.theme_watcher {
            watcher.drain();
        }
        let snap = self.theme_store.apply_override(&ThemeOverride {
            decoration: Some(canonical.clone()),
            ..ThemeOverride::default()
        });
        let payload = toml::to_string_pretty(&snap.tokens).unwrap_or_default();
        self.shell.broadcast_theme_changed(&payload);
        self.push_shell_state_snapshot();
        self.decorations_dirty = true;
        self.needs_redraw = true;
        Ok(canonical)
    }

    /// Rescans and reloads all `.luau` window decoration packs from disk.
    pub fn reload_decorations(&mut self) {
        self.decoration_registry.rescan_and_reload();
        self.decorations_dirty = true;
        self.needs_redraw = true;
    }

    /// Lists discovered Kylver wallpapers for the active theme and global wallpaper folders.
    #[must_use]
    pub fn list_wallpapers(&self, include_all_themes: bool) -> Vec<WallpaperEntry> {
        let active_theme = self.theme_store.snapshot().active_preset.clone();
        discover_wallpapers_in_dirs(
            self.theme_store.wallpaper_dirs(),
            Some(&active_theme),
            include_all_themes,
        )
    }

    /// Sets the active theme's desktop wallpaper to `path` (with optional `fit`), persists the
    /// per-theme selection to `wallpapers.toml`, and broadcasts `theme_changed` + `state_snapshot`.
    ///
    /// # Errors
    /// Returns an error string if `path` does not exist or is not a supported still-image format.
    pub fn set_wallpaper(
        &mut self,
        path: &str,
        fit: Option<WallpaperFit>,
    ) -> Result<Arc<ThemeSnapshot>, String> {
        let raw = Path::new(path.trim());
        if !raw.is_file() {
            return Err(format!("wallpaper file not found: {}", raw.display()));
        }
        if !is_supported_wallpaper_path(raw) {
            return Err(format!(
                "unsupported wallpaper format (expected png, jpg, jpeg, webp, bmp, or gif): {}",
                raw.display()
            ));
        }
        let canonical = std::fs::canonicalize(raw).unwrap_or_else(|_| raw.to_path_buf());
        let canon_str = canonical.to_string_lossy().into_owned();
        let active_preset = self.theme_store.snapshot().active_preset.clone();
        let persisted = if self.theme_store.wallpaper_state_path().is_some() {
            match self
                .theme_store
                .persist_user_wallpaper(&active_preset, Some(&canon_str), fit)
            {
                Ok(()) => {
                    if let Some(watcher) = &self.theme_watcher {
                        watcher.drain();
                    }
                    true
                }
                Err(err) => {
                    warn!(
                        wallpaper = %canon_str,
                        error = %err,
                        "failed to persist wallpaper selection; applying in memory"
                    );
                    false
                }
            }
        } else {
            false
        };
        let snap = if persisted {
            self.theme_store.reload()
        } else {
            self.theme_store.apply_override(&ThemeOverride {
                wallpaper: Some(canon_str),
                wallpaper_fit: fit,
                ..ThemeOverride::default()
            })
        };
        self.sync_motion_config();
        let payload = toml::to_string_pretty(&snap.tokens).unwrap_or_default();
        self.shell.broadcast_theme_changed(&payload);
        self.push_shell_state_snapshot();
        self.decorations_dirty = true;
        self.needs_redraw = true;
        Ok(snap)
    }

    /// Clears the active theme's wallpaper back to the solid theme backdrop (`surface.base`).
    pub fn clear_wallpaper(&mut self) -> Arc<ThemeSnapshot> {
        let active_preset = self.theme_store.snapshot().active_preset.clone();
        if let Err(err) = self
            .theme_store
            .persist_user_wallpaper(&active_preset, None, None)
        {
            warn!(
                theme = %active_preset,
                error = %err,
                "failed to clear persisted wallpaper selection"
            );
        } else if let Some(watcher) = &self.theme_watcher {
            watcher.drain();
        }
        let snap = self.theme_store.apply_override(&ThemeOverride {
            wallpaper: Some(String::new()),
            ..ThemeOverride::default()
        });
        let payload = toml::to_string_pretty(&snap.tokens).unwrap_or_default();
        self.shell.broadcast_theme_changed(&payload);
        self.push_shell_state_snapshot();
        self.decorations_dirty = true;
        self.needs_redraw = true;
        snap
    }

    /// Cycles forward (`delta > 0`) or backward (`delta < 0`) through discovered wallpapers for
    /// the active theme and global folders.
    ///
    /// # Errors
    /// Returns an error string if no wallpapers are found in the configured Kylver directories.
    pub fn cycle_wallpaper(&mut self, delta: isize) -> Result<Arc<ThemeSnapshot>, String> {
        let entries = self.list_wallpapers(false);
        if entries.is_empty() {
            return Err(
                "no wallpapers found in ~/.config/kylver/wallpapers or ~/Pictures/Wallpapers"
                    .to_owned(),
            );
        }
        let current = self.theme_store.snapshot().tokens.wallpaper.clone();
        let current_idx = current.as_deref().and_then(|cur| {
            let cur_canon = std::fs::canonicalize(cur).unwrap_or_else(|_| cur.into());
            entries
                .iter()
                .position(|e| e.path == cur_canon || e.path.to_string_lossy() == cur)
        });
        let len = entries.len() as isize;
        let next_idx = match current_idx {
            Some(idx) => ((idx as isize + delta).rem_euclid(len)) as usize,
            None if delta < 0 => entries.len() - 1,
            None => 0,
        };
        let target = entries[next_idx].path.to_string_lossy().into_owned();
        self.set_wallpaper(&target, None)
    }

    /// Requests `kylver-shell` to toggle the interactive `kylver.wallpaper-picker` modal.
    pub fn open_wallpaper_picker(&mut self) -> bool {
        if !self.shell.is_connected() {
            debug!("ignoring OpenWallpaperPicker while kylver-shell is not connected");
            return false;
        }
        let seq = self.shell.next_command_seq();
        let args_json = r#"["kylver.wallpaper-picker"]"#;
        self.shell
            .send_shell_command(seq, "luau-modal", "toggle", args_json);
        true
    }

    /// Updates the `0–200%` parametric roundness multiplier, persists it to user `theme.toml`,
    /// and broadcasts `theme_changed` + `state_snapshot`.
    pub fn set_theme_roundness(&mut self, percent: u16) -> Arc<ThemeSnapshot> {
        let clamped_pct = percent.min(200);
        let roundness = f32::from(clamped_pct) / 100.0;
        if let Err(err) = self.theme_store.persist_user_roundness(roundness) {
            warn!(
                roundness_percent = clamped_pct,
                error = %err,
                "failed to persist roundness to theme.toml; applying in memory"
            );
        } else if let Some(watcher) = &self.theme_watcher {
            watcher.drain();
        }
        let snap = self.theme_store.apply_override(&ThemeOverride {
            roundness: Some(roundness),
            ..ThemeOverride::default()
        });
        let payload = toml::to_string_pretty(&snap.tokens).unwrap_or_default();
        self.shell.broadcast_theme_changed(&payload);
        self.push_shell_state_snapshot();
        self.decorations_dirty = true;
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
        let available = self.core.available_layouts();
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

        if self.core.active_layout_id() != resolved {
            self.dispatch(Action::SetWorkspaceLayout(resolved.clone()));
        }
        Ok(resolved)
    }

    /// Focuses window `id`, switching to its workspace first if needed. Returns `true` if the
    /// window exists and is not stashed.
    pub fn focus_window(&mut self, id: WindowId) -> bool {
        let Some(workspace) = self
            .core
            .window(id)
            .filter(|w| !w.stashed)
            .map(|w| w.workspace)
        else {
            return false;
        };
        if workspace != self.core.active_workspace() {
            self.dispatch(Action::SwitchWorkspace(workspace));
        }
        self.dispatch(Action::FocusWindow { id });
        true
    }

    /// Finds the first managed window matching `app_id` (checking live Wayland/X11 surface
    /// metadata first and falling back to [`kylver_core::WindowState::app_id`]).
    #[must_use]
    pub fn find_window_by_app_id(&self, app_id: &str) -> Option<WindowId> {
        let needle = app_id.trim();
        if needle.is_empty() {
            return None;
        }
        self.core.window_order().iter().copied().find(|&id| {
            if let Some(managed) = self.windows.get(&id) {
                let (live_app_id, _) = managed_window_metadata(managed);
                if live_app_id == needle {
                    return true;
                }
            }
            self.core.window(id).is_some_and(|win| win.app_id == needle)
        })
    }

    /// Persists the current per-workspace layout map atomically to `~/.config/kylver/layouts.toml`.
    fn persist_workspace_layouts(&self) {
        let Some(ref path) = self.workspace_layouts_path else {
            return;
        };
        let cfg = WorkspaceLayoutConfig {
            workspaces: self.core.workspace_layouts().clone(),
        };
        if let Err(err) = cfg.save_atomic(path) {
            warn!(
                path = %path.display(),
                error = %err,
                "failed to persist workspace layouts to layouts.toml"
            );
        } else if let Some(watcher) = &self.layouts_config_watcher {
            watcher.drain();
        }
    }

    /// Reloads persisted per-workspace layout assignments from `layouts.toml`, if configured.
    pub fn reload_workspace_layouts(&mut self) {
        let Some(ref path) = self.workspace_layouts_path else {
            return;
        };
        match WorkspaceLayoutConfig::load_from_path(path) {
            Ok(cfg) => {
                let resolved = cfg.resolve_against(self.core.available_layouts());
                self.dispatch(Action::SetWorkspaceLayouts(resolved));
            }
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to reload layouts.toml; keeping current workspace layouts"
                );
            }
        }
    }

    /// Reloads `.luau` keybind/workflow plugins and `keybinds.toml` overrides from disk.
    pub fn reload_workflows(&mut self) {
        self.workflow_registry.rescan_and_reload();
        if let Some(watcher) = &self.keybinds_watcher {
            watcher.drain();
        }
        info!(
            workflows = ?self.workflow_registry.loaded_ids(),
            overrides = self.workflow_registry.overrides().bindings.len(),
            "reloaded Luau workflows and keybinds.toml overrides"
        );
    }

    /// Focuses an already-open `org.kylver.Settings` window (notifying its single-instance socket
    /// asynchronously so the compositor loop never blocks) or spawns `kylver-settings` via
    /// [`Action::Spawn`].
    pub fn open_settings(&mut self, page: Option<String>) -> SettingsLaunchOutcome {
        let normalized_page = page.map(|p| p.trim().to_owned()).filter(|p| !p.is_empty());

        if let Some(window_id) = self.find_window_by_app_id(SETTINGS_APP_ID) {
            self.focus_window(window_id);
            let socket_path = self
                .settings_socket_override
                .clone()
                .unwrap_or_else(settings_socket_path);
            send_settings_focus_async(socket_path, normalized_page);
            return SettingsLaunchOutcome::Focused { window_id };
        }

        #[cfg(test)]
        let program = self
            .settings_bin_override
            .clone()
            .unwrap_or_else(resolve_settings_binary);
        #[cfg(not(test))]
        let program = resolve_settings_binary();
        let args: Vec<String> = normalized_page.into_iter().collect();
        self.dispatch(Action::Spawn {
            program: program.clone(),
            args: args.clone(),
        });
        SettingsLaunchOutcome::Spawned { program, args }
    }

    /// Updates the compositor's `[stash]` configuration and immediately re-evaluates all stashed
    /// windows.
    pub fn set_stash_config(&mut self, config: StashConfig) {
        self.stash.set_config(config);
        self.reevaluate_stashed_windows();
    }

    /// Updates the compositor's `[overview]` configuration (`cell_size`, `max_ghost_cards`) and
    /// syncs it into [`kylver_core::CompositorState`].
    pub fn set_overview_config(&mut self, config: OverviewConfig) {
        let sanitized = config.sanitized();
        self.core
            .set_overview_config(sanitized.cell_size, sanitized.max_ghost_cards);
        self.metadata_revision = self.metadata_revision.wrapping_add(1);
    }

    /// Reloads layered `[stash]` and `[overview]` sections from `shell.toml` / `kylver.toml`
    /// default paths and applies them live.
    pub fn reload_shell_toml_config(&mut self) {
        self.set_stash_config(StashConfig::load_default());
        self.set_overview_config(OverviewConfig::load_default());
    }

    /// Reloads layered `[stash]` and `[overview]` sections from explicit `paths` in ascending
    /// precedence order and applies them live.
    pub fn reload_shell_toml_from_paths(&mut self, paths: &[PathBuf]) {
        self.set_stash_config(StashConfig::load_layered(paths));
        self.set_overview_config(OverviewConfig::load_layered(paths));
    }

    fn record_ghost_launch_affinity(
        &mut self,
        desktop_id: &str,
        target_workspace: u32,
        target_output: OutputId,
        now: Instant,
    ) {
        self.pending_ghost_launches
            .retain(|entry| entry.expires_at > now);
        while self.pending_ghost_launches.len() >= MAX_PENDING_GHOST_LAUNCH_AFFINITIES {
            self.pending_ghost_launches.remove(0);
        }
        let meta = self.ghost_app_meta(desktop_id);
        let app_id = meta
            .as_ref()
            .map_or_else(|| desktop_id.to_owned(), |m| m.app_id.clone());
        let exec_basename = meta
            .as_ref()
            .map_or_else(String::new, |m| m.exec_basename.clone());
        self.pending_ghost_launches
            .push(PendingGhostLaunchAffinity {
                desktop_id: desktop_id.to_owned(),
                app_id,
                exec_basename,
                target_workspace: target_workspace.max(1),
                target_output,
                expires_at: now + GHOST_LAUNCH_AFFINITY_TTL,
            });
    }

    fn try_apply_ghost_launch_affinity(&mut self, id: WindowId, app_id: &str, now: Instant) {
        self.pending_ghost_launches
            .retain(|entry| entry.expires_at > now);
        let Some(idx) = self
            .pending_ghost_launches
            .iter()
            .position(|entry| entry.matches_app_id(app_id))
        else {
            return;
        };
        let affinity = self.pending_ghost_launches.remove(idx);
        let current_ws = self
            .core
            .window(id)
            .filter(|w| !w.stashed)
            .map(|w| w.workspace);
        if let Some(ws) = current_ws
            && ws != affinity.target_workspace
        {
            info!(
                ?id,
                app_id,
                desktop_id = %affinity.desktop_id,
                from_workspace = ws,
                target_workspace = affinity.target_workspace,
                target_output = ?affinity.target_output,
                "routing newly mapped ghost-launched window to launch affinity workspace"
            );
            self.dispatch(Action::MoveWindowsToWorkspace {
                windows: vec![id],
                workspace: affinity.target_workspace,
            });
            self.sync_window_output_membership(id);
        }
    }

    /// Ingests a synced Start Menu application catalog from `kylver-shell` (`sync_app_catalog_fd`
    /// v6), caches display metadata & fallback `exec_argv` keyed by `desktop_id`, and dispatches
    /// [`Action::SyncAppCatalog`] so `Mod+O` ghost cards evaluate synchronously at 0 ms latency.
    pub fn on_shell_app_catalog_sync(&mut self, wire_entries: Vec<AppCatalogWireEntry>) {
        let mut next_cache = HashMap::with_capacity(wire_entries.len());
        let mut core_entries = Vec::with_capacity(wire_entries.len());

        for entry in wire_entries {
            let desktop_id = entry.desktop_id.trim();
            if desktop_id.is_empty() {
                continue;
            }
            let desktop_id = desktop_id.to_owned();
            let app_id = if entry.app_id.trim().is_empty() {
                desktop_id.clone()
            } else {
                entry.app_id.clone()
            };
            let name = if entry.name.trim().is_empty() {
                desktop_id.clone()
            } else {
                entry.name.clone()
            };
            let icon_path = entry
                .icon_path
                .map(|p| p.trim().to_owned())
                .filter(|p| !p.is_empty());

            next_cache.insert(
                desktop_id.clone(),
                CachedGhostAppMeta {
                    desktop_id: desktop_id.clone(),
                    name: name.clone(),
                    app_id: app_id.clone(),
                    exec_basename: entry.exec_basename.clone(),
                    icon_name: entry.icon_name.clone(),
                    icon_path: icon_path.clone(),
                    exec_argv: entry.exec_argv,
                    terminal: entry.terminal,
                },
            );

            core_entries.push(kylver_core::AppCatalogEntry {
                desktop_id,
                name,
                generic_name: entry.generic_name,
                app_id,
                keywords: entry.keywords,
                exec_basename: entry.exec_basename,
                icon_name: entry.icon_name,
                icon_path,
                pinned: entry.pinned,
                recent_rank: entry.recent_rank,
            });
        }

        self.app_catalog_cache = next_cache;
        self.metadata_revision = self.metadata_revision.wrapping_add(1);
        self.dispatch(Action::SyncAppCatalog(core_entries));
    }

    /// Looks up cached ghost launcher metadata for `desktop_id` (falling back to any entry synced
    /// directly via [`Action::SyncAppCatalog`]).
    #[must_use]
    pub fn ghost_app_meta(&self, desktop_id: &str) -> Option<CachedGhostAppMeta> {
        if let Some(meta) = self.app_catalog_cache.get(desktop_id) {
            return Some(meta.clone());
        }
        self.core
            .app_catalog()
            .iter()
            .find(|e| e.desktop_id == desktop_id)
            .map(|e| CachedGhostAppMeta {
                desktop_id: e.desktop_id.clone(),
                name: if e.name.trim().is_empty() {
                    e.desktop_id.clone()
                } else {
                    e.name.clone()
                },
                app_id: if e.app_id.trim().is_empty() {
                    e.desktop_id.clone()
                } else {
                    e.app_id.clone()
                },
                exec_basename: e.exec_basename.clone(),
                icon_name: e.icon_name.clone(),
                icon_path: e.icon_path.clone(),
                exec_argv: Vec::new(),
                terminal: false,
            })
    }

    fn spawn_process_effect(&mut self, program: &str, args: &[String]) {
        #[cfg(test)]
        self.spawned_commands
            .push((program.to_owned(), args.to_vec()));
        info!(
            cmd = %program,
            ?args,
            wayland_display = %self.socket_name,
            xwayland_display = ?self.xwayland_display,
            "executing SpawnProcess effect"
        );
        let activation_token = self.mint_external_activation_token(None);
        let (xcursor_theme, cursor_size_px) = self.effective_cursor_config();
        let xcursor_size = cursor_size_px.to_string();
        let mut cmd = crate::rlimit::command(program);
        cmd.args(args)
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_ACTIVATION_TOKEN", &activation_token)
            .env("XCURSOR_SIZE", xcursor_size)
            .env("XCURSOR_THEME", xcursor_theme)
            .env_remove("WAYLAND_SOCKET");
        if std::env::var("RUST_LOG")
            .ok()
            .is_some_and(|v| v.starts_with("kylver="))
        {
            cmd.env_remove("RUST_LOG");
        }
        if let Some(ref xdisp) = self.xwayland_display {
            cmd.env("DISPLAY", xdisp);
        } else {
            cmd.env_remove("DISPLAY");
        }
        if let Err(err) = cmd.spawn() {
            self.xdg_activation_state
                .remove_token(&XdgActivationToken::from(activation_token));
            warn!(cmd = %program, error = %err, "failed to spawn process");
        }
    }

    /// Returns `true` if `xdg_wm_base::ping` hung-client checks should be sent for `id`.
    ///
    /// Always returns `false` for `ProcessFrozen` stashed windows so frozen clients are never
    /// falsely flagged as unresponsive.
    #[must_use]
    pub fn should_ping_window(&self, id: WindowId) -> bool {
        !self.stash.is_window_frozen(id)
    }

    /// Returns the shortest remaining duration until any stashed window's 250 ms freeze grace timer
    /// expires at `now`.
    #[must_use]
    pub fn next_stash_freeze_deadline(&self, now: Instant) -> Option<Duration> {
        self.stash.next_deadline(now)
    }

    /// Ingests an [`kylver_protocol::ipc::ActivitySnapshot`] pushed from `kylver-shell` over
    /// `kylver_shell_v1` v6 and re-evaluates all stashed windows.
    pub fn on_shell_activity_snapshot(&mut self, snapshot: kylver_protocol::ipc::ActivitySnapshot) {
        self.stash.on_activity_snapshot(snapshot);
        self.reevaluate_stashed_windows();
    }

    /// Shell-restart fail-safe: marks the shell activity snapshot stale so all new `FreezeUnit`
    /// transitions hold at `WaylandSuspended` until a fresh `sync_activity_snapshot` arrives.
    pub fn on_shell_activity_disconnected(&mut self) {
        self.stash.on_shell_disconnected();
    }

    /// Flushes outgoing Wayland events to all clients, explicitly probing per-client flush status
    /// for any `ClientId` currently owning a `ProcessFrozen` stashed window so sustained
    /// `WouldBlock` (`EAGAIN`) backpressure proactively thaws that client instead of letting
    /// `wayland-server` disconnect it.
    ///
    /// # Errors
    /// Returns any non-`WouldBlock` I/O error returned by `display.flush_clients()`.
    pub fn flush_display_clients(
        &mut self,
        display: &mut smithay::reexports::wayland_server::Display<Self>,
    ) -> std::io::Result<()> {
        let frozen_clients = self.frozen_window_client_ids();
        for client_id in frozen_clients {
            match display.backend().flush(Some(client_id.clone())) {
                Ok(()) => self.stash.clear_client_backpressure(&client_id),
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    self.on_frozen_client_flush_would_block(&client_id);
                }
                Err(_) => {}
            }
        }
        match display.flush_clients() {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(()),
            Err(err) => Err(err),
        }
    }

    /// Returns distinct Wayland [`ClientId`]s that currently own at least one `ProcessFrozen`
    /// window.
    fn frozen_window_client_ids(&self) -> Vec<ClientId> {
        let mut seen: HashSet<ClientId> = HashSet::new();
        let mut out = Vec::new();
        for win_id in self.stash.frozen_window_ids() {
            if let Some(ManagedWindow::Wayland(tl)) = self.windows.get(&win_id)
                && let Ok(client) = self.display_handle.get_client(tl.wl_surface().id())
            {
                let cid = client.id();
                if seen.insert(cid.clone()) {
                    out.push(cid);
                }
            }
        }
        out
    }

    /// Records a per-client `WouldBlock` (`EAGAIN`) flush event for `client_id` and proactively
    /// thaws its `ProcessFrozen` windows once backpressure becomes sustained.
    pub fn on_frozen_client_flush_would_block(&mut self, client_id: &ClientId) {
        let windows_for_client: Vec<WindowId> = self
            .stash
            .frozen_window_ids()
            .into_iter()
            .filter(|&win_id| {
                self.windows
                    .get(&win_id)
                    .and_then(|managed| match managed {
                        ManagedWindow::Wayland(tl) => self
                            .display_handle
                            .get_client(tl.wl_surface().id())
                            .ok()
                            .map(|c| c.id()),
                        ManagedWindow::X11(_) => None,
                    })
                    .as_ref()
                    == Some(client_id)
            })
            .collect();
        let transitions = self
            .stash
            .on_client_flush_backpressure(client_id.clone(), &windows_for_client);
        for (win_id, state) in transitions {
            self.mirror_window_suspend_state(win_id, state);
        }
    }

    /// Immediately thaws any `ProcessFrozen` windows owned by `client_id` (e.g. before reading a
    /// clipboard or primary-selection paste pipe from that client).
    pub(crate) fn thaw_frozen_windows_for_client(&mut self, client_id: &ClientId) {
        let matching_ids: Vec<WindowId> = self
            .windows
            .iter()
            .filter_map(|(&win_id, managed)| {
                let ManagedWindow::Wayland(tl) = managed else {
                    return None;
                };
                let cid = self
                    .display_handle
                    .get_client(tl.wl_surface().id())
                    .ok()?
                    .id();
                (&cid == client_id && self.stash.is_window_frozen(win_id)).then_some(win_id)
            })
            .collect();
        for win_id in matching_ids {
            if self.stash.thaw_window(win_id) {
                self.mirror_window_suspend_state(win_id, StashSuspendState::WaylandSuspended);
            }
        }
    }

    /// Resolves the native Wayland client ID and OS peer PID for `id` (never XWayland), preferring
    /// the PID captured at toplevel creation when available.
    fn wayland_client_and_pid(&self, id: WindowId) -> Option<(ClientId, Option<u32>)> {
        let ManagedWindow::Wayland(toplevel) = self.windows.get(&id)? else {
            return None;
        };
        let client = self
            .display_handle
            .get_client(toplevel.wl_surface().id())
            .ok()?;
        let pid = self
            .wayland_window_pidfds
            .get(&id)
            .map(|(captured_pid, _)| *captured_pid)
            .or_else(|| {
                client
                    .get_credentials(&self.display_handle)
                    .ok()
                    .and_then(|creds| u32::try_from(creds.pid).ok())
                    .filter(|&p| p > 0)
            });
        Some((client.id(), pid))
    }

    /// Captures the native Wayland client's `(pid, pidfd)` at toplevel creation so later systemd
    /// unit resolution is immune to connect-to-stash PID reuse.
    fn capture_wayland_window_pidfd(&mut self, id: WindowId) {
        let Some((_, Some(pid))) = self.wayland_client_and_pid(id) else {
            return;
        };
        if let Some(pidfd) = open_pidfd(pid) {
            self.wayland_window_pidfds.insert(id, (pid, pidfd));
        }
    }

    /// Resolves (with PID-level caching) the systemd user unit name for a native Wayland window
    /// `id` via its captured `pidfd` (never XWayland).
    fn resolve_wayland_window_systemd_unit(&mut self, id: WindowId) -> Option<String> {
        if let Some((pid, pidfd)) = self.wayland_window_pidfds.get(&id) {
            let pid = *pid;
            let borrowed = pidfd.as_fd();
            return self.stash.resolve_unit_for_pidfd_cached(borrowed, pid);
        }
        let (_, Some(pid)) = self.wayland_client_and_pid(id)? else {
            return None;
        };
        if let Some(pidfd) = open_pidfd(pid) {
            let resolved = self.stash.resolve_unit_for_pidfd_cached(pidfd.as_fd(), pid);
            self.wayland_window_pidfds.insert(id, (pid, pidfd));
            return resolved;
        }
        None
    }

    /// Builds the full safety evaluation context for a managed or core-only stashed window `id`.
    fn build_stash_window_context(&mut self, id: WindowId) -> Option<StashWindowContext> {
        let app_id = self.core.window(id)?.app_id.clone();

        enum WinKind {
            X11,
            Wayland(WlSurface),
            CoreOnly,
        }
        let kind = match self.windows.get(&id) {
            Some(ManagedWindow::X11(_)) => WinKind::X11,
            Some(ManagedWindow::Wayland(tl)) => WinKind::Wayland(tl.wl_surface().clone()),
            None => WinKind::CoreOnly,
        };

        match kind {
            WinKind::X11 => Some(StashWindowContext {
                id,
                app_id,
                is_wayland: false,
                client_pid: None,
                systemd_unit: None,
                live_windows_in_unit: 0,
                has_idle_inhibitor: false,
                is_being_captured: self.image_capture.is_window_captured(id)
                    || self.capture.is_recording_window(id),
                owns_selection: false,
                has_unsignaled_explicit_sync: false,
                has_active_child_workload: false,
            }),
            WinKind::Wayland(surface) => {
                let (client_id, client_pid) = match self.wayland_client_and_pid(id) {
                    Some((cid, pid)) => (Some(cid), pid),
                    None => (None, None),
                };
                let systemd_unit = self.resolve_wayland_window_systemd_unit(id);

                // Count all live managed Wayland windows sharing the resolved systemd unit (uses
                // cached per-PID resolution so zero redundant D-Bus RPCs occur).
                let live_windows_in_unit = if let Some(ref target_unit) = systemd_unit {
                    let other_wayland_ids: Vec<WindowId> = self
                        .windows
                        .iter()
                        .filter_map(|(&other_id, managed)| {
                            (other_id != id && matches!(managed, ManagedWindow::Wayland(_)))
                                .then_some(other_id)
                        })
                        .collect();
                    let mut count = 1_usize;
                    for other_id in other_wayland_ids {
                        if self
                            .resolve_wayland_window_systemd_unit(other_id)
                            .as_deref()
                            == Some(target_unit.as_str())
                        {
                            count += 1;
                        }
                    }
                    count
                } else {
                    0
                };

                let has_idle_inhibitor = self.idle_tracker.surface_has_inhibitor(&surface)
                    || client_id.as_ref().is_some_and(|cid| {
                        self.idle_tracker
                            .client_has_inhibitor(&self.display_handle, cid)
                    });
                let is_being_captured = self.image_capture.is_window_captured(id)
                    || self.capture.is_recording_window(id);
                let owns_selection = client_id.as_ref().is_some_and(|cid| {
                    self.clipboard_owner_client.as_ref() == Some(cid)
                        || self.primary_selection_owner_client.as_ref() == Some(cid)
                });
                let has_unsignaled_explicit_sync = {
                    #[cfg(test)]
                    let test_flag = self.test_unsignaled_sync_windows.contains(&id);
                    #[cfg(not(test))]
                    let test_flag = false;
                    test_flag || surface_has_unsignaled_acquire_point(&surface)
                };
                let has_active_child_workload = {
                    #[cfg(test)]
                    let active = false;
                    #[cfg(not(test))]
                    let active = client_pid
                        .is_some_and(crate::stash::process_has_active_pty_or_child_workload);
                    active
                };

                Some(StashWindowContext {
                    id,
                    app_id,
                    is_wayland: true,
                    client_pid,
                    systemd_unit,
                    live_windows_in_unit,
                    has_idle_inhibitor,
                    is_being_captured,
                    owns_selection,
                    has_unsignaled_explicit_sync,
                    has_active_child_workload,
                })
            }
            WinKind::CoreOnly => Some(StashWindowContext {
                id,
                app_id,
                is_wayland: true,
                client_pid: None,
                systemd_unit: None,
                live_windows_in_unit: 0,
                has_idle_inhibitor: false,
                is_being_captured: self.image_capture.is_window_captured(id)
                    || self.capture.is_recording_window(id),
                owns_selection: false,
                has_unsignaled_explicit_sync: false,
                has_active_child_workload: false,
            }),
        }
    }

    fn mirror_window_suspend_state(&mut self, id: WindowId, state: StashSuspendState) {
        let _ = kylver_core::reduce_with_layout(
            &mut self.core,
            Action::WindowSuspendStateChanged { id, state },
            None,
        );
        self.needs_redraw = true;
        self.decorations_dirty = true;
    }

    fn apply_stash_eval_decision(&mut self, id: WindowId, decision: StashEvalDecision) {
        match self.windows.get(&id) {
            Some(ManagedWindow::Wayland(toplevel)) => {
                let needs_configure = toplevel.with_pending_state(|pending| {
                    let had_suspended = pending.states.contains(xdg_toplevel::State::Suspended);
                    let had_activated = pending.states.contains(xdg_toplevel::State::Activated);
                    let had_fullscreen = pending.states.contains(xdg_toplevel::State::Fullscreen);
                    pending.states.unset(xdg_toplevel::State::Activated);
                    pending.states.unset(xdg_toplevel::State::Fullscreen);
                    if decision.set_wayland_suspended {
                        pending.states.set(xdg_toplevel::State::Suspended);
                    } else {
                        pending.states.unset(xdg_toplevel::State::Suspended);
                    }
                    had_activated
                        || had_fullscreen
                        || (had_suspended != decision.set_wayland_suspended)
                });
                if needs_configure {
                    toplevel.send_configure();
                }
            }
            Some(ManagedWindow::X11(x11)) => {
                let _ = x11.set_fullscreen(false);
                let _ = x11.set_activated(false);
            }
            None => {}
        }
        self.mirror_window_suspend_state(id, decision.state);
    }

    /// Evaluates keep-active exemptions and freeze eligibility for a single stashed window `id`.
    pub fn evaluate_stash_suspend_for_window(&mut self, id: WindowId, now: Instant) {
        if !self.core.is_window_stashed(id) {
            return;
        }
        let Some(ctx) = self.build_stash_window_context(id) else {
            return;
        };
        let decision = self.stash.evaluate_window(&ctx, now);
        self.apply_stash_eval_decision(id, decision);
    }

    /// Re-evaluates all currently stashed windows (called when `ActivitySnapshot`, idle
    /// inhibitors, toplevel captures, selection ownership, or `[stash]` config changes).
    pub fn reevaluate_stashed_windows(&mut self) {
        let stashed_ids = self.core.stashed_window_order();
        if stashed_ids.is_empty() {
            return;
        }
        let now = Instant::now();
        for id in stashed_ids {
            self.evaluate_stash_suspend_for_window(id, now);
        }
    }

    /// Advances stashed-window 250 ms freeze grace timers at `now` and mirrors any resulting
    /// [`StashSuspendState`] transitions into `kylver-core`.
    ///
    /// Performs an O(1) early return when no freeze deadline is currently due (zero per-frame
    /// D-Bus/proc overhead). Returns `true` if any stashed window transitioned state.
    pub fn tick_stash_suspend(&mut self, now: Instant) -> bool {
        if !self.stash.has_due_freeze(now) {
            return false;
        }
        let due_ids = self.stash.due_freeze_window_ids(now);
        let mut contexts = Vec::with_capacity(due_ids.len());
        for id in due_ids {
            if self.core.is_window_stashed(id)
                && let Some(ctx) = self.build_stash_window_context(id)
            {
                contexts.push(ctx);
            }
        }
        if contexts.is_empty() {
            return false;
        }
        let transitions = self.stash.tick(now, &contexts);
        if transitions.is_empty() {
            return false;
        }
        for (id, next_state) in transitions {
            if next_state == StashSuspendState::StashedExempt
                && let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&id)
            {
                let was_suspended = toplevel.with_pending_state(|pending| {
                    let had = pending.states.contains(xdg_toplevel::State::Suspended);
                    pending.states.unset(xdg_toplevel::State::Suspended);
                    had
                });
                if was_suspended {
                    toplevel.send_configure();
                }
            }
            self.mirror_window_suspend_state(id, next_state);
        }
        self.push_shell_state_snapshot();
        true
    }

    /// Records a close request sent while overview is active for `"Save changes?"` modal rescue.
    fn record_overview_close_request(&mut self, id: WindowId, now: Instant) {
        self.recent_overview_close_requests
            .retain(|_, &mut at| now.saturating_duration_since(at) <= OVERVIEW_CLOSE_RESCUE_WINDOW);
        if self.core.is_overview_active() {
            self.recent_overview_close_requests.insert(id, now);
        }
    }

    fn has_fresh_overview_close_request(&mut self, id: WindowId, now: Instant) -> bool {
        self.recent_overview_close_requests
            .retain(|_, &mut at| now.saturating_duration_since(at) <= OVERVIEW_CLOSE_RESCUE_WINDOW);
        self.recent_overview_close_requests.contains_key(&id)
    }

    /// Rescues a close-triggered `"Save changes?"` modal dialog (or activation) so a stashed or
    /// off-workspace window prompting the user is never stranded behind overview or hidden in
    /// Stash: unstashes the parent (if stashed), exits overview directly onto that
    /// workspace/monitor, and focuses the modal dialog.
    fn rescue_overview_close_modal(
        &mut self,
        parent_id: WindowId,
        modal_child_id: Option<WindowId>,
    ) {
        self.recent_overview_close_requests.remove(&parent_id);
        let Some(parent_win) = self.core.window(parent_id).cloned() else {
            return;
        };

        let target_workspace = if parent_win.stashed {
            if self.core.is_overview_active() {
                self.dispatch(Action::CloseOverview {
                    mode: CloseOverviewMode::Cancel,
                });
            }
            let dest_ws = self.core.active_workspace();
            self.dispatch(Action::UnstashWindow {
                id: parent_id,
                target_workspace: dest_ws,
            });
            dest_ws
        } else {
            let parent_ws = parent_win.workspace;
            let parent_output = self.core.output_for_window(parent_id);
            if self.core.is_overview_active() {
                self.dispatch(Action::CloseOverview {
                    mode: CloseOverviewMode::Cancel,
                });
            }
            if let Some(out_id) = parent_output
                && out_id != self.core.focused_output()
            {
                self.dispatch(Action::FocusOutput { id: out_id });
            }
            if self.core.active_workspace() != parent_ws {
                self.dispatch(Action::SwitchWorkspace(parent_ws));
            }
            parent_ws
        };

        if let Some(child_id) = modal_child_id {
            if self
                .core
                .window(child_id)
                .is_some_and(|w| w.workspace != target_workspace)
            {
                self.dispatch(Action::MoveWindowsToWorkspace {
                    windows: vec![child_id],
                    workspace: target_workspace,
                });
            }
            if self.modal_windows.contains(&child_id)
                && let Some(ManagedWindow::Wayland(tl)) = self.windows.get(&child_id).cloned()
            {
                self.apply_modal_presentation(child_id, &tl);
            }
            self.dispatch(Action::FocusWindow { id: child_id });
        } else {
            self.dispatch(Action::FocusWindow { id: parent_id });
        }

        info!(
            parent_id = parent_id.0,
            modal_child_id = ?modal_child_id.map(|w| w.0),
            target_workspace,
            "rescued close-triggered modal dialog out of overview/stash"
        );
    }

    /// Resolves the immediate transient/modal parent window for either a Wayland `xdg_toplevel`
    /// (`xdg_toplevel::set_parent`) or an XWayland `X11Surface` (`WM_TRANSIENT_FOR`).
    fn transient_parent_window(&self, window_id: WindowId) -> Option<WindowId> {
        match self.windows.get(&window_id)? {
            ManagedWindow::Wayland(_) => self.modal_parent_window(window_id),
            ManagedWindow::X11(x11) => {
                let parent_x11_id = x11.is_transient_for()?;
                let parent_id = *self.x11_to_window.get(&parent_x11_id)?;
                (parent_id != window_id && self.core.window(parent_id).is_some())
                    .then_some(parent_id)
            }
        }
    }

    pub(crate) fn maybe_rescue_overview_close_modal_for_child(
        &mut self,
        child_id: WindowId,
    ) -> bool {
        if !self.core.is_overview_active() || self.core.is_locked() {
            return false;
        }
        let Some(parent_id) = self.transient_parent_window(child_id) else {
            return false;
        };
        if !self.has_fresh_overview_close_request(parent_id, Instant::now()) {
            return false;
        }
        self.rescue_overview_close_modal(parent_id, Some(child_id));
        true
    }

    fn maybe_rescue_overview_close_activation(&mut self, target_id: WindowId) -> bool {
        if !self.core.is_overview_active() || self.core.is_locked() {
            return false;
        }
        let now = Instant::now();
        if self.has_fresh_overview_close_request(target_id, now) {
            self.rescue_overview_close_modal(target_id, None);
            return true;
        }
        if let Some(parent_id) = self.transient_parent_window(target_id)
            && self.has_fresh_overview_close_request(parent_id, now)
        {
            self.rescue_overview_close_modal(parent_id, Some(target_id));
            return true;
        }
        false
    }

    /// Synchronously thaws any frozen systemd unit and clears `xdg_toplevel::State::Suspended`
    /// before closing a stashed Wayland toplevel so the client wakes promptly to process
    /// `xdg_toplevel::close` (e.g. `"Save changes?"` dialogs).
    fn wake_stashed_toplevel_before_close(&mut self, id: WindowId) {
        if !self.core.is_window_stashed(id) {
            return;
        }
        if self.stash.thaw_window(id) {
            self.mirror_window_suspend_state(id, StashSuspendState::WaylandSuspended);
        }
        if let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&id) {
            let was_suspended = toplevel.with_pending_state(|pending| {
                let had = pending.states.contains(xdg_toplevel::State::Suspended);
                pending.states.unset(xdg_toplevel::State::Suspended);
                had
            });
            if was_suspended {
                toplevel.send_configure();
            }
        }
    }

    /// Sends a graceful close request to window `id`. Returns `true` if the window exists.
    pub fn close_window(&mut self, id: WindowId) -> bool {
        if !self.windows.contains_key(&id) {
            return false;
        }
        self.record_overview_close_request(id, Instant::now());
        self.wake_stashed_toplevel_before_close(id);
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
        if let Some(removed) = self.shell.remove_panel(id) {
            self.prune_touch_points_for_surface(&removed.surface.id());
            self.sync_shell_exclusive_zone();
            self.sync_shell_keyboard_focus();
            let time_ms = u32::try_from(self.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
            self.refresh_pointer_focus(time_ms);
            self.recompute_idle_inhibition(Instant::now());
            self.push_shell_state_snapshot();
            self.needs_redraw = true;
        }
    }

    /// Recomputes per-output exclusive zone insets from visible `kylver-shell` panels (or restores
    /// [`Self::default_top_inset`] when no shell panels are mounted) and dispatches
    /// [`Action::SetOutputInsets`] for every output whose insets changed.
    pub fn sync_shell_exclusive_zone(&mut self) {
        let output_ids: Vec<OutputId> = self.core.outputs().keys().copied().collect();
        if output_ids.is_empty() {
            let target_inset = if self.shell.has_mounted_panels() {
                self.shell.top_exclusive_inset()
            } else {
                self.default_top_inset
            };
            if self.core.top_inset() != target_inset {
                self.dispatch(Action::SetTopInset(target_inset));
            }
            return;
        }

        let focused = self.core.focused_output();
        let has_panels = self.shell.has_mounted_panels();
        for output_id in output_ids {
            let insets = if has_panels {
                self.shell.exclusive_insets_for_output(output_id, focused)
            } else {
                OutputInsets::new(self.default_top_inset, 0, 0, 0)
            };
            if self
                .core
                .output(output_id)
                .is_some_and(|out| out.insets != insets)
            {
                self.dispatch(Action::SetOutputInsets {
                    output: output_id,
                    insets,
                });
            }
        }
    }

    /// Synchronizes seat keyboard focus with active `ext-session-lock-v1` lock surfaces while
    /// locked, or visible `kylver-shell` panels requesting [`KeyboardInteractivity::Exclusive`],
    /// restoring managed window focus when none are visible.
    pub fn sync_shell_keyboard_focus(&mut self) {
        if self.core.is_locked() {
            self.sync_lock_keyboard_focus();
            return;
        }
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

        // If keyboard focus was on a shell panel or lock surface that is now gone, hidden, or no
        // longer interactive, restore keyboard focus to the currently focused managed window.
        let should_restore = match self.keyboard.current_focus() {
            Some(FocusTarget::ShellPanel(ref surf)) => {
                self.shell.panel_for_surface(surf).is_none_or(|panel| {
                    !panel.visible
                        || panel.keyboard_interactivity != KeyboardInteractivity::OnDemand
                })
            }
            Some(FocusTarget::LockSurface(_)) => true,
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

    /// Immediately acknowledges any pending `commit_frame`s with `frame_done` for both
    /// `kylver_shell_panel_v1` and `kylver_rune_surface_v1` when no GPU `MemfdPanelHost` is
    /// available (headless or fallback mode).
    pub fn ack_headless_shell_frames(&mut self) {
        for panel in self.shell.panels_mut() {
            for old in panel.superseded_atlas_commits.drain(..) {
                if panel.resource.is_alive() {
                    panel.resource.frame_done(old.slot_idx, old.frame_seq);
                }
            }
            if let Some(meta) = panel.pending_commit.take() {
                panel.last_frame_seq = Some(meta.frame_seq);
                if panel.resource.is_alive() {
                    panel.resource.frame_done(meta.slot_idx, meta.frame_seq);
                }
            }
        }
        let _ = self.rune_surfaces.prune_dead_surfaces();
        for record in self.rune_surfaces.surfaces_mut() {
            for old in record.superseded_atlas_commits.drain(..) {
                if record.resource.is_alive() {
                    record.resource.frame_done(old.slot_idx, old.frame_seq);
                }
            }
            if let Some(meta) = record.pending_commit.take() {
                record.last_frame_seq = Some(meta.frame_seq);
                if record.resource.is_alive() {
                    record.resource.frame_done(meta.slot_idx, meta.frame_seq);
                }
            }
        }
        let _ = self.poll_session_lock();
    }

    /// Resolves the [`ManagedOutput`] hosting `panel` (its pinned output if set, otherwise the
    /// currently focused or primary output).
    #[must_use]
    pub fn panel_output(&self, panel: &ShellPanelRecord) -> Option<&ManagedOutput> {
        panel
            .output_id
            .and_then(|id| self.outputs.get(id))
            .or_else(|| self.focused_output())
            .or_else(|| self.primary_output())
    }

    /// Hit-tests visible `kylver-shell` panels front-to-back (`Overlay` → `Top` → `Bar` →
    /// `Bottom` → `Background`) at the current global logical pointer position.
    #[must_use]
    pub fn shell_panel_under_pointer(&self) -> Option<(FocusTarget, Point<f64, Logical>)> {
        self.shell_panel_under_pointer_in_layers(0, 4)
    }

    fn shell_panel_under_pointer_in_layers(
        &self,
        min_rank: u8,
        max_rank: u8,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        self.shell_panel_under_point_in_layers(self.pointer_location, min_rank, max_rank)
    }

    fn shell_panel_under_point_in_layers(
        &self,
        pos: Point<f64, Logical>,
        min_rank: u8,
        max_rank: u8,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        let px = pos.x;
        let py = pos.y;

        for panel in self.shell.visible_panels_front_to_back() {
            if panel.role == PanelRole::Hud {
                continue;
            }
            let rank = panel_layer_rank(panel.layer);
            if rank < min_rank || rank > max_rank {
                continue;
            }
            let (out_x, out_y, has_fullscreen) = if let Some(out) = self.panel_output(panel) {
                if !out.is_independent() {
                    continue;
                }
                (
                    f64::from(out.logical_rect.x),
                    f64::from(out.logical_rect.y),
                    self.core.has_fullscreen_on_output(out.id),
                )
            } else {
                (0.0, 0.0, self.core.has_active_fullscreen())
            };
            if has_fullscreen && panel.layer != PanelLayer::Overlay {
                continue;
            }
            let local_px = px - out_x;
            let local_py = py - out_y;
            if shell_panel_contains_input_point(panel, local_px, local_py) {
                let origin: Point<f64, Logical> = (
                    out_x + f64::from(panel.geometry.x),
                    out_y + f64::from(panel.geometry.y),
                )
                    .into();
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

    /// Consumes the pending inactive-workspace explicit-sync commit flag.
    #[must_use]
    pub fn take_inactive_sync_commit(&mut self) -> bool {
        std::mem::replace(&mut self.inactive_sync_commit, false)
    }

    /// Returns `true` if `win_id` is currently visible on any enabled output (on an active
    /// workspace, in overview mode, or during a workspace slide transition).
    #[must_use]
    pub fn is_window_visible(&self, win_id: WindowId) -> bool {
        if self.core.is_overview_active() || self.reconciler.is_workspace_sliding() {
            return true;
        }
        self.core
            .window(win_id)
            .is_some_and(|w| self.core.is_workspace_visible(w.workspace))
    }

    /// Maximum parent-chain traversal depth when resolving a surface's root across alternating
    /// `wl_subsurface` and `xdg_popup` ancestors.
    const MAX_SURFACE_PARENT_DEPTH: usize = 64;

    /// Walks alternating `wl_subsurface` parents and `xdg_popup` roots up to
    /// [`Self::MAX_SURFACE_PARENT_DEPTH`] steps, returning `None` if the parent chain exceeds the
    /// safety bound.
    #[must_use]
    fn resolve_surface_root(&self, surface: &WlSurface) -> Option<WlSurface> {
        let mut cur = surface.clone();
        for _ in 0..Self::MAX_SURFACE_PARENT_DEPTH {
            let next = if let Some(parent) = get_parent(&cur) {
                parent
            } else if let Some(popup) = self.popups.find_popup(&cur)
                && let Ok(popup_root) = find_popup_root_surface(&popup)
            {
                popup_root
            } else {
                return Some(cur);
            };
            if next == cur {
                return Some(cur);
            }
            cur = next;
        }
        None
    }

    /// Resolves the managed [`WindowId`] owning `surface`, walking subsurface parents and
    /// `xdg_popup` chains up to [`Self::MAX_SURFACE_PARENT_DEPTH`] steps.
    #[must_use]
    fn window_id_for_surface(&self, surface: &WlSurface) -> Option<WindowId> {
        let root = self.resolve_surface_root(surface)?;
        self.surface_to_window.get(&root.id()).copied()
    }

    /// Evaluates whether `surface` is currently visible on an active output for
    /// `zwp_idle_inhibit_manager_v1` purposes.
    ///
    /// While the session is locked, background windows and desktop shell panels are censored and
    /// never inhibit idle; only a committed, live `ext_session_lock_surface_v1` that explicitly
    /// created an inhibitor counts as visible.
    #[must_use]
    pub fn is_surface_visible_for_idle_inhibit(&self, surface: &WlSurface) -> bool {
        if !surface.is_alive() {
            return false;
        }
        let Some(root) = self.resolve_surface_root(surface) else {
            return false;
        };

        if self.core.is_locked() {
            return self.session_lock.live_surfaces().any(|entry| {
                entry.committed_frame && entry.lock_surface.wl_surface().id() == root.id()
            });
        }

        if let Some(&win_id) = self.surface_to_window.get(&root.id()) {
            return self.core.window(win_id).is_some_and(|w| {
                self.core.is_workspace_visible(w.workspace)
                    && !w.desired_pose.hidden
                    && w.desired_pose.opacity > 0.01
            });
        }

        self.shell.panel_for_surface(&root).is_some_and(|panel| {
            panel.visible
                && panel
                    .output_id
                    .is_none_or(|oid| self.outputs.get(oid).is_some_and(|out| out.enabled))
        })
    }

    /// Prunes dead `zwp_idle_inhibit_manager_v1` surfaces, recomputes effective visibility across
    /// active workspaces, visible shell panels, and active lock surfaces, and updates
    /// [`Self::idle_tracker`] inhibition state at `now`.
    pub fn recompute_idle_inhibition(&mut self, now: Instant) {
        let _ = self.idle_tracker.prune_dead_inhibitors();
        if self.idle_tracker.inhibitor_surface_count() == 0 && !self.idle_tracker.is_inhibited() {
            return;
        }
        let any_visible = self
            .idle_tracker
            .inhibiting_surfaces()
            .any(|surface| self.is_surface_visible_for_idle_inhibit(surface));
        self.idle_tracker.set_inhibited(any_visible, now);
    }

    /// Records user input activity at `now`, resetting all `ext-idle-notify-v1` timers and
    /// emitting `resumed` for any currently idled notifications.
    pub fn notify_user_activity(&mut self, now: Instant) {
        self.idle_tracker.notify_activity(now);
    }

    /// Returns the shortest remaining [`Duration`] until the next `ext-idle-notify-v1` deadline
    /// at `now`, or `None` when no non-idled, uninhibited notifications are pending.
    #[must_use]
    pub fn next_idle_deadline(&self, now: Instant) -> Option<Duration> {
        self.idle_tracker.next_deadline(now)
    }

    /// Reconciles `zwp_idle_inhibit_manager_v1` surface liveness/visibility and polls all
    /// `ext-idle-notify-v1` timers at `now`, emitting `idled` events for expired deadlines.
    pub fn poll_idle_notifications(&mut self, now: Instant) {
        self.recompute_idle_inhibition(now);
        let _ = self.idle_tracker.poll(now);
    }

    /// Dispatches a DPMS power request (from `kylver_shell_manager_v1.set_dpms` or control IPC)
    /// targeting an optional connector name (`None` targets all connected outputs).
    pub fn request_dpms(&mut self, mode: DpmsMode, target_output: Option<String>) {
        self.pending_dpms_target_output = target_output;
        self.dispatch(Action::SetDpms(mode));
        self.pending_dpms_target_output = None;
    }

    /// Broadcasts `kylver_shell_manager_v1.dpms_changed(output_name, powered)` to v4+ shell
    /// managers only when the effective power state for `output_name` changed.
    fn broadcast_dpms_if_changed(&mut self, output_name: &str, powered: bool) {
        if self.last_broadcast_dpms.get(output_name) == Some(&powered) {
            return;
        }
        self.last_broadcast_dpms
            .insert(output_name.to_owned(), powered);
        self.shell.broadcast_dpms_changed(output_name, powered);
    }

    /// Takes the latest pending `(powered, optional_output_name)` DPMS power state transition
    /// emitted by [`Effect::ApplyDpms`] for hardware/nested backends to execute.
    #[must_use]
    pub fn take_pending_dpms_apply(&mut self) -> Option<(bool, Option<String>)> {
        self.pending_dpms_apply.take()
    }

    /// Broadcasts `kylver_shell_manager_v1.lock_state_changed(locked, secure)` to v4+ shell
    /// managers whenever `(self.core.is_locked(), self.is_session_lock_secure())` transitions.
    pub(crate) fn sync_lock_state_broadcast(&mut self) {
        let current = (self.core.is_locked(), self.is_session_lock_secure());
        if current != self.last_broadcast_lock_state {
            self.last_broadcast_lock_state = current;
            self.shell
                .broadcast_lock_state_changed(current.0, current.1);
        }
    }

    /// Advances critically damped window pose and SSD decoration springs by elapsed frame time.
    /// Returns `true` if any animation is still in progress.
    pub fn tick_animations(&mut self) -> bool {
        let _ = self.poll_session_lock();
        let now = Instant::now();
        let dt = now.saturating_duration_since(self.last_tick).as_secs_f32();
        self.last_tick = now;
        let scale_was_animating = self.reconciler.is_scale_animating();
        let slide_was_active = self.reconciler.is_workspace_sliding();
        let prev_geom_rev = self.reconciler.geometry_revision();
        let snap = self.theme_store.snapshot();
        let pose_anim = self.reconciler.reconcile_with_animations(
            &self.core,
            dt,
            snap.tokens.motion.animations_enabled,
        );
        if self.decorations_dirty
            || scale_was_animating
            || self.reconciler.is_scale_animating()
            || slide_was_active != self.reconciler.is_workspace_sliding()
        {
            self.sync_window_decorations_state(&snap);
        }
        let ssd_anim = self
            .ssd_engine
            .tick(dt, snap.tokens.motion.animations_enabled);
        if self.reconciler.geometry_revision() != prev_geom_rev {
            self.sync_pointer_focus_if_changed(self.elapsed_ms());
        }
        let bell_anim = self.visual_bell_alpha(now) > 0.0;
        pose_anim || ssd_anim || bell_anim
    }

    /// Evaluates active `.luau` window decoration rules for every visible window (including
    /// outgoing workspace windows sliding off-screen), advances decoration springs/clocks by
    /// `dt_secs`, and prunes closed windows.
    pub fn update_window_decorations(&mut self, dt_secs: f32) -> bool {
        let snap = self.theme_store.snapshot();
        self.sync_window_decorations_state(&snap);
        self.ssd_engine
            .tick(dt_secs, snap.tokens.motion.animations_enabled)
    }

    fn sync_window_decorations_state(&mut self, snap: &ThemeSnapshot) {
        #[cfg(test)]
        {
            self.decoration_sync_count += 1;
        }
        let theme_rev = snap.revision ^ self.decoration_registry.revision().rotate_left(32);
        let focused_id = self.core.focused_window();
        let grabbed_id = self.core.grabbed_window();
        let drop_target_id = self.core.active_drop_target();
        let overview = self.core.overview();
        let visible_windows = self.reconciler.visible_windows(&self.core);

        let windows = &self.windows;
        let core = &self.core;
        self.ssd_engine
            .prune_closed_with(|id| windows.contains_key(&id) || core.window(id).is_some());

        for entry in &visible_windows {
            let Some(win) = self.core.window(entry.id) else {
                continue;
            };
            let window_count = visible_windows
                .iter()
                .filter(|other| other.workspace == entry.workspace)
                .count();
            let layout_id = self.core.workspace_layout_id(entry.workspace);
            let xwayland = matches!(self.windows.get(&entry.id), Some(ManagedWindow::X11(_)));
            let ctx = WindowDecorationContext {
                window_id: entry.id,
                focused: !entry.outgoing && focused_id == Some(entry.id),
                grabbed: !entry.outgoing && grabbed_id == Some(entry.id),
                drop_target: !entry.outgoing && drop_target_id == Some(entry.id),
                floating: win.floating,
                fullscreen: win.fullscreen,
                urgent: win.urgent,
                xwayland,
                is_light: snap.tokens.is_light,
                decoration_style: entry.pose.decorations,
                layout_id,
                workspace: entry.workspace,
                window_count,
                app_id: &win.app_id,
                title: &win.title,
                in_overview: entry.in_overview,
                overview_selected: entry.in_overview
                    && !entry.outgoing
                    && overview.selected == Some(entry.id),
                overview_hovered: entry.in_overview
                    && !entry.outgoing
                    && overview.hovered == Some(entry.id),
                scale: entry.pose.scale,
                tab_strip: entry.pose.tab_strip.as_ref(),
            };
            self.ssd_engine.update_window(
                &mut self.decoration_registry,
                &ctx,
                &snap.tokens,
                theme_rev,
            );
        }

        self.decorations_dirty = false;
    }

    /// Returns the reconciled visual [`WindowPose`] for `id`, falling back to its desired pose
    /// (with live overview scroll offset applied when overview mode is active).
    #[must_use]
    pub fn visual_pose(&self, id: WindowId) -> Option<WindowPose> {
        self.reconciler.visual_pose(id).or_else(|| {
            let mut pose = self.core.window(id)?.desired_pose.clone();
            if self.core.is_overview_active() {
                let (sx, sy) = self.reconciler.overview_scroll_offset();
                pose.rect.x -= sx;
                pose.rect.y -= sy;
            }
            Some(pose)
        })
    }

    fn window_at_visual(&self, px: f32, py: f32) -> Option<(WindowId, f32, f32)> {
        let mut best = if let Some(hit) = self.reconciler.window_at(px, py) {
            Some(hit)
        } else if let Some(hit) = self.core.window_at(px, py) {
            let on_non_focused_ws = self
                .core
                .window(hit.0)
                .is_some_and(|w| w.workspace != self.core.active_workspace());
            if on_non_focused_ws
                || (!self.reconciler.is_workspace_sliding()
                    && self.reconciler.visible_windows(&self.core).is_empty())
            {
                Some(hit)
            } else {
                None
            }
        } else {
            None
        };

        if !self.modal_windows.is_empty() && !self.reconciler.is_workspace_sliding() {
            let mut best_key = best.map(|(id, _, _)| {
                let z = self
                    .visual_pose(id)
                    .map_or(0, |pose| self.effective_modal_z_index(id, pose.z_index));
                (z, id)
            });
            for &modal_id in &self.modal_windows {
                let Some(win) = self.core.window(modal_id) else {
                    continue;
                };
                if !self.core.is_workspace_visible(win.workspace) {
                    continue;
                }
                let Some(pose) = self.visual_pose(modal_id) else {
                    continue;
                };
                if pose.hidden || pose.opacity <= 0.01 {
                    continue;
                }
                let vis_w = (pose.rect.width * pose.scale).max(1.0);
                let vis_h = (pose.rect.height * pose.scale).max(1.0);
                let vis_x = pose.rect.x + (pose.rect.width - vis_w) * pose.anchor.x;
                let vis_y = pose.rect.y + (pose.rect.height - vis_h) * pose.anchor.y;
                if px < vis_x || py < vis_y || px >= vis_x + vis_w || py >= vis_y + vis_h {
                    continue;
                }
                let key = (
                    self.effective_modal_z_index(modal_id, pose.z_index),
                    modal_id,
                );
                if best_key.is_none_or(|cur| key > cur) {
                    best_key = Some(key);
                    best = Some((modal_id, vis_x, vis_y));
                }
            }
        }

        best
    }

    fn raw_modal_parent_window(&self, window_id: WindowId) -> Option<WindowId> {
        let ManagedWindow::Wayland(toplevel) = self.windows.get(&window_id)? else {
            return None;
        };
        let parent_surface = toplevel.parent()?;
        let parent_id = *self.surface_to_window.get(&parent_surface.id())?;
        (parent_id != window_id && self.core.window(parent_id).is_some()).then_some(parent_id)
    }

    /// Returns the immediate managed parent [`WindowId`] of a Wayland `xdg_toplevel` window, if
    /// `xdg_toplevel::set_parent` points to a distinct live managed window.
    ///
    /// Cycles in `xdg_toplevel::set_parent` (e.g. `A <-> B`) are broken deterministically by
    /// ignoring the outgoing edge from the lowest [`WindowId`] in the cycle so the effective
    /// modal-parent relation is strictly a DAG.
    #[must_use]
    pub fn modal_parent_window(&self, window_id: WindowId) -> Option<WindowId> {
        resolve_acyclic_modal_parent(window_id, |id| self.raw_modal_parent_window(id))
    }

    /// Resolves the topmost active mapped `xdg_dialog_v1` modal descendant of `window_id` on the
    /// same workspace (walking transitive modal chains with bounded depth and cycle protection).
    ///
    /// Returns `None` if `window_id` has no active modal children on its workspace.
    #[must_use]
    pub fn topmost_modal_descendant(&self, window_id: WindowId) -> Option<WindowId> {
        if self.modal_windows.is_empty() {
            return None;
        }
        let parent_ws = self.core.window(window_id)?.workspace;
        let mut visited = [WindowId(0); MAX_MODAL_CHAIN_DEPTH];
        visited[0] = window_id;
        let mut visited_len = 1usize;

        let mut current = window_id;
        let mut deepest: Option<WindowId> = None;

        for _ in 0..MAX_MODAL_CHAIN_DEPTH {
            let mut next_child: Option<(i32, WindowId)> = None;
            for &candidate in &self.modal_windows {
                if visited[..visited_len].contains(&candidate) {
                    continue;
                }
                let Some(win) = self.core.window(candidate) else {
                    continue;
                };
                if win.workspace != parent_ws {
                    continue;
                }
                if self.modal_parent_window(candidate) != Some(current) {
                    continue;
                }
                let z = self
                    .visual_pose(candidate)
                    .map_or(win.desired_pose.z_index, |pose| pose.z_index);
                if next_child.is_none_or(|cur| (z, candidate) > cur) {
                    next_child = Some((z, candidate));
                }
            }

            let Some((_, child_id)) = next_child else {
                break;
            };
            deepest = Some(child_id);
            if visited_len >= MAX_MODAL_CHAIN_DEPTH {
                break;
            }
            visited[visited_len] = child_id;
            visited_len += 1;
            current = child_id;
        }

        deepest
    }

    /// Returns `true` when `window_id` currently has at least one active mapped modal child on
    /// the same workspace (used for parent dim scrims and focus interception).
    #[must_use]
    pub fn has_active_modal_child(&self, window_id: WindowId) -> bool {
        self.topmost_modal_descendant(window_id).is_some()
    }

    /// Computes the effective stacking `z_index` for `win_id`, guaranteeing that every active
    /// `xdg_dialog_v1` modal dialog stacks strictly above its parent (including fullscreen or
    /// floating parents and transitive modal chains) with zero heap allocation and cycle safety.
    #[must_use]
    pub(crate) fn effective_modal_z_index(&self, win_id: WindowId, base_z: i32) -> i32 {
        if self.modal_windows.is_empty() || !self.modal_windows.contains(&win_id) {
            return base_z;
        }
        let Some(win_ws) = self.core.window(win_id).map(|w| w.workspace) else {
            return base_z;
        };

        let mut chain = [(win_id, base_z); MAX_MODAL_CHAIN_DEPTH];
        let mut len = 1usize;
        let mut cursor = win_id;

        while len < MAX_MODAL_CHAIN_DEPTH {
            let Some(parent_id) = self.modal_parent_window(cursor) else {
                break;
            };
            if chain[..len].iter().any(|&(seen, _)| seen == parent_id) {
                break;
            }
            let Some(parent_win) = self.core.window(parent_id) else {
                break;
            };
            if parent_win.workspace != win_ws {
                break;
            }
            let parent_z = self
                .reconciler
                .visual_pose_ref(parent_id)
                .map_or(parent_win.desired_pose.z_index, |(pose, _, _)| pose.z_index);
            chain[len] = (parent_id, parent_z);
            len += 1;
            cursor = parent_id;
            if !self.modal_windows.contains(&parent_id) {
                break;
            }
        }

        // Walk from root-most ancestor back down to `win_id`, ensuring each modal child exceeds
        // its parent's effective z-index by at least 1.
        let mut effective = chain[len - 1].1;
        for idx in (0..len - 1).rev() {
            effective = chain[idx].1.max(effective.saturating_add(1));
        }
        effective
    }

    /// Mirrors the current acyclic `xdg_dialog_v1` modal parent graph into [`kylver_core::CompositorState`]
    /// so fullscreen focus checks preserve a fullscreen ancestor while its modal child is focused.
    fn sync_core_modal_parents(&mut self) {
        let links: Vec<(WindowId, WindowId)> = self
            .modal_windows
            .iter()
            .filter_map(|&modal_id| {
                self.modal_parent_window(modal_id)
                    .map(|parent_id| (modal_id, parent_id))
            })
            .collect();
        self.core.clear_modal_parents();
        for (modal_id, parent_id) in links {
            self.core.set_modal_parent(modal_id, Some(parent_id));
        }
    }

    pub(crate) fn usable_rect_for_window(&self, win_id: WindowId) -> Rect {
        self.core
            .output_for_window(win_id)
            .and_then(|oid| self.core.output(oid))
            .map(kylver_core::OutputCoreState::usable_global_rect)
            .unwrap_or_else(|| {
                let out = self.core.output_size();
                let top = self.core.top_inset();
                Rect::new(
                    0.0,
                    top as f32,
                    (out.width as f32).max(1.0),
                    ((out.height - top).max(1)) as f32,
                )
            })
    }

    fn resolve_pending_prev_focus(
        &self,
        workspace: u32,
        start: Option<WindowId>,
    ) -> Option<WindowId> {
        let mut cur = start;
        let max_steps = self.pending_toplevel_placement.len().saturating_add(1);
        for _ in 0..max_steps {
            let id = cur?;
            let Some(pending) = self.pending_toplevel_placement.get(&id) else {
                return Some(id);
            };
            if pending.initial_workspace != workspace {
                return Some(id);
            }
            cur = pending.prev_focus;
        }
        None
    }

    fn relocate_unmapped_child_to_parent_workspace(&mut self, id: WindowId) -> bool {
        if !self.pending_toplevel_placement.contains_key(&id) {
            return false;
        }
        let Some(parent_id) = self.modal_parent_window(id) else {
            return false;
        };
        let Some(parent_ws) = self.core.window(parent_id).map(|w| w.workspace) else {
            return false;
        };
        let Some(win_ws) = self.core.window(id).map(|w| w.workspace) else {
            return false;
        };
        if win_ws == parent_ws {
            return false;
        }

        // Include any unmapped transitive children still sitting on `win_ws` (e.g., if a nested
        // dialog attached to `id` before `id` attached to `parent_id`).
        let mut to_move = vec![id];
        let mut scan_idx = 0usize;
        while scan_idx < to_move.len() {
            let parent_cursor = to_move[scan_idx];
            scan_idx += 1;
            let mut children: Vec<WindowId> = self
                .pending_toplevel_placement
                .keys()
                .copied()
                .filter(|&cand| {
                    !to_move.contains(&cand)
                        && self
                            .core
                            .window(cand)
                            .is_some_and(|w| w.workspace == win_ws)
                        && self.modal_parent_window(cand) == Some(parent_cursor)
                })
                .collect();
            children.sort_unstable();
            to_move.extend(children);
        }

        let focused_moved_entry = self
            .core
            .focused_window()
            .filter(|fid| to_move.contains(fid))
            .and_then(|focused_moved| self.pending_toplevel_placement.get(&focused_moved))
            .filter(|entry| entry.initial_workspace == win_ws)
            .cloned();

        let restore_focus = focused_moved_entry
            .as_ref()
            .and_then(|entry| self.resolve_pending_prev_focus(win_ws, entry.prev_focus))
            .filter(|&prev_id| {
                !to_move.contains(&prev_id)
                    && self
                        .core
                        .window(prev_id)
                        .is_some_and(|w| w.workspace == win_ws)
            });
        let restore_fullscreen: Vec<WindowId> = focused_moved_entry
            .as_ref()
            .map(|entry| {
                entry
                    .exited_fullscreen
                    .iter()
                    .copied()
                    .filter(|&fs_id| {
                        !to_move.contains(&fs_id)
                            && self
                                .core
                                .window(fs_id)
                                .is_some_and(|w| w.workspace == win_ws)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let restore_last_fullscreen_focus = focused_moved_entry
            .as_ref()
            .and_then(|entry| entry.prev_last_fullscreen_focus)
            .filter(|&fs_id| {
                !to_move.contains(&fs_id)
                    && self
                        .core
                        .window(fs_id)
                        .is_some_and(|w| w.workspace == win_ws)
            });

        self.dispatch(Action::RelocateWindowToWorkspace {
            windows: to_move.clone(),
            workspace: parent_ws,
            restore_focus,
            restore_fullscreen,
            restore_last_fullscreen_focus,
        });

        for &wid in &to_move {
            if let Some(entry) = self.pending_toplevel_placement.get_mut(&wid) {
                entry.initial_workspace = parent_ws;
                entry.prev_focus = None;
                entry.exited_fullscreen.clear();
                entry.prev_last_fullscreen_focus = None;
            }
        }
        for entry in self.pending_toplevel_placement.values_mut() {
            if entry.prev_focus.is_some_and(|fid| to_move.contains(&fid)) {
                entry.prev_focus = restore_focus;
            }
        }

        for &wid in &to_move {
            if self.modal_windows.contains(&wid)
                && let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&wid).cloned()
            {
                self.apply_modal_presentation(wid, &toplevel);
            }
        }
        true
    }

    fn apply_modal_presentation(&mut self, id: WindowId, toplevel: &ToplevelSurface) {
        let Some(win) = self.core.window(id) else {
            return;
        };
        let win_ws = win.workspace;
        let usable = self.usable_rect_for_window(id);
        let same_ws_parent = self.modal_parent_window(id).filter(|&pid| {
            self.core
                .window(pid)
                .is_some_and(|pw| pw.workspace == win_ws)
        });
        // Use the parent's workspace-local desired rect (falling back to the non-slid reconciler
        // pose) so active workspace-slide offsets never push the anchor off-screen.
        let anchor_rect = same_ws_parent
            .and_then(|pid| {
                self.core
                    .window(pid)
                    .map(|pw| pw.desired_pose.rect)
                    .filter(|r| r.width >= 1.0 && r.height >= 1.0)
                    .or_else(|| {
                        self.reconciler
                            .visual_pose_ref(pid)
                            .map(|(pose, _, _)| pose.rect)
                            .filter(|r| r.width >= 1.0 && r.height >= 1.0)
                    })
            })
            .unwrap_or(usable);

        let insets = crate::ssd_input::floating_window_ssd_insets(
            self,
            id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let extra_w = insets.left + insets.right;
        let extra_h = insets.top + insets.bottom;
        let max_w = usable.width.max(160.0);
        let max_h = usable.height.max(100.0);

        let (desired_w, desired_h) =
            if win.committed_size.width > 0 && win.committed_size.height > 0 {
                (
                    win.committed_size.width as f32 + extra_w,
                    win.committed_size.height as f32 + extra_h,
                )
            } else if let Some(existing) = win.floating_rect
                && existing.width >= 160.0
                && existing.height >= 100.0
            {
                (existing.width, existing.height)
            } else {
                let hinted_min = with_states(toplevel.wl_surface(), |states| {
                    let mut guard = states.cached_state.get::<SurfaceCachedState>();
                    let cur = guard.current();
                    (cur.min_size.w > 0 && cur.min_size.h > 0).then_some((
                        cur.min_size.w as f32 + extra_w,
                        cur.min_size.h as f32 + extra_h,
                    ))
                });
                hinted_min.unwrap_or_else(|| {
                    (
                        (anchor_rect.width * 0.5).clamp(360.0, 640.0),
                        (anchor_rect.height * 0.5).clamp(240.0, 440.0),
                    )
                })
            };

        let w = desired_w.clamp(160.0, max_w);
        let h = desired_h.clamp(100.0, max_h);
        let raw_x = anchor_rect.x + (anchor_rect.width - w) * 0.5;
        let raw_y = anchor_rect.y + (anchor_rect.height - h) * 0.5;
        let max_x = (usable.x + usable.width - w).max(usable.x);
        let max_y = (usable.y + usable.height - h).max(usable.y);
        let x = raw_x.clamp(usable.x, max_x);
        let y = raw_y.clamp(usable.y, max_y);

        let focused = self.core.focused_window();
        self.dispatch(Action::SetFloatingRect {
            id,
            rect: Rect::new(x, y, w, h),
        });
        let can_focus = !self.core.is_locked()
            && !self.core.is_overview_active()
            && self.core.is_workspace_visible(win_ws)
            && (focused == Some(id)
                || same_ws_parent.is_some_and(|pid| focused == Some(pid))
                || (focused.is_none() && win_ws == self.core.active_workspace()));
        if can_focus {
            self.dispatch(Action::FocusWindow { id });
        } else if !self.core.is_locked() {
            self.dispatch(Action::SetUrgent { id, urgent: true });
        }
        self.decorations_dirty = true;
        self.needs_redraw = true;
    }

    fn restore_focus_after_modal(&mut self, parent_id: Option<WindowId>, was_focused: bool) {
        self.decorations_dirty = true;
        self.needs_redraw = true;
        if !was_focused || self.core.is_locked() || self.core.is_overview_active() {
            return;
        }
        if let Some(pid) = parent_id
            && self
                .core
                .window(pid)
                .is_some_and(|w| self.core.is_workspace_visible(w.workspace))
        {
            let target = self.topmost_modal_descendant(pid).unwrap_or(pid);
            self.dispatch(Action::FocusWindow { id: target });
        }
    }

    fn redirect_focus_to_modal(&mut self, modal_id: WindowId, serial: Serial) {
        if self.core.is_locked() {
            return;
        }
        self.dispatch(Action::FocusWindow { id: modal_id });
        self.record_visual_bell_pulse(Instant::now());
        let expected = self.focused_window_target();
        if self.shell.exclusive_keyboard_surface().is_none()
            && self.keyboard.current_focus() != expected
        {
            let keyboard = self.keyboard.clone();
            keyboard.set_focus(self, expected, serial);
        }
        self.needs_redraw = true;
    }

    /// Returns the timestamp of the most recent visual bell pulse, if any.
    #[must_use]
    pub const fn last_visual_bell(&self) -> Option<Instant> {
        self.last_visual_bell
    }

    /// Returns the cumulative number of accepted `xdg_system_bell_v1::ring` requests.
    #[must_use]
    pub const fn system_bell_count(&self) -> u64 {
        self.system_bell_count
    }

    /// Drains the most recent pending system bell event (`Some(target_window_id)`) for
    /// `kylver-shell` or an audio bridge to trigger an audible system bell when configured.
    pub fn take_pending_bell_event(&mut self) -> Option<Option<WindowId>> {
        self.pending_bell_event.take()
    }

    /// Computes the normalized visual bell flash intensity in `0.0..=1.0` at `now` (decays
    /// smoothly to `0.0` over [`VISUAL_BELL_DURATION`], and returns `0.0` while session-locked).
    #[must_use]
    pub fn visual_bell_alpha(&self, now: Instant) -> f32 {
        if self.core.is_locked() {
            return 0.0;
        }
        let Some(started) = self.last_visual_bell else {
            return 0.0;
        };
        let elapsed = now.saturating_duration_since(started);
        if elapsed >= VISUAL_BELL_DURATION {
            return 0.0;
        }
        let t = elapsed.as_secs_f32() / VISUAL_BELL_DURATION.as_secs_f32();
        (1.0 - t).clamp(0.0, 1.0)
    }

    fn record_visual_bell_pulse(&mut self, now: Instant) {
        if self.core.is_locked() {
            return;
        }
        if self
            .last_visual_bell
            .is_some_and(|prev| now.saturating_duration_since(prev) < BELL_MIN_INTERVAL)
        {
            return;
        }
        self.last_visual_bell = Some(now);
        self.needs_redraw = true;
    }

    fn resolve_surface_window_id(&self, surface: &WlSurface) -> Option<WindowId> {
        let mut current = surface.clone();
        for _ in 0..MAX_MODAL_CHAIN_DEPTH {
            if let Some(&id) = self.surface_to_window.get(&current.id()) {
                return Some(id);
            }
            let Some(parent) = get_parent(&current) else {
                break;
            };
            if parent.id() == current.id() {
                break;
            }
            current = parent;
        }
        None
    }

    /// Handles an `xdg_system_bell_v1::ring` request at an explicit monotonic timestamp `now`,
    /// enforcing session-lock gating, per-client / unattributed [`BELL_MIN_INTERVAL`] rate
    /// limiting, background-window urgency marking, and visual/shell bell hooks.
    ///
    /// Returns `true` when the bell was accepted (not locked and not rate-limited).
    pub(crate) fn ring_system_bell_at(
        &mut self,
        surface: Option<&WlSurface>,
        now: Instant,
    ) -> bool {
        if self.core.is_locked() {
            return false;
        }

        // Prune expired rate-limit entries so disconnected or idle clients never accumulate.
        self.bell_last_ring_by_client
            .retain(|_, ts| now.saturating_duration_since(*ts) < BELL_MIN_INTERVAL);

        let client_id = surface.and_then(|wl| {
            wl.client()
                .or_else(|| self.display_handle.get_client(wl.id()).ok())
                .map(|c| c.id())
        });

        if let Some(cid) = client_id {
            if self
                .bell_last_ring_by_client
                .get(&cid)
                .is_some_and(|prev| now.saturating_duration_since(*prev) < BELL_MIN_INTERVAL)
            {
                return false;
            }
            if self.bell_last_ring_by_client.len() >= MAX_BELL_RATE_LIMIT_CLIENTS
                && let Some(oldest_key) = self
                    .bell_last_ring_by_client
                    .iter()
                    .min_by_key(|(_, ts)| **ts)
                    .map(|(k, _)| k.clone())
            {
                self.bell_last_ring_by_client.remove(&oldest_key);
            }
            self.bell_last_ring_by_client.insert(cid, now);
        } else {
            if self
                .bell_last_unattributed_ring
                .is_some_and(|prev| now.saturating_duration_since(prev) < BELL_MIN_INTERVAL)
            {
                return false;
            }
            self.bell_last_unattributed_ring = Some(now);
        }

        let target_window = surface.and_then(|wl| self.resolve_surface_window_id(wl));
        if let Some(id) = target_window {
            let is_focused_visible = self.core.focused_window() == Some(id)
                && self
                    .core
                    .window(id)
                    .is_some_and(|w| self.core.is_workspace_visible(w.workspace));
            if !is_focused_visible {
                self.dispatch(Action::SetUrgent { id, urgent: true });
            }
        }

        self.system_bell_count = self.system_bell_count.saturating_add(1);
        self.pending_bell_event = Some(target_window);
        self.record_visual_bell_pulse(now);
        true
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
                active_decoration = %self.decoration_registry.active_id(),
                "detected Luau plugin change; reloading layouts, decorations, and workflows"
            );
            self.layout_registry.rescan_and_reload();
            self.workflow_registry.rescan_and_reload();
            self.decoration_registry.rescan_and_reload();
            self.decorations_dirty = true;
            self.needs_redraw = true;
            let available_layouts = self.layout_registry.ordered_layout_ids();
            let default_layout = self.layout_registry.active_id().to_owned();
            self.dispatch(Action::SetAvailableLayouts {
                layouts: available_layouts,
                default_layout,
            });
            self.dispatch(Action::Relayout);
        }

        let keybinds_changed = self
            .keybinds_watcher
            .as_ref()
            .is_some_and(ThemeWatcher::poll_changed);
        if keybinds_changed {
            info!("detected keybinds.toml change; reloading workflows");
            self.workflow_registry.rescan_and_reload();
        }

        let layouts_config_changed = self
            .layouts_config_watcher
            .as_ref()
            .is_some_and(ThemeWatcher::poll_changed);
        if layouts_config_changed {
            info!("detected layouts.toml change; reloading persisted workspace layouts");
            self.reload_workspace_layouts();
        }

        let theme_changed = self
            .theme_watcher
            .as_ref()
            .is_some_and(ThemeWatcher::poll_changed);
        if theme_changed {
            let prev = self.theme_store.snapshot();
            let next = self.theme_store.reload();
            if prev.tokens != next.tokens || prev.active_preset != next.active_preset {
                info!(
                    theme = %next.tokens.name,
                    active_preset = %next.active_preset,
                    decoration = %next.tokens.decoration,
                    "detected theme.toml change; reloaded compositor theme"
                );
                self.sync_motion_config();
                self.decoration_registry
                    .sync_from_theme(&next.tokens.decoration);
                let payload = toml::to_string_pretty(&next.tokens).unwrap_or_default();
                self.shell.broadcast_theme_changed(&payload);
                self.push_shell_state_snapshot();
                self.decorations_dirty = true;
                self.needs_redraw = true;
            }
        }

        let input_changed = self
            .input_watcher
            .as_ref()
            .is_some_and(ThemeWatcher::poll_changed);
        if input_changed {
            match self.input_store.reload() {
                Ok(true) => {
                    info!("detected input.toml change; applying updated input configuration");
                    self.apply_input_config();
                }
                Ok(false) => {}
                Err(err) => {
                    warn!(
                        error = %err,
                        "detected input.toml change but reload failed; preserving previous config"
                    );
                }
            }
        }

        if self.perf.poll() {
            self.push_shell_state_snapshot();
        }
    }

    /// Alias for [`Self::poll_plugin_reloads`] that polls Luau plugins, `keybinds.toml`,
    /// `theme.toml`, and `input.toml` watchers at ~4 Hz.
    pub fn poll_config_reloads(&mut self) {
        self.poll_plugin_reloads();
    }

    /// Records a presented compositor frame for live FPS telemetry.
    pub fn record_presented_frame(&mut self) {
        self.perf.record_frame();
    }

    /// Evaluates `chord` against the active `.luau` workflow plugins (or overview keyboard handler
    /// while overview mode is active) and dispatches any emitted [`Action`]s through the pure Elm
    /// reducer. Returns `true` if the chord was intercepted.
    pub fn trigger_key_chord(&mut self, chord: &KeyChord) -> bool {
        if self.is_session_locked() {
            if !self.session_lock.policy.allow_media_keys {
                return false;
            }
            let ctx = self.workflow_context();
            let Some(actions) = self
                .workflow_registry
                .dispatch_key_with_policy(chord, &ctx, true, false)
            else {
                return false;
            };
            for action in actions {
                self.dispatch(action);
            }
            return true;
        }
        if self.core.is_overview_active() {
            let typed_char = if !chord.modifiers.ctrl && !chord.modifiers.mod_key {
                let mut chars = chord.key.chars();
                match (chars.next(), chars.next()) {
                    (Some(ch), None) if !ch.is_control() => {
                        if chord.modifiers.shift {
                            Some(ch.to_ascii_uppercase())
                        } else {
                            Some(ch)
                        }
                    }
                    _ => None,
                }
            } else {
                None
            };
            match self.overview_key_outcome(&chord.key, chord.modifiers, typed_char) {
                OverviewKeyOutcome::Actions(actions) => {
                    for action in actions {
                        self.dispatch(action);
                    }
                }
                OverviewKeyOutcome::CloseWindow(win_id) => {
                    let _ = self.close_window(win_id);
                }
                OverviewKeyOutcome::Swallow => {}
            }
            return true;
        }
        let ctx = self.workflow_context();
        let Some(actions) = self
            .workflow_registry
            .dispatch_key_with_policy(chord, &ctx, false, false)
        else {
            return false;
        };
        for action in actions {
            self.dispatch(action);
        }
        true
    }

    fn overview_key_outcome(
        &self,
        raw_key_name: &str,
        modifiers: KeyModifiers,
        typed_char: Option<char>,
    ) -> OverviewKeyOutcome {
        let key = raw_key_name.trim().to_ascii_lowercase();
        let overview = self.core.overview();

        // Check command chords first before printable text fallback.
        if modifiers.mod_key && key == "o" {
            return OverviewKeyOutcome::Actions(vec![Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            }]);
        }

        if modifiers.mod_key && !modifiers.ctrl && !modifiers.shift && key == "s" {
            return OverviewKeyOutcome::Actions(vec![Action::ToggleStashSelectedInOverview]);
        }

        if modifiers.mod_key && !modifiers.ctrl {
            match key.as_str() {
                "page_up" | "prior" | "u" => {
                    return if !overview.is_filtered() {
                        OverviewKeyOutcome::Actions(vec![Action::OverviewJumpSection(-1)])
                    } else {
                        OverviewKeyOutcome::Swallow
                    };
                }
                "page_down" | "next" | "i" => {
                    return if !overview.is_filtered() {
                        OverviewKeyOutcome::Actions(vec![Action::OverviewJumpSection(1)])
                    } else {
                        OverviewKeyOutcome::Swallow
                    };
                }
                _ => {}
            }
        }

        if modifiers.mod_key && !modifiers.ctrl && key.len() == 1 {
            let b = key.as_bytes()[0];
            if (b'1'..=b'9').contains(&b) {
                return OverviewKeyOutcome::Actions(vec![Action::SwitchWorkspace(u32::from(
                    b - b'0',
                ))]);
            }
        }

        if modifiers.ctrl && !modifiers.mod_key && key.len() == 1 {
            let b = key.as_bytes()[0];
            if (b'1'..=b'9').contains(&b) {
                return OverviewKeyOutcome::Actions(vec![Action::OverviewSelectIndex(
                    usize::from(b - b'1'),
                )]);
            }
        }

        match key.as_str() {
            "iso_left_tab" => {
                return OverviewKeyOutcome::Actions(vec![Action::OverviewSelectDelta(-1)]);
            }
            "tab" => {
                let delta = if modifiers.shift { -1 } else { 1 };
                return OverviewKeyOutcome::Actions(vec![Action::OverviewSelectDelta(delta)]);
            }
            "left" => {
                return OverviewKeyOutcome::Actions(vec![Action::OverviewMoveSelection(
                    OverviewDirection::Left,
                )]);
            }
            "right" => {
                return OverviewKeyOutcome::Actions(vec![Action::OverviewMoveSelection(
                    OverviewDirection::Right,
                )]);
            }
            "up" => {
                return OverviewKeyOutcome::Actions(vec![Action::OverviewMoveSelection(
                    OverviewDirection::Up,
                )]);
            }
            "down" => {
                return OverviewKeyOutcome::Actions(vec![Action::OverviewMoveSelection(
                    OverviewDirection::Down,
                )]);
            }
            "prior" | "page_up" => {
                return if !overview.is_filtered() {
                    OverviewKeyOutcome::Actions(vec![Action::OverviewJumpSection(-1)])
                } else {
                    OverviewKeyOutcome::Actions(vec![Action::OverviewMoveSelection(
                        OverviewDirection::Left,
                    )])
                };
            }
            "next" | "page_down" => {
                return if !overview.is_filtered() {
                    OverviewKeyOutcome::Actions(vec![Action::OverviewJumpSection(1)])
                } else {
                    OverviewKeyOutcome::Actions(vec![Action::OverviewMoveSelection(
                        OverviewDirection::Right,
                    )])
                };
            }
            "home" => {
                return if let Some(first) = overview.filtered_items.first().cloned() {
                    OverviewKeyOutcome::Actions(vec![Action::OverviewSelectItem(first)])
                } else {
                    OverviewKeyOutcome::Swallow
                };
            }
            "end" => {
                return if let Some(last) = overview.filtered_items.last().cloned() {
                    OverviewKeyOutcome::Actions(vec![Action::OverviewSelectItem(last)])
                } else {
                    OverviewKeyOutcome::Swallow
                };
            }
            "return" | "enter" | "kp_enter" => {
                return if overview.selected_item.is_some() {
                    let mode = if modifiers.shift {
                        CloseOverviewMode::PullToCurrent
                    } else {
                        CloseOverviewMode::Confirm
                    };
                    OverviewKeyOutcome::Actions(vec![Action::CloseOverview { mode }])
                } else {
                    OverviewKeyOutcome::Swallow
                };
            }
            "escape" | "esc" => {
                return if !overview.filter_query.is_empty() {
                    OverviewKeyOutcome::Actions(vec![Action::OverviewFilterClear])
                } else {
                    OverviewKeyOutcome::Actions(vec![Action::CloseOverview {
                        mode: CloseOverviewMode::Cancel,
                    }])
                };
            }
            "backspace" => {
                return if modifiers.ctrl && !modifiers.mod_key {
                    OverviewKeyOutcome::Actions(vec![Action::OverviewFilterPopWord])
                } else if !modifiers.ctrl && !modifiers.mod_key {
                    OverviewKeyOutcome::Actions(vec![Action::OverviewFilterPop])
                } else {
                    OverviewKeyOutcome::Swallow
                };
            }
            "delete" => {
                return if overview.filter_query.is_empty()
                    && let Some(OverviewItemId::Window(sel)) = overview.selected_item
                {
                    OverviewKeyOutcome::CloseWindow(sel)
                } else {
                    OverviewKeyOutcome::Swallow
                };
            }
            "kp_delete" if typed_char.is_none() => {
                return if overview.filter_query.is_empty()
                    && let Some(OverviewItemId::Window(sel)) = overview.selected_item
                {
                    OverviewKeyOutcome::CloseWindow(sel)
                } else {
                    OverviewKeyOutcome::Swallow
                };
            }
            "w" if modifiers.mod_key && !modifiers.ctrl => {
                return if let Some(OverviewItemId::Window(sel)) = overview.selected_item {
                    OverviewKeyOutcome::CloseWindow(sel)
                } else {
                    OverviewKeyOutcome::Swallow
                };
            }
            "w" if modifiers.ctrl && !modifiers.mod_key => {
                return OverviewKeyOutcome::Actions(vec![Action::OverviewFilterPopWord]);
            }
            "u" if modifiers.ctrl && !modifiers.mod_key => {
                return OverviewKeyOutcome::Actions(vec![Action::OverviewFilterClear]);
            }
            "h" if modifiers.ctrl && !modifiers.mod_key => {
                return OverviewKeyOutcome::Actions(vec![Action::OverviewMoveSelection(
                    OverviewDirection::Left,
                )]);
            }
            "l" if modifiers.ctrl && !modifiers.mod_key => {
                return OverviewKeyOutcome::Actions(vec![Action::OverviewMoveSelection(
                    OverviewDirection::Right,
                )]);
            }
            "k" if modifiers.ctrl && !modifiers.mod_key => {
                return OverviewKeyOutcome::Actions(vec![Action::OverviewMoveSelection(
                    OverviewDirection::Up,
                )]);
            }
            "j" if modifiers.ctrl && !modifiers.mod_key => {
                return OverviewKeyOutcome::Actions(vec![Action::OverviewMoveSelection(
                    OverviewDirection::Down,
                )]);
            }
            "p" if modifiers.ctrl && !modifiers.mod_key => {
                return OverviewKeyOutcome::Actions(vec![Action::OverviewSelectDelta(-1)]);
            }
            "n" if modifiers.ctrl && !modifiers.mod_key => {
                return OverviewKeyOutcome::Actions(vec![Action::OverviewSelectDelta(1)]);
            }
            "space" | "spacebar" | "kp_space" => {
                return if !modifiers.ctrl && !modifiers.mod_key && !overview.filter_query.is_empty()
                {
                    OverviewKeyOutcome::Actions(vec![Action::OverviewFilterAppend(" ".to_owned())])
                } else {
                    OverviewKeyOutcome::Swallow
                };
            }
            _ => {}
        }

        if !modifiers.ctrl
            && !modifiers.mod_key
            && let Some(ch) = typed_char
            && !ch.is_control()
        {
            if ch.is_whitespace() && overview.filter_query.is_empty() {
                return OverviewKeyOutcome::Swallow;
            }
            return OverviewKeyOutcome::Actions(vec![Action::OverviewFilterAppend(ch.to_string())]);
        }

        OverviewKeyOutcome::Swallow
    }

    /// Hit-tests currently matched global overview items (uniform square card frames and aligned
    /// underneath label pills, for both window and ghost cards) against global logical `(px, py)`
    /// using the live spring-reconciled overview scroll offset `(scroll_x, scroll_y)` and
    /// respecting the overview viewport top clip boundary.
    #[must_use]
    pub fn overview_item_at(&self, px: f32, py: f32) -> Option<OverviewItemId> {
        if !self.core.is_overview_active() {
            return None;
        }
        let overview = self.core.overview();
        if overview.filtered_items.is_empty() {
            return None;
        }

        let (origin_x, origin_y, out_w, out_h, top_inset) =
            match self.core.output(self.core.focused_output()) {
                Some(o) => (
                    o.logical_rect.x,
                    o.logical_rect.y,
                    o.logical_rect.width,
                    o.logical_rect.height,
                    o.insets.top.max(0) as f32,
                ),
                None => {
                    let sz = self.core.output_size();
                    (
                        0.0,
                        0.0,
                        sz.width.max(1) as f32,
                        sz.height.max(1) as f32,
                        self.core.top_inset().max(0) as f32,
                    )
                }
            };
        let top_hud_inset = if overview.filter_query.is_empty() {
            0.0
        } else {
            OVERVIEW_FILTER_HUD_INSET
        };
        if !px.is_finite()
            || !py.is_finite()
            || px < origin_x
            || px >= origin_x + out_w
            || py < origin_y + top_inset + top_hud_inset
            || py >= origin_y + out_h
        {
            return None;
        }

        let (scroll_x, scroll_y) = self.reconciler.overview_scroll_offset();
        if let Some(hit) =
            hit_test_card_or_label_scrolled(&overview.cards, scroll_x, scroll_y, px, py)
            && overview.filtered_items.contains(&hit)
        {
            return Some(hit);
        }

        // Fall back to live spring-reconciled preview rects only if `overview.cards` is empty.
        if overview.cards.is_empty() {
            for entry in self
                .reconciler
                .visible_windows(&self.core)
                .into_iter()
                .rev()
            {
                if entry.outgoing || entry.pose.hidden || entry.pose.opacity <= 0.01 {
                    continue;
                }
                if !overview.items.contains(&entry.id) {
                    continue;
                }
                let pose = &entry.pose;
                let vis_w_f = (pose.rect.width * pose.scale).max(1.0);
                let vis_h_f = (pose.rect.height * pose.scale).max(1.0);
                let vis_x_f = pose.rect.x + (pose.rect.width - vis_w_f) * pose.anchor.x;
                let vis_y_f = pose.rect.y + (pose.rect.height - vis_h_f) * pose.anchor.y;

                let card_rect = Rect::new(vis_x_f, vis_y_f, vis_w_f, vis_h_f);
                if card_rect.contains(px, py) {
                    return Some(OverviewItemId::Window(entry.id));
                }

                let vis_w_u32 = vis_w_f.round().max(1.0) as u32;
                let label_w = quantize_label_width(vis_w_u32) as f32;
                let label_h = DEFAULT_LABEL_HEIGHT as f32;
                let label_x = vis_x_f + (vis_w_f - label_w) * 0.5;
                let label_y = vis_y_f + vis_h_f + DEFAULT_OVERVIEW_LABEL_GAP;
                let label_rect = Rect::new(label_x, label_y, label_w, label_h);
                if label_rect.contains(px, py) {
                    return Some(OverviewItemId::Window(entry.id));
                }
            }
        }
        None
    }

    /// Hit-tests currently matched global overview window cards and their underneath label pills
    /// front-to-back using live spring-reconciled scroll offsets, strictly ignoring outgoing
    /// workspace windows, filtered-out cards, ghost items, and hidden/faded windows.
    #[must_use]
    pub fn overview_window_at(&self, px: f32, py: f32) -> Option<WindowId> {
        self.overview_item_at(px, py)
            .and_then(|item| item.window_id())
    }

    /// Dispatches a mouse wheel / 2-finger scroll axis delta while overview mode is active:
    /// vertical scroll in the unfiltered multi-workspace grid (`OverviewScrollY`), or horizontal
    /// camera pan in the filtered single centered row (`OverviewPanCamera`).
    pub(crate) fn handle_overview_scroll_axis(&mut self, horizontal: f64, vertical: f64) {
        if self.core.is_locked() || !self.core.is_overview_active() {
            return;
        }
        if !self.core.overview().is_filtered() {
            if vertical != 0.0 && vertical.is_finite() {
                self.dispatch(Action::OverviewScrollY(vertical as f32 * 2.5));
            }
        } else {
            let delta = if horizontal.abs() > vertical.abs() {
                horizontal
            } else {
                vertical
            };
            if delta != 0.0 && delta.is_finite() {
                self.dispatch(Action::OverviewPanCamera(delta as f32 * 2.5));
            }
        }
    }

    fn tab_indicator_window_at(&self, px: f32, py: f32) -> Option<WindowId> {
        if self.core.is_overview_active() {
            return None;
        }
        let snap = self.theme_store.snapshot();
        let theme_rev = snap.revision ^ self.decoration_registry.revision().rotate_left(32);

        for entry in self
            .reconciler
            .visible_windows(&self.core)
            .into_iter()
            .rev()
        {
            if entry.outgoing || entry.pose.hidden || entry.pose.opacity <= 0.01 {
                continue;
            }
            let pose = &entry.pose;
            let vis_w_f = (pose.rect.width * pose.scale).max(1.0);
            let vis_h_f = (pose.rect.height * pose.scale).max(1.0);
            let vis_x_f = pose.rect.x + (pose.rect.width - vis_w_f) * pose.anchor.x;
            let vis_y_f = pose.rect.y + (pose.rect.height - vis_h_f) * pose.anchor.y;

            if let Some(ref spec) = pose.tab_strip {
                let vis_w_u32 = vis_w_f.round().max(1.0) as u32;
                let vis_h_u32 = vis_h_f.round().max(1.0) as u32;
                if let Some(compiled) = self.ssd_engine.compile_tab_indicator(
                    spec,
                    vis_w_u32,
                    vis_h_u32,
                    &snap.tokens,
                    theme_rev,
                ) && let Some(clicked_id) =
                    hit_test_tab_segment(&compiled, px - vis_x_f, py - vis_y_f)
                {
                    return Some(clicked_id);
                }
            }

            // A higher-z window covering `(px, py)` occludes any lower-z tab strips beneath it.
            let vis_rect = Rect::new(vis_x_f, vis_y_f, vis_w_f, vis_h_f);
            if vis_rect.contains(px, py) {
                return None;
            }
        }
        None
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
            active_layout: self.core.active_layout_id().to_owned(),
            overview_active: self.core.is_overview_active(),
        }
    }

    fn is_mod_held(&self) -> bool {
        self.modifiers.alt || self.modifiers.logo
    }

    fn execute_effects(&mut self, effects: Vec<Effect>) {
        let configured_ids: Vec<WindowId> = effects
            .iter()
            .filter_map(|fx| match fx {
                Effect::ConfigureWindow { id, .. } => Some(*id),
                _ => None,
            })
            .collect();
        for effect in effects {
            let defer_resume_configure = matches!(
                &effect,
                Effect::ResumeStashedWindow { id } if configured_ids.contains(id)
            );
            self.execute_effect(effect, defer_resume_configure);
        }
    }

    fn execute_effect(&mut self, effect: Effect, defer_resume_configure: bool) {
        match effect {
            Effect::ConfigureWindow {
                id,
                size,
                activated,
                tiled,
                fullscreen,
                maximized,
                suspended,
            } => {
                let insets = crate::ssd_input::desired_window_content_insets(
                    self,
                    id,
                    kylver_ssd::SsdNegotiationPolicy::default(),
                );
                let content_w = (size.width as f32 - insets.left - insets.right).round() as i32;
                let content_h = (size.height as f32 - insets.top - insets.bottom).round() as i32;
                if let Some(window) = self.windows.get(&id) {
                    match window {
                        ManagedWindow::Wayland(toplevel) => {
                            toplevel.with_pending_state(|pending| {
                                pending.size = Some((content_w.max(1), content_h.max(1)).into());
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
                                if maximized {
                                    pending.states.set(xdg_toplevel::State::Maximized);
                                } else {
                                    pending.states.unset(xdg_toplevel::State::Maximized);
                                }
                                if suspended {
                                    pending.states.set(xdg_toplevel::State::Suspended);
                                } else {
                                    pending.states.unset(xdg_toplevel::State::Suspended);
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
                            let _ = x11.set_maximized(maximized);
                            let _ = x11.set_activated(activated);
                        }
                    }
                }
            }
            Effect::EvaluateWindowStashSuspend { id } => {
                self.evaluate_stash_suspend_for_window(id, Instant::now());
            }
            Effect::ResumeStashedWindow { id } => {
                let _ = self.stash.resume_window(id);
                if let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&id) {
                    let was_suspended = toplevel.with_pending_state(|pending| {
                        let had = pending.states.contains(xdg_toplevel::State::Suspended);
                        pending.states.unset(xdg_toplevel::State::Suspended);
                        had
                    });
                    if was_suspended && !defer_resume_configure {
                        toplevel.send_configure();
                    }
                }
                let _ = kylver_core::reduce_with_layout(
                    &mut self.core,
                    Action::WindowSuspendStateChanged {
                        id,
                        state: StashSuspendState::Active,
                    },
                    None,
                );
            }
            Effect::LaunchDesktopApp {
                desktop_id,
                target_workspace,
                target_output,
            } => {
                self.record_ghost_launch_affinity(
                    &desktop_id,
                    target_workspace,
                    target_output,
                    Instant::now(),
                );
                if self
                    .shell
                    .send_launch_desktop_app(&desktop_id, target_workspace)
                {
                    info!(
                        %desktop_id,
                        target_workspace,
                        target_output = ?target_output,
                        "dispatched overview ghost launch to kylver-shell via kylver_shell_v1 v6"
                    );
                } else if let Some(meta) = self.app_catalog_cache.get(&desktop_id).cloned()
                    && let Some((program, args)) = meta.exec_argv.split_first()
                    && !program.trim().is_empty()
                {
                    if meta.terminal {
                        let term = self.terminal_cmd.trim();
                        let term_bin = if term.is_empty() {
                            "foot".to_owned()
                        } else {
                            term.to_owned()
                        };
                        let mut wrapped_args = Vec::with_capacity(meta.exec_argv.len() + 1);
                        wrapped_args.push("-e".to_owned());
                        wrapped_args.extend(meta.exec_argv.iter().cloned());
                        info!(
                            %desktop_id,
                            target_workspace,
                            target_output = ?target_output,
                            terminal = %term_bin,
                            program = %program,
                            "kylver-shell disconnected; launching Terminal=true ghost app via configured terminal fallback"
                        );
                        self.spawn_process_effect(&term_bin, &wrapped_args);
                    } else {
                        info!(
                            %desktop_id,
                            target_workspace,
                            target_output = ?target_output,
                            program = %program,
                            "kylver-shell disconnected; launching ghost app via cached exec_argv fallback"
                        );
                        self.spawn_process_effect(program, args);
                    }
                } else {
                    warn!(
                        %desktop_id,
                        target_workspace,
                        target_output = ?target_output,
                        "cannot launch overview ghost app: kylver-shell v6 disconnected and no fallback exec_argv cached"
                    );
                }
            }
            Effect::SetKeyboardFocus { id } => {
                if self.core.is_locked() {
                    self.sync_lock_keyboard_focus();
                    return;
                }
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
                self.record_overview_close_request(id, Instant::now());
                self.wake_stashed_toplevel_before_close(id);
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
                self.spawn_process_effect(&program, &args);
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
            Effect::OpenSettings { page } => {
                let _ = self.open_settings(page);
            }
            Effect::OpenWallpaperPicker => {
                let _ = self.open_wallpaper_picker();
            }
            Effect::NextWallpaper => {
                if let Err(err) = self.cycle_wallpaper(1) {
                    debug!(error = %err, "NextWallpaper skipped");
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
            Effect::OutputFocusChanged { output } => {
                let _ = self
                    .reconciler
                    .reconcile_with_animations(&self.core, 0.0, false);
                self.reanchor_unpinned_panels_to(output);
                self.sync_shell_exclusive_zone();
                self.needs_redraw = true;
            }
            Effect::WorkspacesMigrated { .. } => {
                self.sync_all_window_output_memberships();
                self.needs_redraw = true;
            }
            Effect::LockSession => {
                self.enforce_lock_entry_lockdown();
            }
            Effect::RespawnBuiltInLocker => {
                debug!(
                    "received Effect::RespawnBuiltInLocker (locker supervisor wired in WP-02-8)"
                );
                self.needs_redraw = true;
            }
            Effect::ApplyDpms { powered } => {
                let target_output = self.pending_dpms_target_output.take();
                self.pending_dpms_apply = Some((powered, target_output.clone()));
                if let Some(ref output_name) = target_output {
                    self.broadcast_dpms_if_changed(output_name, powered);
                } else {
                    let output_names: Vec<String> = self
                        .outputs
                        .iter()
                        .filter(|out| out.enabled)
                        .map(|out| out.info.name.clone())
                        .collect();
                    if output_names.is_empty() {
                        self.broadcast_dpms_if_changed("", powered);
                    } else {
                        for output_name in output_names {
                            self.broadcast_dpms_if_changed(&output_name, powered);
                        }
                    }
                }
                debug!(
                    powered,
                    target_output = ?target_output,
                    "applied Effect::ApplyDpms and synced v4 dpms_changed"
                );
                self.needs_redraw = true;
            }
            Effect::CycleKeyboardLayout { delta } => {
                let snap = self.cycle_keyboard_layout(delta);
                debug!(
                    delta,
                    active_index = snap.active_index,
                    active_short_code = %snap.active_short_code,
                    "cycled active XKB keyboard layout"
                );
            }
            Effect::SetKeyboardLayoutIndex(index) => {
                if let Err(err) = self.set_keyboard_layout_index(index) {
                    warn!(
                        index,
                        error = %err,
                        "failed to apply Effect::SetKeyboardLayoutIndex"
                    );
                }
            }
            Effect::Audio(cmd) => {
                if !self.shell.is_connected() {
                    debug!(
                        ?cmd,
                        "ignoring Effect::Audio while kylver-shell is not connected"
                    );
                    return;
                }
                match cmd {
                    AudioAction::VolumeStep { delta_pct } => {
                        let args_json = serde_json::json!([delta_pct]).to_string();
                        self.shell
                            .send_hardware_command("audio", "volume-step", &args_json);
                    }
                    AudioAction::ToggleMute => {
                        self.shell
                            .send_hardware_command("audio", "toggle-mute", "[]");
                    }
                    AudioAction::ToggleMicMute => {
                        self.shell
                            .send_hardware_command("audio", "toggle-mic-mute", "[]");
                    }
                }
            }
            Effect::Media(cmd) => {
                if !self.shell.is_connected() {
                    debug!(
                        ?cmd,
                        "ignoring Effect::Media while kylver-shell is not connected"
                    );
                    return;
                }
                let action_tag = match cmd {
                    MediaAction::PlayPause => "play-pause",
                    MediaAction::Play => "play",
                    MediaAction::Pause => "pause",
                    MediaAction::Next => "next",
                    MediaAction::Previous => "previous",
                    MediaAction::Stop => "stop",
                };
                self.shell.send_hardware_command("media", action_tag, "[]");
            }
            Effect::Brightness(cmd) => {
                if !self.shell.is_connected() {
                    debug!(
                        ?cmd,
                        "ignoring Effect::Brightness while kylver-shell is not connected"
                    );
                    return;
                }
                match cmd {
                    BrightnessAction::Step { target, delta_pct } => {
                        let action_tag = match target {
                            BrightnessTarget::Display => "display-step",
                            BrightnessTarget::Keyboard => "kbd-step",
                        };
                        let args_json = serde_json::json!([delta_pct]).to_string();
                        self.shell
                            .send_hardware_command("brightness", action_tag, &args_json);
                    }
                }
            }
            Effect::Notifications(cmd) => {
                if !self.shell.is_connected() {
                    debug!(
                        ?cmd,
                        "ignoring Effect::Notifications while kylver-shell is not connected"
                    );
                    return;
                }
                let action_tag = match cmd {
                    NotificationAction::ToggleDnd => "toggle-dnd",
                    NotificationAction::DismissLatest => "dismiss-latest",
                    NotificationAction::DismissAll => "dismiss-all",
                };
                self.shell
                    .send_hardware_command("notifications", action_tag, "[]");
            }
            Effect::ToggleBar => {
                if self.shell.is_connected() {
                    self.shell.send_bar_command("toggle");
                } else {
                    debug!("ignoring ToggleBar effect while kylver-shell is not connected");
                }
            }
            Effect::OpenPowerMenu => {
                if self.shell.is_connected() {
                    self.shell
                        .send_hardware_command("luau-modal", "open", r#"["menu.power",{}]"#);
                } else {
                    debug!("ignoring OpenPowerMenu effect while kylver-shell is not connected");
                }
            }
            Effect::OpenShellModal {
                modal_id,
                args_json,
            } => {
                if !self.shell.is_connected() {
                    debug!(
                        %modal_id,
                        "ignoring OpenShellModal effect while kylver-shell is not connected"
                    );
                    return;
                }
                let payload_json = match args_json {
                    Some(raw) if !raw.trim().is_empty() => {
                        let parsed = serde_json::from_str::<serde_json::Value>(&raw)
                            .unwrap_or(serde_json::Value::String(raw));
                        serde_json::json!([modal_id, parsed]).to_string()
                    }
                    _ => serde_json::json!([modal_id]).to_string(),
                };
                self.shell
                    .send_hardware_command("luau-modal", "toggle", &payload_json);
            }
        }
    }

    /// Executes a [`CaptureAction`] through [`Self::capture`], emitting any `capture_command` /
    /// `capture_event` updates and pushing a fresh [`CompositorSnapshot`] to `kylver-shell`.
    ///
    /// # Errors
    /// Returns a human-readable error string if the session is locked or the capture request is
    /// invalid or fails.
    pub fn execute_capture_action(&mut self, action: CaptureAction) -> Result<String, String> {
        if self.core.is_locked() {
            return Err("session is locked".to_owned());
        }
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

    /// Drains completed async screenshot/recording events, publishes requested screenshot PNGs
    /// directly to the compositor Wayland clipboard, emits `capture_event`, and refreshes the
    /// compositor state snapshot if anything changed.
    pub fn poll_capture_completions(&mut self) -> bool {
        let _ = self.poll_session_lock();
        let events = self.drain_capture_completions();
        if events.is_empty() {
            return false;
        }
        for ev in &events {
            self.shell.send_capture_event(ev);
        }
        self.push_shell_state_snapshot();
        true
    }

    /// Returns the primary managed display output, if any output is registered.
    #[must_use]
    pub fn primary_output(&self) -> Option<&ManagedOutput> {
        self.outputs.primary_output()
    }

    /// Returns the [`OutputSummary`] of the primary display output, if any output is registered.
    #[must_use]
    pub fn primary_output_info(&self) -> Option<&OutputSummary> {
        self.outputs.primary_output().map(|out| &out.info)
    }

    /// Returns the currently focused managed output (falling back to [`Self::primary_output`]).
    #[must_use]
    pub fn focused_output(&self) -> Option<&ManagedOutput> {
        self.outputs
            .get(self.core.focused_output())
            .filter(|out| out.is_independent())
            .or_else(|| self.outputs.primary_output())
    }

    /// Returns the independent enabled output whose global logical rectangle contains `pt`.
    #[must_use]
    pub fn output_at_point(&self, pt: Point<f64, Logical>) -> Option<&ManagedOutput> {
        self.outputs.output_at_point(pt)
    }

    /// Returns [`OutputSummary`] entries for all connected outputs sorted deterministically by
    /// `(x, y, name)` with live `focused` and `active_workspace` fields populated.
    #[must_use]
    pub fn ordered_output_summaries(&self) -> Vec<OutputSummary> {
        self.outputs
            .ordered_summaries(self.core.focused_output(), &self.core)
    }

    /// Registers a new output (e.g. DRM hotplug or headless virtual output), synchronizes it into
    /// [`Self::core`] via [`Action::OutputAdded`], and refreshes snapshots and surface membership.
    pub fn add_output(&mut self, info: OutputSummary) -> OutputId {
        let id = self.outputs.register_output(&self.display_handle, info);
        if let Some(managed) = self.outputs.get(id) {
            let core_spec = managed.to_core_state(1, 1, OutputInsets::default());
            self.dispatch(Action::OutputAdded(core_spec));
        }
        self.sync_output_management();
        self.sync_shell_exclusive_zone();
        self.sync_all_window_output_memberships();
        self.sync_xwayland_scale();
        if self.core.is_locked() {
            self.on_output_added_for_session_lock(id);
        }
        self.push_shell_state_snapshot();
        self.needs_redraw = true;
        id
    }

    /// Removes output `id`, emits `wl_surface::leave` for surfaces on it, removes its `wl_output`
    /// global, migrates workspaces/windows in [`Self::core`], closes pinned shell panels, and
    /// re-anchors unpinned panels onto the newly focused output.
    pub fn remove_output(&mut self, id: OutputId) -> Option<ManagedOutput> {
        if let Some(managed) = self.outputs.get(id) {
            let wl_output = managed.wl_output.clone();
            self.leave_all_surfaces_on_output(id, &wl_output);
        }

        let (removed, unmirrored) = self.outputs.remove_output(&self.display_handle, id)?;
        let _ = self.gamma_control.handle_output_removed(id);
        self.clear_output_vblank(id);
        self.image_capture.handle_output_removed(&removed.info.name);

        for other_id in unmirrored {
            self.sync_output_to_core(other_id);
        }
        self.dispatch(Action::OutputRemoved { id });

        let closed_panels = self.shell.close_panels_for_output(id);
        let new_focused = self.core.focused_output();
        self.reanchor_unpinned_panels_to(new_focused);
        self.last_broadcast_dpms.remove(&removed.info.name);
        self.recompute_idle_inhibition(Instant::now());

        self.pointer_location = self.clamp_pointer(self.pointer_location);
        self.sync_output_management();
        self.sync_all_window_output_memberships();
        self.sync_xwayland_scale();
        self.sync_shell_exclusive_zone();
        if !closed_panels.is_empty() {
            self.sync_shell_keyboard_focus();
        }
        self.session_lock.handle_output_removed(id);
        if self.core.is_locked() {
            self.reconfigure_lock_surfaces_for_outputs();
        }
        let time_ms = self.elapsed_ms();
        self.refresh_pointer_focus(time_ms);
        self.push_shell_state_snapshot();
        self.needs_redraw = true;
        Some(removed)
    }

    /// Applies an updated [`OutputSummary`] to existing output `id`, updating its `wl_output`
    /// global, [`Self::core`] state, per-output shell panels, pointer clamp, and snapshots.
    ///
    /// # Errors
    /// Returns a validation error if `id` is unknown, `mirror_of` is invalid/cyclic, or disabling
    /// `id` would leave zero independent enabled outputs.
    pub fn reconfigure_output(
        &mut self,
        id: OutputId,
        info: OutputSummary,
    ) -> Result<OutputSummary, String> {
        let was_enabled = self.outputs.get(id).is_some_and(|out| out.enabled);
        let old_wl_output = self.outputs.get(id).map(|out| out.wl_output.clone());
        let old_name = self.outputs.get(id).map(|out| out.info.name.clone());

        let (updated_summary, logical, scale_120, enabled, name_changed, unmirrored) = {
            let (managed, unmirrored) =
                self.outputs.update_output(&self.display_handle, id, info)?;
            let name_changed = old_name.as_deref() != Some(managed.info.name.as_str());
            (
                managed.info.clone(),
                managed.logical_size(),
                managed.info.scale_120.max(60),
                managed.enabled,
                name_changed,
                unmirrored,
            )
        };

        if !enabled {
            let _ = self.gamma_control.handle_output_disabled(id);
            self.session_lock.handle_output_removed(id);
            if let Some(ref prev_name) = old_name {
                self.image_capture.handle_output_removed(prev_name);
            }
        } else if name_changed && let Some(ref prev_name) = old_name {
            self.image_capture.handle_output_removed(prev_name);
        }
        let gamma_active = enabled && self.gamma_control.has_active_lut(id);
        if let Some(managed) = self.outputs.get_mut(id) {
            managed.info.gamma_controlled = gamma_active;
        }

        if let Some(old_out) = old_wl_output
            && ((was_enabled && !enabled) || name_changed)
        {
            self.leave_all_surfaces_on_output(id, &old_out);
        }

        if self.primary_output().is_some_and(|p| p.id == id) {
            self.last_output_refresh_mhz =
                i32::try_from(updated_summary.refresh_mhz.max(1_000)).unwrap_or(60_000);
        }

        self.sync_output_to_core(id);
        for other_id in unmirrored {
            self.sync_output_to_core(other_id);
            if let Some((other_logical, other_scale, other_name)) = self
                .outputs
                .get(other_id)
                .filter(|out| out.enabled)
                .map(|out| {
                    (
                        out.logical_size(),
                        out.info.scale_120.max(60),
                        out.info.name.clone(),
                    )
                })
            {
                let include_unpinned = other_id == self.core.focused_output();
                self.shell.configure_panels_for_output(
                    other_id,
                    u32::try_from(other_logical.width.max(1)).unwrap_or(1),
                    u32::try_from(other_logical.height.max(1)).unwrap_or(1),
                    other_scale,
                    &other_name,
                    include_unpinned,
                );
            }
        }

        if !enabled {
            let _ = self.shell.close_panels_for_output(id);
            let new_focused = self.core.focused_output();
            self.reanchor_unpinned_panels_to(new_focused);
            self.sync_shell_keyboard_focus();
        } else {
            let include_unpinned = id == self.core.focused_output();
            self.shell.configure_panels_for_output(
                id,
                u32::try_from(logical.width.max(1)).unwrap_or(1),
                u32::try_from(logical.height.max(1)).unwrap_or(1),
                scale_120,
                &updated_summary.name,
                include_unpinned,
            );
        }
        self.recompute_idle_inhibition(Instant::now());

        self.pointer_location = self.clamp_pointer(self.pointer_location);
        self.sync_output_management();
        self.sync_all_window_output_memberships();
        self.sync_xwayland_scale();
        self.sync_shell_exclusive_zone();
        if self.core.is_locked() {
            if !was_enabled && enabled {
                self.on_output_added_for_session_lock(id);
            }
            self.reconfigure_lock_surfaces_for_outputs();
        }
        let time_ms = self.elapsed_ms();
        self.refresh_pointer_focus(time_ms);
        if enabled && !self.core.is_locked() {
            self.image_capture.mark_output_dirty(&updated_summary.name);
            self.sync_image_copy_constraints();
        }
        self.sync_image_copy_cursors();
        self.push_shell_state_snapshot();
        self.needs_redraw = true;

        Ok(self
            .ordered_output_summaries()
            .into_iter()
            .find(|o| o.name == updated_summary.name)
            .unwrap_or(updated_summary))
    }

    /// Broadcasts any pending `OutputRegistry` topology/mode/scale/transform/enable changes to
    /// bound `zwlr_output_manager_v1` clients and bumps the monotonic configuration serial.
    pub fn sync_output_management(&mut self) {
        output_management::sync_outputs(self);
    }

    /// Updates the advertised hardware CRTC gamma LUT size for output `id` (`0` marks gamma
    /// control unsupported on that output).
    ///
    /// If an active `zwlr_gamma_control_v1` client is revoked because `gamma_size` is unsupported
    /// or changed from the ramp size previously advertised to that client, clears
    /// `gamma_controlled`, refreshes shell snapshots, and marks a redraw.
    pub fn set_output_gamma_size(&mut self, id: OutputId, gamma_size: u32) {
        if self.gamma_control.set_output_gamma_size(id, gamma_size) {
            if let Some(managed) = self.outputs.get_mut(id) {
                managed.info.gamma_controlled = false;
            }
            self.push_shell_state_snapshot();
            self.needs_redraw = true;
        }
    }

    /// Drains all queued per-output [`PendingGammaUpdate`]s produced by `zwlr_gamma_control_v1`.
    #[must_use]
    pub fn take_pending_gamma_updates(
        &mut self,
    ) -> std::collections::BTreeMap<OutputId, PendingGammaUpdate> {
        self.gamma_control.take_pending_updates()
    }

    /// Drains the queued [`PendingGammaUpdate`] for a single output `id`, if any.
    #[must_use]
    pub fn take_pending_gamma_update_for(&mut self, id: OutputId) -> Option<PendingGammaUpdate> {
        self.gamma_control.take_pending_update_for(id)
    }

    /// Resolves the deterministic Gamma ↔ Night Light [`OutputColorPlan`] for output `id` using
    /// live `zwlr_gamma_control_v1` ownership state and [`Self::color_arbiter`].
    #[must_use]
    pub fn resolve_output_color_policy(
        &self,
        id: OutputId,
        night_light_kelvin: u32,
        hw_ctm_supported: bool,
    ) -> OutputColorPlan {
        self.color_arbiter.resolve(
            id,
            self.gamma_control.has_active_lut(id),
            night_light_kelvin,
            hw_ctm_supported,
        )
    }

    /// Resolves the deterministic Gamma ↔ Night Light [`OutputColorPlan`] for output `id` using
    /// the current live color temperature from [`Self::night_light`].
    #[must_use]
    pub fn resolve_output_color_policy_for_night_light(
        &self,
        id: OutputId,
        hw_ctm_supported: bool,
    ) -> OutputColorPlan {
        self.resolve_output_color_policy(id, self.night_light.effective_kelvin(), hw_ctm_supported)
    }

    /// Returns the connector names of all outputs currently yielded to an active
    /// `zwlr_gamma_control_v1` client LUT.
    #[must_use]
    pub fn night_light_yielded_outputs(&self) -> Vec<String> {
        self.outputs
            .iter()
            .filter(|managed| self.gamma_control.has_active_lut(managed.id))
            .map(|managed| managed.info.name.clone())
            .collect()
    }

    /// Builds a live [`NightLightSnapshot`] combining [`Self::night_light`] state with currently
    /// yielded `zwlr_gamma_control_v1` outputs.
    #[must_use]
    pub fn night_light_snapshot(&self) -> NightLightSnapshot {
        self.night_light
            .snapshot(self.night_light_yielded_outputs())
    }

    /// Executes a [`NightLightCommand`] (control IPC / `kylverctl`), refreshing shell snapshots
    /// and marking a redraw on any state change.
    ///
    /// # Errors
    /// Returns a human-readable validation error if command arguments are invalid.
    pub fn apply_night_light_command(
        &mut self,
        command: NightLightCommand,
    ) -> Result<NightLightSnapshot, String> {
        let mutated = self.night_light.apply_command(command)?;
        if mutated {
            self.push_shell_state_snapshot();
            self.last_night_light_snapshot_push = Some(Instant::now());
            self.needs_redraw = true;
        }
        Ok(self.night_light_snapshot())
    }

    /// Applies a `kylver_shell_manager_v1.set_night_light` update from `kylver-shell`, pushing an
    /// updated [`CompositorSnapshot`] and marking a redraw.
    pub fn apply_shell_night_light(&mut self, enabled: bool, temperature_k: u32, mode: &str) {
        self.night_light
            .apply_shell_set(enabled, temperature_k, mode);
        self.push_shell_state_snapshot();
        self.last_night_light_snapshot_push = Some(Instant::now());
        self.needs_redraw = true;
    }

    /// Advances the Night Light toggle ramp and adaptive schedule evaluator, marking a redraw
    /// whenever the effective color temperature or schedule state changes and pushing
    /// [`CompositorSnapshot`] updates on start, completion, and at most every `100 ms` during an
    /// active `1200 ms` toggle ramp.
    pub fn tick_night_light(&mut self) -> bool {
        const RAMP_SNAPSHOT_INTERVAL: Duration = Duration::from_millis(100);

        let was_ramping = self.night_light.is_toggle_ramping();
        let changed = self.night_light.tick();
        if changed {
            self.needs_redraw = true;
            let now = Instant::now();
            let still_ramping = self.night_light.is_toggle_ramping();
            let should_push = !still_ramping
                || !was_ramping
                || self.last_night_light_snapshot_push.is_none_or(|prev| {
                    now.saturating_duration_since(prev) >= RAMP_SNAPSHOT_INTERVAL
                });
            if should_push {
                self.push_shell_state_snapshot();
                self.last_night_light_snapshot_push = Some(now);
            }
        }
        changed
    }

    /// Updates primary output geometry and runs layout/panel synchronization.
    pub fn resize_output(&mut self, size: Size) {
        self.resize_output_with_refresh(size, 60_000);
    }

    /// Updates primary output geometry with an explicit refresh rate in millihertz (e.g. `120_000`
    /// for 120 Hz) and updates Wayland, shell panels, and [`Self::core`].
    pub fn resize_output_with_refresh(&mut self, size: Size, refresh_mhz: i32) {
        let clamped = Size::new(size.width.max(1), size.height.max(1));
        let refresh = refresh_mhz.max(1_000);
        self.last_output_refresh_mhz = refresh;
        let Some(primary_id) = self.primary_output().map(|o| o.id) else {
            self.dispatch(Action::OutputResized(clamped));
            return;
        };
        let Some(mut next) = self.outputs.get(primary_id).map(|o| o.info.clone()) else {
            return;
        };
        next.width = u32::try_from(clamped.width).unwrap_or(1);
        next.height = u32::try_from(clamped.height).unwrap_or(1);
        next.refresh_mhz = u32::try_from(refresh).unwrap_or(60_000);
        if let Err(err) = self.reconfigure_output(primary_id, next) {
            warn!(error = %err, "failed to resize primary output");
        }
    }

    /// Populates rich primary display metadata (connector name, EDID physical size, supported
    /// modes, fractional scale, and rotation) from the active backend (`drm` / `nested`).
    pub fn configure_primary_output(&mut self, mut info: OutputSummary) {
        info.enabled = true;
        if let Some(primary_id) = self.primary_output().map(|o| o.id) {
            if let Err(err) = self.reconfigure_output(primary_id, info) {
                warn!(error = %err, "failed to configure primary output");
            }
        } else {
            let _ = self.add_output(info);
        }
    }

    /// Applies a `MonitorCommand::Set` update to any connected output (by connector `name`, or
    /// the focused/primary output when `name` is empty), persists it to
    /// `~/.config/kylver/monitors.toml`, updates Wayland/shell logical geometry, and queues a
    /// [`PendingOutputChange`] for the active hardware backend.
    ///
    /// # Errors
    /// Returns an error string if the target connector name is unknown, `mirror_of` is invalid or
    /// cyclic, `enabled == Some(false)` would disable the last active output, or parameters are
    /// out of range.
    #[expect(
        clippy::too_many_arguments,
        reason = "maps MonitorCommand::Set fields directly without intermediate wrapper boilerplate"
    )]
    pub fn apply_monitor_set(
        &mut self,
        name: &str,
        width: Option<u32>,
        height: Option<u32>,
        refresh_mhz: Option<u32>,
        scale_120: Option<u32>,
        transform: Option<u8>,
        x: Option<i32>,
        y: Option<i32>,
        mirror_of: Option<String>,
        enabled: Option<bool>,
    ) -> Result<OutputSummary, String> {
        let trimmed = name.trim();
        let target_id = if trimmed.is_empty() {
            self.focused_output()
                .or_else(|| self.primary_output())
                .map(|out| out.id)
                .ok_or_else(|| "no connected monitors".to_owned())?
        } else {
            self.outputs
                .output_by_name(trimmed)
                .map(|out| out.id)
                .ok_or_else(|| {
                    format!(
                        "unknown monitor `{trimmed}` (connected: {})",
                        self.outputs.connected_names().join(", ")
                    )
                })?
        };

        let mut next = self
            .outputs
            .get(target_id)
            .map(|out| out.info.clone())
            .ok_or_else(|| format!("unknown monitor `{trimmed}`"))?;

        if let Some(w) = width {
            if w == 0 || i32::try_from(w).is_err() {
                return Err(format!(
                    "monitor width must be in 1..={}, got {w}",
                    i32::MAX
                ));
            }
            next.width = w;
        }
        if let Some(h) = height {
            if h == 0 || i32::try_from(h).is_err() {
                return Err(format!(
                    "monitor height must be in 1..={}, got {h}",
                    i32::MAX
                ));
            }
            next.height = h;
        }
        if let Some(hz) = refresh_mhz {
            if hz < 1_000 || i32::try_from(hz).is_err() {
                return Err(format!(
                    "monitor refresh_mhz must be in 1000..={}, got {hz}",
                    i32::MAX
                ));
            }
            next.refresh_mhz = hz;
        } else if (width.is_some() || height.is_some())
            && !next.available_modes.is_empty()
            && let Some(best) = next
                .available_modes
                .iter()
                .filter(|m| m.width == next.width && m.height == next.height)
                .max_by_key(|m| m.refresh_mhz)
        {
            next.refresh_mhz = best.refresh_mhz;
        }
        if let Some(s120) = scale_120 {
            if !(60..=480).contains(&s120) {
                return Err(format!(
                    "monitor scale_120 must be in 60..=480 (0.5x..=4.0x), got {s120}"
                ));
            }
            next.scale_120 = s120;
        }
        if let Some(t) = transform {
            if t > 3 {
                return Err(format!("monitor transform must be 0..=3, got {t}"));
            }
            next.transform = t;
        }
        if let Some(nx) = x {
            next.x = nx;
        }
        if let Some(ny) = y {
            next.y = ny;
        }
        if let Some(mirror) = mirror_of {
            let trimmed_m = mirror.trim();
            if trimmed_m.is_empty() {
                next.mirror_of = None;
            } else if trimmed_m.eq_ignore_ascii_case(next.name.trim()) {
                return Err(format!("monitor `{}` cannot mirror itself", next.name));
            } else {
                next.mirror_of = Some(trimmed_m.to_owned());
            }
        }
        if let Some(en) = enabled {
            next.enabled = en;
        }

        let updated = self.reconfigure_output(target_id, next)?;

        if let Some(managed) = self.outputs.get_mut(target_id) {
            managed.pending_change = Some(PendingOutputChange {
                name: updated.name.clone(),
                width: updated.width,
                height: updated.height,
                refresh_mhz: updated.refresh_mhz,
                scale_120: updated.scale_120,
                transform: updated.transform,
                x: updated.x,
                y: updated.y,
                enabled: updated.enabled,
                mirror_of: updated.mirror_of.clone(),
            });
        }

        let existing_tearing = self
            .monitor_store
            .get_for_output(
                &updated.name,
                (!updated.serial.trim().is_empty()).then_some(updated.serial.as_str()),
            )
            .map_or(TearingPolicy::Off, |cfg| cfg.tearing);
        let saved = SavedMonitorConfig {
            name: updated.name.clone(),
            width: Some(updated.width),
            height: Some(updated.height),
            refresh_mhz: Some(updated.refresh_mhz),
            scale_120: Some(updated.scale_120),
            transform: Some(updated.transform),
            x: Some(updated.x),
            y: Some(updated.y),
            mirror_of: updated.mirror_of.clone(),
            enabled: Some(updated.enabled),
            serial: (!updated.serial.trim().is_empty()).then(|| updated.serial.clone()),
            tearing: existing_tearing,
        };
        if let Err(err) = self.monitor_store.upsert_and_save(saved) {
            warn!(error = %err, "failed to persist monitors.toml");
        }

        Ok(updated)
    }

    /// Consumes a queued live output reconfiguration request for the active backend.
    #[must_use]
    pub fn take_pending_output_change(&mut self) -> Option<PendingOutputChange> {
        self.outputs.take_pending_change()
    }

    fn sync_output_to_core(&mut self, id: OutputId) {
        let Some(managed) = self.outputs.get(id) else {
            return;
        };
        let (active_ws, prev_ws, insets) =
            self.core
                .output(id)
                .map_or((1, 1, OutputInsets::default()), |existing| {
                    (
                        existing.active_workspace,
                        existing.prev_workspace,
                        existing.insets,
                    )
                });
        let core_spec = managed.to_core_state(active_ws, prev_ws, insets);
        self.dispatch(Action::OutputUpdated(core_spec));
    }

    fn reanchor_unpinned_panels_to(&mut self, target_id: OutputId) {
        let Some((target_wl, width, height, scale_120, name)) = self
            .outputs
            .get(target_id)
            .filter(|out| out.is_independent())
            .or_else(|| self.primary_output())
            .map(|out| {
                let logical = out.logical_size();
                (
                    out.wl_output.clone(),
                    u32::try_from(logical.width.max(1)).unwrap_or(1),
                    u32::try_from(logical.height.max(1)).unwrap_or(1),
                    out.info.scale_120.max(60),
                    out.info.name.clone(),
                )
            })
        else {
            return;
        };
        let all_wl: Vec<Output> = self
            .outputs
            .iter()
            .map(|out| out.wl_output.clone())
            .collect();
        let all_refs: Vec<&Output> = all_wl.iter().collect();
        self.shell
            .reanchor_unpinned_panels(&target_wl, width, height, scale_120, &name, &all_refs);
        self.sync_panel_output_memberships();
    }

    /// Computes the preferred fractional scale (`scale_120`, in 1/120th units) and quarter-turn
    /// transform (`0..=3`) for a surface whose entered outputs are `entered`, falling back to the
    /// focused or primary output when not yet entered.
    fn resolve_preferred_scale_and_transform(&self, entered: &[OutputId]) -> (u32, u8) {
        let focused_id = self.core.focused_output();
        let mut best: Option<(u32, bool, u8)> = None; // (scale_120, is_focused, transform)
        for &oid in entered {
            let Some(out) = self.outputs.get(oid).filter(|o| o.is_independent()) else {
                continue;
            };
            let s120 = out.info.scale_120.max(60);
            let is_focused = oid == focused_id;
            let transform = out.info.transform % 4;
            let better = match best {
                None => true,
                Some((best_s120, best_focused, _)) => {
                    s120 > best_s120 || (s120 == best_s120 && is_focused && !best_focused)
                }
            };
            if better {
                best = Some((s120, is_focused, transform));
            }
        }
        if let Some((s120, _, transform)) = best {
            return (s120, transform);
        }
        if let Some(fallback) = self.focused_output().or_else(|| self.primary_output()) {
            return (fallback.info.scale_120.max(60), fallback.info.transform % 4);
        }
        (120, 0)
    }

    /// Synchronizes `wp_fractional_scale_v1::preferred_scale` and (for `wl_surface` v6+)
    /// `wl_surface::preferred_buffer_scale` / `wl_surface::preferred_buffer_transform` for
    /// `surface` using its tracked [`SurfaceOutputState`] entered outputs (falling back to the
    /// focused/primary output if not yet entered).
    pub fn sync_surface_preferred_scale(&self, surface: &WlSurface) {
        with_states(surface, |states| {
            self.sync_surface_preferred_scale_with_states(surface, states);
        });
    }

    fn sync_surface_preferred_scale_with_states(&self, surface: &WlSurface, states: &SurfaceData) {
        states
            .data_map
            .insert_if_missing_threadsafe(|| Mutex::new(SurfaceOutputState::default()));
        let scale_120 = if let Some(lock) = states.data_map.get::<Mutex<SurfaceOutputState>>() {
            let mut guard = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (scale_120, transform) = self.resolve_preferred_scale_and_transform(&guard.entered);
            let ceil_scale = ceil_scale_from_120(scale_120);
            let prev_ceil = if guard.last_scale_120 == 0 {
                0
            } else {
                ceil_scale_from_120(guard.last_scale_120)
            };
            if surface.version() >= 6 {
                if prev_ceil != ceil_scale {
                    surface.preferred_buffer_scale(ceil_scale);
                }
                if guard.last_transform != transform {
                    surface.preferred_buffer_transform(wl_output_transform_from_quarter_turns(
                        transform,
                    ));
                }
            }
            guard.last_scale_120 = scale_120;
            guard.last_transform = transform;
            scale_120
        } else {
            self.resolve_preferred_scale_and_transform(&[]).0
        };

        with_fractional_scale(states, |fs| {
            fs.set_preferred_scale(f64::from(scale_120) / 120.0);
        });
    }

    /// Updates `wl_output::enter` / `wl_output::leave` membership and preferred fractional scale /
    /// buffer scale / buffer transform recursively across `surface` and its subsurface tree based
    /// on global logical `bounds`.
    pub fn update_surface_outputs(&mut self, surface: &WlSurface, bounds: Rect) {
        self.sync_surface_outputs_inner(surface, bounds, None);
    }

    pub(crate) fn sync_surface_outputs_for_lock(
        &self,
        surface: &WlSurface,
        bounds: Rect,
        output_id: OutputId,
    ) {
        self.sync_surface_outputs_inner(surface, bounds, Some(output_id));
    }

    fn sync_surface_outputs_inner(
        &self,
        surface: &WlSurface,
        bounds: Rect,
        fallback_output: Option<OutputId>,
    ) {
        let mut desired: Vec<OutputId> = self
            .outputs
            .iter()
            .filter(|out| out.is_independent() && rects_overlap(bounds, out.logical_rect))
            .map(|out| out.id)
            .collect();
        if desired.is_empty() {
            if let Some(oid) = fallback_output
                && self
                    .outputs
                    .get(oid)
                    .is_some_and(ManagedOutput::is_independent)
            {
                desired.push(oid);
            } else if let Some(focused) = self.focused_output() {
                desired.push(focused.id);
            }
        }

        with_surface_tree_downward(
            surface,
            (),
            |_, _, &()| TraversalAction::DoChildren(()),
            |surf, states, &()| {
                states
                    .data_map
                    .insert_if_missing_threadsafe(|| Mutex::new(SurfaceOutputState::default()));
                let (to_leave, to_enter) =
                    if let Some(lock) = states.data_map.get::<Mutex<SurfaceOutputState>>() {
                        let mut guard = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let to_leave: Vec<OutputId> = guard
                            .entered
                            .iter()
                            .copied()
                            .filter(|oid| !desired.contains(oid))
                            .collect();
                        let to_enter: Vec<OutputId> = desired
                            .iter()
                            .copied()
                            .filter(|oid| !guard.entered.contains(oid))
                            .collect();
                        guard.entered.clone_from(&desired);
                        (to_leave, to_enter)
                    } else {
                        (Vec::new(), desired.clone())
                    };

                for oid in to_leave {
                    if let Some(out) = self.outputs.get(oid) {
                        out.wl_output.leave(surf);
                    }
                }
                for oid in to_enter {
                    if let Some(out) = self.outputs.get(oid) {
                        out.wl_output.enter(surf);
                    }
                }
                self.sync_surface_preferred_scale_with_states(surf, states);
            },
            |_, _, &()| true,
        );
    }

    /// Sends `wl_output::enter` and syncs preferred fractional scale for `surface` (and its
    /// subsurfaces) on the currently focused (or primary) output.
    pub(crate) fn enter_surface_on_focused_output(&self, surface: &WlSurface) {
        if let Some(target) = self.focused_output() {
            self.sync_surface_outputs_inner(surface, target.logical_rect, Some(target.id));
        }
    }

    /// Synchronizes `wl_output::enter` / `wl_output::leave` events and preferred fractional scale
    /// for window `id`, its subsurfaces, and its `xdg_popup` children based on its global logical
    /// bounds and owning output.
    pub fn sync_window_output_membership(&self, id: WindowId) {
        let Some(window) = self.windows.get(&id) else {
            return;
        };
        let Some(wl) = window.wl_surface() else {
            return;
        };
        let owner_id = self.core.output_for_window(id);
        let win_rect = self
            .core
            .window(id)
            .map(|w| w.desired_pose.rect)
            .or_else(|| {
                owner_id
                    .and_then(|oid| self.outputs.get(oid))
                    .or_else(|| self.focused_output())
                    .map(|out| out.logical_rect)
            })
            .unwrap_or(Rect::new(0.0, 0.0, 0.0, 0.0));

        self.sync_surface_outputs_inner(&wl, win_rect, owner_id);

        if window.as_wayland().is_some() {
            let popups: Vec<(WlSurface, Rect)> = PopupManager::popups_for_surface(&wl)
                .map(|(popup, popup_loc)| {
                    let geo = popup.geometry();
                    let popup_bounds = if geo.size.w > 0 && geo.size.h > 0 {
                        Rect::new(
                            win_rect.x + (popup_loc.x - geo.loc.x) as f32,
                            win_rect.y + (popup_loc.y - geo.loc.y) as f32,
                            geo.size.w as f32,
                            geo.size.h as f32,
                        )
                    } else {
                        win_rect
                    };
                    (popup.wl_surface().clone(), popup_bounds)
                })
                .collect();
            for (popup_wl, popup_bounds) in popups {
                self.sync_surface_outputs_inner(&popup_wl, popup_bounds, owner_id);
            }
        }
    }

    /// Synchronizes `wl_output::enter` / `wl_output::leave` membership and preferred fractional
    /// scale for every managed window, its subsurfaces, popups, override-redirect X11 windows,
    /// `kylver_shell_v1` panels, active client cursor surface, and any active DnD preview icon.
    pub fn sync_all_window_output_memberships(&self) {
        let ids: Vec<WindowId> = self.windows.keys().copied().collect();
        for id in ids {
            self.sync_window_output_membership(id);
        }
        for or_win in &self.override_redirect_windows {
            if let Some(wl) = or_win.wl_surface() {
                let geo = or_win.geometry();
                let bounds = Rect::new(
                    geo.loc.x as f32,
                    geo.loc.y as f32,
                    geo.size.w.max(1) as f32,
                    geo.size.h.max(1) as f32,
                );
                self.sync_surface_outputs_inner(&wl, bounds, None);
            }
        }
        self.sync_cursor_output_membership();
        self.sync_dnd_icon_output_membership();
        self.sync_panel_output_memberships();
    }

    /// Synchronizes `wl_output::enter` / `wl_output::leave` membership and preferred fractional
    /// scale / buffer scale / buffer transform for the active client cursor surface (and any
    /// subsurfaces) based on the output under [`Self::pointer_location`].
    pub fn sync_cursor_output_membership(&self) {
        let CursorImageStatus::Surface(ref cursor_surface) = self.cursor_status else {
            return;
        };
        if !cursor_surface.is_alive() {
            return;
        }
        let target = self
            .outputs
            .output_at_point(self.pointer_location)
            .or_else(|| self.focused_output())
            .or_else(|| self.primary_output());
        if let Some(out) = target {
            self.sync_surface_outputs_inner(cursor_surface, out.logical_rect, Some(out.id));
        } else {
            self.leave_surface_tree_all_outputs(cursor_surface);
        }
    }

    /// Updates [`Self::cursor_status`], leaving all entered outputs on any replaced client cursor
    /// surface and synchronizing output membership and preferred scale for a newly active cursor
    /// surface.
    pub(crate) fn set_cursor_status(&mut self, image: CursorImageStatus) {
        let image = match image {
            CursorImageStatus::Surface(surf) if !surf.is_alive() => {
                CursorImageStatus::default_named()
            }
            other => other,
        };
        let prev = std::mem::replace(&mut self.cursor_status, image);
        if let CursorImageStatus::Surface(ref old_surface) = prev {
            let kept_same = matches!(
                &self.cursor_status,
                CursorImageStatus::Surface(new_surface) if new_surface == old_surface
            );
            if !kept_same {
                self.leave_surface_tree_all_outputs(old_surface);
            }
        }
        self.sync_cursor_output_membership();
    }

    fn leave_surface_tree_all_outputs(&self, surface: &WlSurface) {
        with_surface_tree_downward(
            surface,
            (),
            |_, _, &()| TraversalAction::DoChildren(()),
            |surf, states, &()| {
                let entered: Vec<OutputId> = states
                    .data_map
                    .get::<Mutex<SurfaceOutputState>>()
                    .map(|lock| {
                        let mut guard = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        std::mem::take(&mut guard.entered)
                    })
                    .unwrap_or_default();
                for oid in entered {
                    if let Some(out) = self.outputs.get(oid) {
                        out.wl_output.leave(surf);
                    }
                }
            },
            |_, _, &()| true,
        );
    }

    fn sync_panel_output_memberships(&self) {
        for panel in self.shell.panels() {
            let target = panel
                .output_id
                .and_then(|oid| self.outputs.get(oid))
                .filter(|out| out.is_independent())
                .or_else(|| self.focused_output())
                .or_else(|| self.primary_output());
            if let Some(out) = target {
                self.sync_surface_outputs_inner(&panel.surface, out.logical_rect, Some(out.id));
            }
        }
    }

    fn sync_dnd_icon_output_membership(&self) {
        let Some(ref icon) = self.dnd_icon else {
            return;
        };
        let target_id = self
            .outputs
            .output_at_point(self.pointer_location)
            .or_else(|| self.focused_output())
            .map(|out| out.id);
        let bounds = Rect::new(
            self.pointer_location.x as f32 + icon.offset.x as f32,
            self.pointer_location.y as f32 + icon.offset.y as f32,
            1.0,
            1.0,
        );
        self.sync_surface_outputs_inner(&icon.surface, bounds, target_id);
    }

    fn leave_all_surfaces_on_output(&self, output_id: OutputId, wl_output: &Output) {
        for window in self.windows.values() {
            if let Some(wl) = window.wl_surface() {
                leave_surface_tree_on_output(&wl, output_id, wl_output);
                if window.as_wayland().is_some() {
                    for (popup, _) in PopupManager::popups_for_surface(&wl) {
                        leave_surface_tree_on_output(popup.wl_surface(), output_id, wl_output);
                    }
                }
            }
        }
        for or_win in &self.override_redirect_windows {
            if let Some(wl) = or_win.wl_surface() {
                leave_surface_tree_on_output(&wl, output_id, wl_output);
            }
        }
        if let CursorImageStatus::Surface(ref cursor_surface) = self.cursor_status {
            leave_surface_tree_on_output(cursor_surface, output_id, wl_output);
        }
        if let Some(ref icon) = self.dnd_icon {
            leave_surface_tree_on_output(&icon.surface, output_id, wl_output);
        }
        for panel in self.shell.panels() {
            leave_surface_tree_on_output(&panel.surface, output_id, wl_output);
        }
    }

    fn sync_pointer_output_focus(&mut self, pos: Point<f64, Logical>) {
        if self.core.is_locked() {
            return;
        }
        if self.dnd_icon.is_some() {
            self.sync_dnd_icon_output_membership();
        }
        if self.core.is_overview_active()
            || self.core.active_grab().is_some()
            || self.pointer.is_grabbed()
        {
            return;
        }
        if let Some(hovered_id) = self.outputs.output_at_point(pos).map(|out| out.id)
            && hovered_id != self.core.focused_output()
        {
            self.dispatch(Action::FocusOutput { id: hovered_id });
        }
    }

    /// Consumes a pending virtual terminal switch target (`1..=12`) triggered via `Ctrl+Alt+F1..F12`.
    #[must_use]
    pub fn take_pending_vt_switch(&mut self) -> Option<i32> {
        self.pending_vt_switch.take()
    }

    /// Returns `true` if `keycode`'s press was intercepted by the compositor and its release
    /// should likewise be suppressed from client delivery.
    #[must_use]
    pub(crate) fn is_key_suppressed(&self, keycode: Keycode) -> bool {
        self.suppressed_keys.contains(&keycode)
    }

    /// Marks `keycode` as suppressed so its matching release is intercepted instead of leaked.
    pub(crate) fn suppress_key(&mut self, keycode: Keycode) {
        self.suppressed_keys.insert(keycode);
    }

    /// Removes `keycode` from the suppressed-key set, returning `true` if it was present.
    pub(crate) fn take_suppressed_key(&mut self, keycode: Keycode) -> bool {
        self.suppressed_keys.remove(&keycode)
    }

    /// Clears all tracked suppressed keycodes (e.g. across VT switch / session pause or nested
    /// host focus loss where physical releases are no longer expected).
    pub fn clear_suppressed_keys(&mut self) {
        self.suppressed_keys.clear();
    }

    /// Releases all currently tracked pressed keys through [`Self::xkb_runtime`] and clears
    /// depressed/latched modifier state while preserving locked CapsLock/NumLock and the active
    /// XKB layout group.
    pub fn reset_keyboard_modifiers(&mut self) {
        self.active_key_repeat = None;
        let serial = SERIAL_COUNTER.next_serial();
        let time_ms = self.elapsed_ms();
        let mut xkb_runtime = std::mem::take(&mut self.xkb_runtime);
        let keyboard = self.keyboard.clone();
        let _ = xkb_runtime.reset_pressed_keys_for_pause(self, &keyboard, serial, time_ms);
        self.xkb_runtime = xkb_runtime;
    }

    /// Cancels all active multi-finger gestures (both compositor-owned and client-owned
    /// `zwp_pointer_gestures_v1` swipe/pinch/hold streams), sending `cancelled = true` to clients
    /// so no gesture can stick across VT pause or session lock.
    fn cancel_active_gestures(&mut self, serial: Serial, time_ms: u32) {
        let owner = self.active_gesture_owner.take();
        let swipe = self.active_swipe.take();
        match owner {
            Some(ActiveGestureOwner::ClientSwipe) => {
                let pointer = self.pointer.clone();
                pointer.gesture_swipe_end(
                    self,
                    &PointerGestureSwipeEndEvent {
                        serial,
                        time: time_ms,
                        cancelled: true,
                    },
                );
            }
            Some(ActiveGestureOwner::ClientPinch) => {
                let pointer = self.pointer.clone();
                pointer.gesture_pinch_end(
                    self,
                    &PointerGesturePinchEndEvent {
                        serial,
                        time: time_ms,
                        cancelled: true,
                    },
                );
            }
            Some(ActiveGestureOwner::ClientHold) => {
                let pointer = self.pointer.clone();
                pointer.gesture_hold_end(
                    self,
                    &PointerGestureHoldEndEvent {
                        serial,
                        time: time_ms,
                        cancelled: true,
                    },
                );
            }
            Some(ActiveGestureOwner::CompositorWorkspace) => {
                if let Some(swipe) = swipe
                    && !self.core.is_overview_active()
                    && !self.core.is_locked()
                {
                    self.dispatch(Action::LayoutGesture {
                        phase: GesturePhase::Cancel,
                        fingers: swipe.fingers,
                        dx: 0.0,
                        dy: 0.0,
                        vx: 0.0,
                        vy: 0.0,
                    });
                }
            }
            Some(ActiveGestureOwner::CompositorOverview) | None => {}
        }
        self.overview_pan_drag = false;
    }

    /// Cancels all active `wl_touch` contact points, clears tracked slot state, and unsets any
    /// active Smithay touch grab (including `frame_pending` slots after a pre-lock `TouchUp`).
    fn cancel_active_touches(&mut self) {
        let active_slots = std::mem::take(&mut self.active_touch_points);
        let unframed_slots = std::mem::take(&mut self.touch_unframed_slots);
        self.active_touch_origins.clear();
        self.lock_touch_frame_pending = false;

        let mut already_cancelled_clients: HashSet<ClientId> = HashSet::new();
        for (&slot, target) in &active_slots {
            if unframed_slots.contains(&slot)
                && let Some(cid) = target.wl_surface().and_then(|s| s.client()).map(|c| c.id())
            {
                already_cancelled_clients.insert(cid);
            }
        }

        // Unconditionally invoke Smithay's `TouchHandle::cancel` and clear any active touch grab
        // so `TouchDownGrab` and any `frame_pending` slots (e.g. `TouchUp` immediately before
        // session lock) are always cleared cleanly.
        let touch = self.touch.clone();
        touch.cancel(self);
        if touch.is_grabbed() {
            touch.unset_grab(self);
        }

        // Smithay 0.7's `TouchInternal::cancel` skips slots whose `current >= pending` (i.e. any
        // slot finalized by `touch.frame()`, which is the common case on VT pause / session lock).
        // Emit `TouchTarget::cancel` directly for any active target whose client was not already
        // cancelled above, sharing one `seq` so Smithay deduplicates per `wl_touch` resource.
        if !active_slots.is_empty() {
            let seat = self.seat.clone();
            let cancel_seq = SERIAL_COUNTER.next_serial();
            for (slot, target) in active_slots {
                if unframed_slots.contains(&slot) {
                    continue;
                }
                let cid = target.wl_surface().and_then(|s| s.client()).map(|c| c.id());
                if let Some(ref cid) = cid
                    && already_cancelled_clients.contains(cid)
                {
                    continue;
                }
                TouchTarget::cancel(&target, &seat, self, cancel_seq);
                if let Some(cid) = cid {
                    already_cancelled_clients.insert(cid);
                }
            }
        }
    }

    /// Prunes tracked `wl_touch` slots and unsets any active touch grab targeting `surface_id`
    /// when that surface is destroyed, unmapped, or disconnected.
    pub(crate) fn prune_touch_points_for_surface(&mut self, surface_id: &ObjectId) {
        let stale_slots: Vec<TouchSlot> = self
            .active_touch_points
            .iter()
            .filter_map(|(&slot, target)| {
                target
                    .wl_surface()
                    .is_some_and(|s| s.id() == *surface_id)
                    .then_some(slot)
            })
            .collect();
        for slot in stale_slots {
            self.active_touch_points.remove(&slot);
            self.active_touch_origins.remove(&slot);
            self.touch_unframed_slots.remove(&slot);
        }
        let grab_matches = self
            .touch
            .grab_start_data()
            .and_then(|data| data.focus)
            .is_some_and(|(target, _)| target.wl_surface().is_some_and(|s| s.id() == *surface_id));
        if grab_matches {
            let touch = self.touch.clone();
            touch.unset_grab(self);
        }
    }

    /// Emits `proximity_out` for all tablet tools currently in proximity and clears any synthetic
    /// fallback stylus tip or side button presses.
    fn cancel_active_tablet_tools(&mut self, time_ms: u32, send_fallback_release: bool) {
        let tablet_seat = self.seat.tablet_seat();
        for tool_desc in std::mem::take(&mut self.active_tablet_tools) {
            if let Some(tool) = tablet_seat.get_tool(&tool_desc) {
                tool.proximity_out(time_ms);
            }
        }
        if std::mem::take(&mut self.tablet_fallback_tip_down)
            && send_fallback_release
            && !self.core.is_locked()
        {
            self.apply_pointer_button(0x110, ButtonState::Released, time_ms);
        }
        let held_buttons: Vec<u32> = self.tablet_fallback_buttons.drain().collect();
        if send_fallback_release && !self.core.is_locked() {
            for button in held_buttons {
                self.apply_pointer_button(button, ButtonState::Released, time_ms);
            }
        }
    }

    /// Resets all transient input state prior to `SessionEvent::PauseSession` / VT switch:
    /// - Releases all held hardware keys and clears depressed/latched XKB modifiers while
    ///   preserving locked CapsLock/NumLock and the active XKB layout group.
    /// - Cancels active `wl_touch` sessions via `touch.cancel(...)`.
    /// - Ends any active client or compositor swipe/pinch/hold gesture with `cancelled = true`.
    /// - Emits `proximity_out` for any in-proximity tablet tools.
    /// - Cancels active drag-and-drop and unsets active pointer/keyboard/touch grabs.
    pub fn reset_input_state_for_session_pause(&mut self) {
        self.active_key_repeat = None;
        let serial = SERIAL_COUNTER.next_serial();
        let time_ms = self.elapsed_ms();

        // 1. Release all held keys and clear depressed/latched modifiers cleanly.
        let mut xkb_runtime = std::mem::take(&mut self.xkb_runtime);
        let keyboard = self.keyboard.clone();
        let _ = xkb_runtime.reset_pressed_keys_for_pause(self, &keyboard, serial, time_ms);
        self.xkb_runtime = xkb_runtime;

        // 2. Cancel active multi-touch contacts and in-progress gestures.
        self.cancel_active_touches();
        self.cancel_active_gestures(serial, time_ms);
        self.cancel_active_tablet_tools(time_ms, true);

        // 3. Cancel active drag-and-drop without re-entering desktop surfaces when locked.
        if self.dnd_active {
            if self.core.is_locked() {
                self.last_pointer_surface_local = None;
                let pointer = self.pointer.clone();
                pointer.motion(
                    self,
                    None,
                    &MotionEvent {
                        location: self.pointer_location,
                        serial,
                        time: time_ms,
                    },
                );
                pointer.unset_grab(self, serial, time_ms);
                pointer.frame(self);
                self.dnd_active = false;
                self.dnd_icon = None;
            } else {
                self.cancel_dnd(serial, time_ms);
            }
        }

        // 4. Unset any remaining seat grabs and interactive compositor window move/resize grabs.
        let pointer = self.pointer.clone();
        if pointer.is_grabbed() {
            pointer.unset_grab(self, serial, time_ms);
            pointer.frame(self);
        }
        let keyboard = self.keyboard.clone();
        if keyboard.is_grabbed() {
            keyboard.unset_grab(self);
        }
        let touch = self.touch.clone();
        if touch.is_grabbed() {
            touch.unset_grab(self);
        }
        if self.core.active_grab().is_some() && !self.core.is_locked() {
            self.dispatch(Action::EndGrab);
        }
        self.needs_redraw = true;
    }

    pub(crate) fn clear_lock_transient_input_state(&mut self) {
        self.active_key_repeat = None;
        let serial = SERIAL_COUNTER.next_serial();
        let time_ms = self.elapsed_ms();
        self.cancel_active_touches();
        self.cancel_active_gestures(serial, time_ms);
        self.cancel_active_tablet_tools(time_ms, false);
        self.overview_pan_drag = false;
        self.active_swipe = None;
    }

    /// Clamps a global logical pointer position onto the union of non-mirrored enabled outputs,
    /// sliding smoothly along monitor edges rather than teleporting across gaps.
    #[must_use]
    pub fn clamp_pointer(&self, pos: Point<f64, Logical>) -> Point<f64, Logical> {
        if self.outputs.independent_output_count() > 0 {
            return self
                .outputs
                .clamp_pointer_to_outputs(pos, self.pointer_location);
        }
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
            let pose = self
                .visual_pose(win_id)
                .unwrap_or_else(|| win.desired_pose.clone());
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
            let pose_scale = f64::from(pose.scale.clamp(0.05, 8.0));
            return Some(Rectangle::new(
                (
                    f64::from(
                        vis_x.round() as i32
                            - (f64::from(geo_offset.x) * pose_scale).round() as i32,
                    ),
                    f64::from(
                        vis_y.round() as i32
                            - (f64::from(geo_offset.y) * pose_scale).round() as i32,
                    ),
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
            let (out_x, out_y) = self.panel_output(panel).map_or((0.0, 0.0), |out| {
                (f64::from(out.logical_rect.x), f64::from(out.logical_rect.y))
            });
            return Some(Rectangle::new(
                (
                    out_x + f64::from(panel.geometry.x),
                    out_y + f64::from(panel.geometry.y),
                )
                    .into(),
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

    /// Returns the active workspace layout's declared [`FocusPolicy`] (`Hover` for tiling layouts,
    /// `Click` for floating layouts).
    #[must_use]
    pub fn active_focus_policy(&self) -> FocusPolicy {
        self.layout_registry
            .focus_policy_for(self.core.active_layout_id())
    }

    fn maybe_focus_on_hover(
        &mut self,
        under: Option<&FocusTarget>,
        hit_window_id: Option<WindowId>,
        serial: Serial,
    ) {
        let Some(win_id) = hit_window_id else {
            return;
        };
        if self.core.focused_window() == Some(win_id) {
            return;
        }
        if self.core.is_overview_active() {
            return;
        }
        if self.pointer.is_grabbed()
            || self.core.active_grab().is_some()
            || self.shell.exclusive_keyboard_surface().is_some()
        {
            return;
        }
        if !matches!(under, Some(FocusTarget::Wayland(_) | FocusTarget::X11(_))) {
            return;
        }
        if !self
            .core
            .window(win_id)
            .is_some_and(|w| w.desired_pose.hover_focusable)
        {
            return;
        }
        if self.popup_surface_under_pointer().is_some() {
            return;
        }
        let target_id = self.topmost_modal_descendant(win_id).unwrap_or(win_id);
        if self.core.focused_window() == Some(target_id) {
            return;
        }
        self.dispatch(Action::FocusWindow { id: target_id });
        let expected = self.focused_window_target();
        if self.shell.exclusive_keyboard_surface().is_none()
            && self.keyboard.current_focus() != expected
        {
            let keyboard = self.keyboard.clone();
            keyboard.set_focus(self, expected, serial);
        }
    }

    fn handle_overview_pointer_motion(
        &mut self,
        next: Point<f64, Logical>,
        delta: Point<f64, Logical>,
        time_msec: u32,
    ) {
        self.pointer_location = next;
        self.sync_image_copy_cursors();
        self.needs_redraw = true;
        if self.overview_pan_drag {
            self.sync_cursor_output_membership();
            if !self.core.overview().is_filtered() {
                if delta.y != 0.0 {
                    self.dispatch(Action::OverviewScrollY(-delta.y as f32));
                }
            } else if delta.x != 0.0 {
                self.dispatch(Action::OverviewPanCamera(-delta.x as f32));
            }
            return;
        }

        let bar_or_overlay = self.shell_panel_under_pointer_in_layers(
            panel_layer_rank(PanelLayer::Bar),
            panel_layer_rank(PanelLayer::Overlay),
        );
        if let Some(panel_hit) = bar_or_overlay {
            let serial = SERIAL_COUNTER.next_serial();
            self.record_pointer_motion_target(Some(&panel_hit), next);
            let pointer = self.pointer.clone();
            pointer.motion(
                self,
                Some(panel_hit),
                &MotionEvent {
                    location: next,
                    serial,
                    time: time_msec,
                },
            );
            pointer.frame(self);
            self.sync_cursor_output_membership();
            if self.core.overview().hovered_item.is_some() {
                self.dispatch(Action::OverviewHoverItem(None));
            }
            return;
        }

        if self.pointer.current_focus().is_some() {
            let serial = SERIAL_COUNTER.next_serial();
            self.last_pointer_surface_local = None;
            let pointer = self.pointer.clone();
            pointer.motion(
                self,
                None,
                &MotionEvent {
                    location: next,
                    serial,
                    time: time_msec,
                },
            );
            pointer.frame(self);
        }
        self.sync_cursor_output_membership();

        let hovered = self.overview_item_at(next.x as f32, next.y as f32);
        if hovered != self.core.overview().hovered_item {
            self.dispatch(Action::OverviewHoverItem(hovered));
        }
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
        self.notify_user_activity(Instant::now());
        if self.core.is_overview_active() {
            let next = self.clamp_pointer(self.pointer_location + delta);
            self.handle_overview_pointer_motion(next, delta, time_msec);
            return true;
        }

        if self.core.active_grab().is_some() {
            let next = self.clamp_pointer(self.pointer_location + delta);
            self.pointer_location = next;
            self.sync_image_copy_cursors();
            self.dispatch(Action::UpdateGrab {
                pointer: (next.x as f32, next.y as f32),
            });
            self.sync_all_window_output_memberships();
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
                        self.sync_image_copy_cursors();
                        self.last_pointer_surface_local = Some(next - bounds.loc);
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
                        self.sync_cursor_output_membership();
                        return true;
                    }
                }
                ActiveConstraint::None => {}
            }
        }

        // Unconstrained motion: move pointer, update focused output on crossing, deliver both
        // normal + relative motion, and activate any pending pointer constraint on the surface.
        let next = self.clamp_pointer(self.pointer_location + delta);
        self.pointer_location = next;
        self.sync_pointer_output_focus(next);
        self.sync_image_copy_cursors();
        let under_hit = self.surface_under_pointer_with_window();
        let hit_window_id = under_hit.as_ref().and_then(|(_, _, id)| *id);
        let under = under_hit.map(|(target, origin, _)| (target, origin));
        self.record_pointer_motion_target(under.as_ref(), next);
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
        self.sync_cursor_output_membership();

        if !self.core.is_locked()
            && let Some((ref target, origin)) = under
        {
            self.try_activate_pointer_constraint(target, origin);
        }
        if delta.x != 0.0 || delta.y != 0.0 {
            self.maybe_focus_on_hover(under.as_ref().map(|(t, _)| t), hit_window_id, serial);
        }
        true
    }

    /// Applies a clamped pointer position to either an active grab or Wayland client pointer focus.
    pub fn apply_pointer_motion(&mut self, pos: Point<f64, Logical>, time_msec: u32) {
        self.notify_user_activity(Instant::now());
        let prev = self.pointer_location;
        let pos = self.clamp_pointer(pos);
        let delta = pos - prev;

        if self.core.is_overview_active() {
            self.handle_overview_pointer_motion(pos, delta, time_msec);
            return;
        }

        if self.core.active_grab().is_some() {
            self.pointer_location = pos;
            self.sync_image_copy_cursors();
            self.dispatch(Action::UpdateGrab {
                pointer: (pos.x as f32, pos.y as f32),
            });
            self.sync_all_window_output_memberships();
            return;
        }

        if self.has_active_pointer_constraint() {
            let utime = u64::from(time_msec) * 1_000;
            let _ = self.apply_relative_pointer_motion(delta, delta, time_msec, utime);
            return;
        }

        self.pointer_location = pos;
        self.sync_pointer_output_focus(pos);
        self.sync_image_copy_cursors();
        let serial = SERIAL_COUNTER.next_serial();
        let under_hit = self.surface_under_pointer_with_window();
        let hit_window_id = under_hit.as_ref().and_then(|(_, _, id)| *id);
        let under = under_hit.map(|(target, origin, _)| (target, origin));
        self.record_pointer_motion_target(under.as_ref(), pos);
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
        self.sync_cursor_output_membership();
        if !self.core.is_locked()
            && let Some((ref target, origin)) = under
        {
            self.try_activate_pointer_constraint(target, origin);
        }
        if delta.x != 0.0 || delta.y != 0.0 {
            self.maybe_focus_on_hover(under.as_ref().map(|(t, _)| t), hit_window_id, serial);
        }
    }

    /// Returns `true` if any **visible** window, popup, override-redirect surface, cursor, or DnD
    /// icon (or live lock surface while locked) currently has pending `wl_surface.frame` callbacks
    /// waiting to be signaled.
    #[must_use]
    pub fn has_visible_pending_frame_callbacks(&self) -> bool {
        if self.core.is_locked() {
            for entry in self.session_lock.live_surfaces() {
                if surface_tree_has_frame_callbacks(entry.lock_surface.wl_surface()) {
                    return true;
                }
            }
            if let CursorImageStatus::Surface(ref cursor_surface) = self.cursor_status
                && let Some(lock_client) = self.session_lock.active_client_id()
                && cursor_surface
                    .client()
                    .is_some_and(|c| c.id() == lock_client)
                && surface_tree_has_frame_callbacks(cursor_surface)
            {
                return true;
            }
            return false;
        }
        for (&win_id, window) in &self.windows {
            if !self.is_window_visible(win_id) {
                continue;
            }
            if let Some(wl) = window.wl_surface() {
                if surface_tree_has_frame_callbacks(&wl) {
                    return true;
                }
                if window.as_wayland().is_some() {
                    for (popup, _loc) in PopupManager::popups_for_surface(&wl) {
                        if surface_tree_has_frame_callbacks(popup.wl_surface()) {
                            return true;
                        }
                    }
                }
            }
        }
        for or_win in &self.override_redirect_windows {
            if let Some(wl) = or_win.wl_surface()
                && surface_tree_has_frame_callbacks(&wl)
            {
                return true;
            }
        }
        if let CursorImageStatus::Surface(ref cursor_surface) = self.cursor_status
            && surface_tree_has_frame_callbacks(cursor_surface)
        {
            return true;
        }
        if let Some(ref dnd_icon) = self.dnd_icon
            && surface_tree_has_frame_callbacks(&dnd_icon.surface)
        {
            return true;
        }
        false
    }

    /// Returns `true` if any **inactive-workspace** window or popup currently has pending
    /// `wl_surface.frame` callbacks waiting to be signaled.
    #[must_use]
    pub fn has_inactive_pending_frame_callbacks(&self) -> bool {
        for (&win_id, window) in &self.windows {
            if self.is_window_visible(win_id) {
                continue;
            }
            if let Some(wl) = window.wl_surface() {
                if surface_tree_has_frame_callbacks(&wl) {
                    return true;
                }
                if window.as_wayland().is_some() {
                    for (popup, _loc) in PopupManager::popups_for_surface(&wl) {
                        if surface_tree_has_frame_callbacks(popup.wl_surface()) {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    /// Returns `true` if any mapped window, popup, override-redirect surface, cursor, or DnD icon
    /// currently has pending `wl_surface.frame` callbacks waiting to be signaled.
    #[must_use]
    pub fn has_pending_frame_callbacks(&self) -> bool {
        self.has_visible_pending_frame_callbacks() || self.has_inactive_pending_frame_callbacks()
    }

    /// Sends Wayland frame-done callbacks to every **visible** mapped toplevel, X11 surface,
    /// override-redirect window, active popup surface tree, cursor, and DnD icon (or exclusively
    /// live lock surfaces while locked).
    pub fn send_visible_frame_callbacks(&self) {
        let time_ms = u32::try_from(self.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
        if self.core.is_locked() {
            for entry in self.session_lock.live_surfaces() {
                send_frames_surface_tree(entry.lock_surface.wl_surface(), time_ms);
            }
            if let CursorImageStatus::Surface(ref cursor_surface) = self.cursor_status
                && let Some(lock_client) = self.session_lock.active_client_id()
                && cursor_surface
                    .client()
                    .is_some_and(|c| c.id() == lock_client)
            {
                send_frames_surface_tree(cursor_surface, time_ms);
            }
            return;
        }
        for (&win_id, window) in &self.windows {
            if !self.is_window_visible(win_id) {
                continue;
            }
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

    /// Sends Wayland frame-done callbacks to **inactive-workspace** windows and their popups
    /// (called at a throttled cadence on DRM so hidden apps do not render at 144 Hz while still
    /// avoiding swapchain stalls).
    pub fn send_inactive_frame_callbacks(&self) {
        let time_ms = u32::try_from(self.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
        for (&win_id, window) in &self.windows {
            if self.is_window_visible(win_id) {
                continue;
            }
            // Throttle frame callbacks for suspended/frozen stashed windows so we do not flood
            // suspended/frozen client sockets while keeping `StashedExempt` windows live.
            if let Some(win) = self.core.window(win_id)
                && win.stashed
                && matches!(
                    win.stash_suspend_state,
                    StashSuspendState::WaylandSuspended | StashSuspendState::ProcessFrozen
                )
            {
                continue;
            }
            if let Some(wl) = window.wl_surface() {
                send_frames_surface_tree(&wl, time_ms);
                if window.as_wayland().is_some() {
                    for (popup, _loc) in PopupManager::popups_for_surface(&wl) {
                        send_frames_surface_tree(popup.wl_surface(), time_ms);
                    }
                }
            }
        }
    }

    /// Sends Wayland frame-done callbacks to every mapped toplevel, X11 surface, override-redirect
    /// window, and active popup surface tree.
    pub fn send_frame_callbacks(&self) {
        self.send_visible_frame_callbacks();
        self.send_inactive_frame_callbacks();
    }

    /// Returns whether the Wayland seat pointer currently holds an active grab (e.g. a Chromium
    /// `xdg_popup` context menu grab).
    #[must_use]
    pub fn has_popup_grab(&self) -> bool {
        self.pointer.is_grabbed()
    }

    #[inline]
    pub(crate) fn record_pointer_motion_target(
        &mut self,
        under: Option<&(FocusTarget, Point<f64, Logical>)>,
        location: Point<f64, Logical>,
    ) {
        self.last_pointer_surface_local = under.map(|(_, origin)| location - *origin);
    }

    /// Synchronizes pointer focus at the current cursor position if (and only if) the surface
    /// under the pointer or its surface-local coordinates changed since the last pointer update.
    ///
    /// No-ops while a pointer grab (`xdg_popup` / DnD), compositor interactive move/resize grab,
    /// or active pointer lock/confinement is held, and never triggers focus-follows-mouse hover
    /// stealing.
    pub fn sync_pointer_focus_if_changed(&mut self, time_msec: u32) {
        if self.pointer.is_grabbed()
            || self.dnd_active
            || self.core.active_grab().is_some()
            || self.has_active_pointer_constraint()
        {
            return;
        }
        let under = self.surface_under_pointer();
        let current_focus = self.pointer.current_focus();
        let unchanged = match (current_focus.as_ref(), under.as_ref()) {
            (None, None) => true,
            (Some(cur), Some((next, next_origin))) if cur == next => {
                let next_local = self.pointer_location - *next_origin;
                self.last_pointer_surface_local.is_some_and(|prev| {
                    (prev.x - next_local.x).abs() < 1e-6 && (prev.y - next_local.y).abs() < 1e-6
                })
            }
            _ => false,
        };
        if unchanged {
            if under.is_none() {
                self.last_pointer_surface_local = None;
            }
            return;
        }
        self.record_pointer_motion_target(under.as_ref(), self.pointer_location);
        let serial = SERIAL_COUNTER.next_serial();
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

    /// Refreshes pointer focus (or active `DnDGrab` target surface) at the current pointer
    /// coordinates without moving the cursor (used after DnD drops and cross-workspace drags).
    ///
    /// No-ops while an active pointer lock or confinement is held so unrelated panel/output
    /// refreshes never emit `wl_pointer.motion` or steal focus from the constrained surface.
    pub fn refresh_pointer_focus(&mut self, time_msec: u32) {
        if self.has_active_pointer_constraint() {
            return;
        }
        let serial = SERIAL_COUNTER.next_serial();
        let under = self.surface_under_pointer();
        self.record_pointer_motion_target(under.as_ref(), self.pointer_location);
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
        self.last_pointer_surface_local = None;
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
        const BTN_MIDDLE: u32 = 0x112;

        if state == ButtonState::Pressed {
            self.notify_user_activity(Instant::now());
        }
        let serial = SERIAL_COUNTER.next_serial();
        if self.core.is_locked() {
            if state == ButtonState::Pressed
                && let Some((FocusTarget::LockSurface(lock_surf), _)) = self.surface_under_pointer()
            {
                let target = Some(FocusTarget::LockSurface(lock_surf));
                if self.keyboard.current_focus() != target {
                    let keyboard = self.keyboard.clone();
                    if keyboard.is_grabbed() {
                        keyboard.unset_grab(self);
                    }
                    keyboard.set_focus(self, target, serial);
                }
            }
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
            return;
        }

        let px = self.pointer_location.x as f32;
        let py = self.pointer_location.y as f32;

        if self.core.is_overview_active() {
            if state == ButtonState::Released && button == BTN_RIGHT && self.overview_pan_drag {
                self.overview_pan_drag = false;
                return;
            }

            if let Some((FocusTarget::ShellPanel(panel_surface), _)) = self
                .shell_panel_under_pointer_in_layers(
                    panel_layer_rank(PanelLayer::Bar),
                    panel_layer_rank(PanelLayer::Overlay),
                )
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
                return;
            }

            if state == ButtonState::Pressed {
                match button {
                    BTN_LEFT => {
                        if let Some(item) = self.overview_item_at(px, py) {
                            let mode = if self.modifiers.shift {
                                CloseOverviewMode::PullToCurrent
                            } else {
                                CloseOverviewMode::Confirm
                            };
                            self.dispatch(Action::OverviewSelectItem(item));
                            self.dispatch(Action::CloseOverview { mode });
                        } else {
                            self.dispatch(Action::CloseOverview {
                                mode: CloseOverviewMode::Cancel,
                            });
                        }
                        self.sync_pointer_focus_if_changed(time_msec);
                    }
                    BTN_MIDDLE => {
                        if let Some(OverviewItemId::Window(win_id)) = self.overview_item_at(px, py)
                        {
                            let _ = self.close_window(win_id);
                        }
                    }
                    BTN_RIGHT => {
                        self.overview_pan_drag = true;
                    }
                    _ => {}
                }
            }
            return;
        }

        if state == ButtonState::Released && self.core.active_grab().is_some() {
            self.dispatch(Action::EndGrab);
            self.sync_all_window_output_memberships();
            return;
        }

        // When an xdg_popup, DnD grab, or active pointer lock/confinement is active, deliver
        // button events directly to the current pointer focus without starting window move/resize
        // grabs or stealing focus via hit-testing at `pointer_location`.
        if !self.pointer.is_grabbed() && !self.has_active_pointer_constraint() {
            if state == ButtonState::Pressed {
                self.sync_pointer_output_focus(self.pointer_location);
            }
            let has_top_panel = self
                .shell_panel_under_pointer_in_layers(
                    panel_layer_rank(PanelLayer::Bar),
                    panel_layer_rank(PanelLayer::Overlay),
                )
                .is_some();
            if state == ButtonState::Pressed
                && button == BTN_LEFT
                && !self.is_mod_held()
                && !has_top_panel
                && self.popup_surface_under_pointer().is_none()
                && let Some(clicked_id) = self.tab_indicator_window_at(px, py)
            {
                self.dispatch(Action::FocusWindow { id: clicked_id });
                let expected = self.focused_window_target();
                if self.shell.exclusive_keyboard_surface().is_none()
                    && self.keyboard.current_focus() != expected
                {
                    let keyboard = self.keyboard.clone();
                    keyboard.set_focus(self, expected, serial);
                }
                return;
            }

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
                    if let Some(modal_id) = self.topmost_modal_descendant(win_id) {
                        self.redirect_focus_to_modal(modal_id, serial);
                        return;
                    }
                    if button == BTN_LEFT {
                        self.dispatch(Action::BeginMove {
                            window: win_id,
                            pointer: (px, py),
                        });
                    } else {
                        self.dispatch(Action::BeginResize {
                            window: win_id,
                            pointer: (px, py),
                            edges: None,
                        });
                    }
                    return;
                }

                if state == ButtonState::Pressed
                    && self.popup_surface_under_pointer().is_none()
                    && let Some((win_id, _, _)) = self.window_at_visual(px, py)
                {
                    if let Some(modal_id) = self.topmost_modal_descendant(win_id) {
                        self.redirect_focus_to_modal(modal_id, serial);
                        return;
                    }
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

            // If pointer focus is stale relative to the surface currently under `pointer_location`
            // (for example right after a locked pointer is destroyed following a
            // `set_cursor_position_hint` over an overlapping window), synchronize pointer focus
            // before delivering the press so the clicked surface receives the event.
            if state == ButtonState::Pressed {
                let under = self.surface_under_pointer();
                if self.pointer.current_focus().as_ref() != under.as_ref().map(|(target, _)| target)
                {
                    let enter_serial = SERIAL_COUNTER.next_serial();
                    self.record_pointer_motion_target(under.as_ref(), self.pointer_location);
                    let pointer = self.pointer.clone();
                    pointer.motion(
                        self,
                        under,
                        &MotionEvent {
                            location: self.pointer_location,
                            serial: enter_serial,
                            time: time_msec,
                        },
                    );
                    pointer.frame(self);
                }
            }
        }

        let target_client = (state == ButtonState::Pressed)
            .then(|| {
                self.pointer
                    .current_focus()
                    .and_then(|f| f.wl_surface().and_then(|s| s.client()).map(|c| c.id()))
            })
            .flatten();
        let was_dnd = self.dnd_active;
        let button_serial = SERIAL_COUNTER.next_serial();
        let pointer = self.pointer.clone();
        pointer.button(
            self,
            &ButtonEvent {
                button,
                state,
                serial: button_serial,
                time: time_msec,
            },
        );
        pointer.frame(self);
        if let Some(client_id) = target_client {
            self.record_input_serial(button_serial, client_id, Instant::now());
        }

        // Immediately snap normal pointer focus onto the drop target after a DnD release so hover
        // and subsequent clicks work without requiring extra mouse movement.
        if was_dnd && !self.dnd_active {
            self.refresh_pointer_focus(time_msec);
        }
    }

    /// Returns `true` if a key event represents a hardware power/sleep/suspend/hibernate key that
    /// MUST NOT wake idle timers or DPMS when pressed.
    #[must_use]
    const fn is_idle_wake_suppressed_key(raw_xkb_keycode: u32, raw_sym: u32, mod_sym: u32) -> bool {
        // Raw Linux evdev KEY_POWER (116), KEY_SLEEP (142), KEY_SUSPEND (205) + XKB offset 8.
        matches!(raw_xkb_keycode, 124 | 150 | 213)
            || matches!(
                raw_sym,
                xkb::keysyms::KEY_XF86PowerOff
                    | xkb::keysyms::KEY_XF86Sleep
                    | xkb::keysyms::KEY_XF86Suspend
                    | xkb::keysyms::KEY_XF86Hibernate
            )
            || matches!(
                mod_sym,
                xkb::keysyms::KEY_XF86PowerOff
                    | xkb::keysyms::KEY_XF86Sleep
                    | xkb::keysyms::KEY_XF86Suspend
                    | xkb::keysyms::KEY_XF86Hibernate
            )
    }

    /// Returns `true` if an XKB keysym name belongs to the hardware `XF86*` family.
    #[must_use]
    fn is_xf86_hardware_key_name(key_name: &str) -> bool {
        key_name
            .as_bytes()
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"xf86"))
    }

    /// Builds a canonical [`KeyChord`] from live XKB modifier flags and a resolved keysym name.
    ///
    /// Keeps `Super` (`Logo`) active everywhere, stops stealing `Alt` chords while a fullscreen
    /// client is active, and bypasses `allow_alt_mod` interference for `XF86*` hardware keys.
    #[must_use]
    fn build_key_chord_from_xkb(
        modifiers: &ModifiersState,
        key_name: &str,
        has_active_fullscreen: bool,
    ) -> KeyChord {
        let allow_alt_mod = !has_active_fullscreen && !Self::is_xf86_hardware_key_name(key_name);
        KeyChord::new(
            KeyModifiers {
                mod_key: modifiers.logo || (allow_alt_mod && modifiers.alt),
                shift: modifiers.shift,
                ctrl: modifiers.ctrl,
            },
            key_name,
        )
    }

    /// Collects deduplicated candidate keysyms for keybind resolution in precedence order:
    ///
    /// 1. `modified_sym()` — honors layout layers (e.g. Neo layer 4 producing `Left` from `S`).
    /// 2. `raw_syms().first()` — honors level-1 symbols when Shift/modifiers alter the modified
    ///    keysym (e.g. `Mod+Shift+1` produces `exclam` modified and `1` raw).
    /// 3. `raw_latin_sym_or_raw_current_sym()` — falls back to a Latin/ASCII layout symbol when a
    ///    non-Latin layout (e.g. Cyrillic `ru,us`) is active so Latin-key binds still fire.
    #[must_use]
    fn keybind_candidate_syms(keysym_handle: &KeysymHandle<'_>) -> ([Keysym; 3], usize) {
        let mut syms = [Keysym::new(xkb::keysyms::KEY_NoSymbol); 3];
        let mut len = 0_usize;

        let mut push_unique = |sym: Keysym| {
            if sym.raw() == xkb::keysyms::KEY_NoSymbol || syms[..len].contains(&sym) {
                return;
            }
            syms[len] = sym;
            len += 1;
        };

        push_unique(keysym_handle.modified_sym());
        if let Some(raw_sym) = keysym_handle.raw_syms().first().copied() {
            push_unique(raw_sym);
        }
        if let Some(latin_sym) = keysym_handle.raw_latin_sym_or_raw_current_sym() {
            push_unique(latin_sym);
        }

        (syms, len)
    }

    /// Evaluates deduplicated candidate keybinds (`modified_sym`, `raw_sym`,
    /// `raw_latin_sym_or_raw_current_sym`) in precedence order, stopping at the first registered
    /// bind matching `workflow_registry.dispatch_key_with_policy`.
    ///
    /// Deduplicates both raw [`Keysym`]s and canonicalized [`KeyChord`]s (for example `KEY_W` and
    /// `KEY_w` both canonicalize to `"w"`) so the workflow registry is never queried twice for the
    /// same chord.
    fn dispatch_workflow_key_candidates(
        &self,
        modifiers: &ModifiersState,
        keysym_handle: &KeysymHandle<'_>,
        has_active_fullscreen: bool,
        locked: bool,
        is_repeat: bool,
    ) -> Option<(KeyChord, Keysym, Vec<Action>)> {
        let (candidate_syms, sym_count) = Self::keybind_candidate_syms(keysym_handle);
        if sym_count == 0 {
            return None;
        }

        let ctx = self.workflow_context();
        let mut tried_chords: [Option<KeyChord>; 3] = [None, None, None];
        let mut tried_len = 0_usize;

        for &sym in &candidate_syms[..sym_count] {
            let key_name = xkb::keysym_get_name(sym);
            if key_name.is_empty() {
                continue;
            }
            let chord = Self::build_key_chord_from_xkb(modifiers, &key_name, has_active_fullscreen);
            if tried_chords[..tried_len]
                .iter()
                .flatten()
                .any(|prev| prev == &chord)
            {
                continue;
            }
            if let Some(actions) = self
                .workflow_registry
                .dispatch_key_with_policy(&chord, &ctx, locked, is_repeat)
            {
                return Some((chord, sym, actions));
            }
            tried_chords[tried_len] = Some(chord);
            tried_len += 1;
        }
        None
    }

    /// Arms the compositor-side auto-repeat timer for a held repeatable shortcut or hardware key
    /// using the live XKB `repeat_delay` / `repeat_rate` configuration (no-op when
    /// `repeat_rate <= 0`).
    fn arm_key_repeat(&mut self, keycode: Keycode, chord: KeyChord, now: Instant) {
        let kb = self.xkb_runtime.snapshot();
        let Ok(rate) = u32::try_from(kb.repeat_rate) else {
            self.active_key_repeat = None;
            return;
        };
        if rate == 0 {
            self.active_key_repeat = None;
            return;
        }
        let delay_ms = u64::try_from(kb.repeat_delay).unwrap_or(0);
        let interval_us = (1_000_000_u64 / u64::from(rate)).max(1_000);
        self.active_key_repeat = Some(ActiveKeyRepeat {
            keycode,
            chord,
            next_fire: now + Duration::from_millis(delay_ms),
            interval: Duration::from_micros(interval_us),
        });
    }

    /// Returns the remaining duration until the next scheduled compositor-side key repeat tick,
    /// or `None` when no repeatable hardware/compositor key is currently held.
    #[must_use]
    pub fn next_key_repeat_deadline(&self, now: Instant) -> Option<Duration> {
        let repeat = self.active_key_repeat.as_ref()?;
        Some(repeat.next_fire.saturating_duration_since(now))
    }

    /// Advances the compositor-side key-repeat timer at `now`, dispatching repeatable actions for
    /// any due ticks while re-evaluating live session-lock and workflow keybind policies on every
    /// tick. Returns `true` if at least one repeat tick fired.
    pub fn poll_key_repeat(&mut self, now: Instant) -> bool {
        let mut fired_any = false;
        let mut ticks = 0_usize;

        while ticks < MAX_KEY_REPEAT_TICKS_PER_POLL {
            let Some(repeat) = self.active_key_repeat.clone() else {
                break;
            };
            if now < repeat.next_fire {
                break;
            }
            if !self
                .xkb_runtime
                .pressed_keycodes()
                .contains(&repeat.keycode)
            {
                self.active_key_repeat = None;
                break;
            }

            let locked = self.is_session_locked();
            if locked && !self.session_lock.policy.allow_media_keys {
                self.active_key_repeat = None;
                break;
            }

            let ctx = self.workflow_context();
            let Some(actions) =
                self.workflow_registry
                    .dispatch_key_with_policy(&repeat.chord, &ctx, locked, true)
            else {
                self.active_key_repeat = None;
                break;
            };
            if actions.is_empty() {
                self.active_key_repeat = None;
                break;
            }

            for action in actions {
                self.dispatch(action);
            }
            self.notify_user_activity(now);
            fired_any = true;
            ticks += 1;

            if let Some(active) = self.active_key_repeat.as_mut() {
                if active.keycode == repeat.keycode {
                    active.next_fire = repeat.next_fire + repeat.interval;
                } else {
                    break;
                }
            } else {
                break;
            }
        }

        // If the host stalled past `MAX_KEY_REPEAT_TICKS_PER_POLL`, snap the schedule forward
        // instead of carrying stale catch-up debt into subsequent frames.
        if ticks == MAX_KEY_REPEAT_TICKS_PER_POLL
            && let Some(active) = self.active_key_repeat.as_mut()
            && active.next_fire <= now
        {
            active.next_fire = now + active.interval;
        }

        fired_any
    }

    /// Processes a raw XKB keycode press or release through held-key tracking, the Wayland IME
    /// grab arbitration layer, VT switcher, overview keyboard interceptor, and Luau workflow
    /// keybind registry.
    pub fn handle_key_event(&mut self, keycode: Keycode, key_state: KeyState, time: u32) {
        self.handle_key_event_at(keycode, key_state, time, Instant::now());
    }

    /// Clock-injected implementation of [`Self::handle_key_event`] used by production input
    /// dispatch and deterministic key-repeat unit tests.
    pub fn handle_key_event_at(
        &mut self,
        keycode: Keycode,
        key_state: KeyState,
        time: u32,
        now: Instant,
    ) {
        let is_repeat = key_state == KeyState::Pressed
            && self.xkb_runtime.pressed_keycodes().contains(&keycode);
        match key_state {
            KeyState::Released => {
                if self
                    .active_key_repeat
                    .as_ref()
                    .is_some_and(|repeat| repeat.keycode == keycode)
                {
                    self.active_key_repeat = None;
                }
            }
            KeyState::Pressed if !is_repeat => {
                self.active_key_repeat = None;
            }
            KeyState::Pressed => {}
        }
        self.xkb_runtime.record_key_transition(keycode, key_state);
        if self.core.is_locked() {
            let _ = self.poll_session_lock();
            self.sync_lock_keyboard_focus();
        }
        let serial = SERIAL_COUNTER.next_serial();
        let prev_modifiers = self.modifiers;
        let mut suppressed_release = false;
        let mut cancel_dnd = false;
        let mut overview_close_window: Option<WindowId> = None;
        let mut matched_chord: Option<KeyChord> = None;
        let mut suppress_idle_wake = matches!(keycode.raw(), 124 | 150 | 213);

        let routing = crate::ime::route_hardware_key_with_ime::<Vec<Action>, _>(
            self,
            keycode,
            key_state,
            serial,
            time,
            |state, modifiers, keysym_handle| {
                state.modifiers = *modifiers;
                if key_state == KeyState::Released {
                    if state.suppressed_keys.remove(&keycode) {
                        suppressed_release = true;
                        return FilterResult::Intercept(Vec::new());
                    }
                    return FilterResult::Forward;
                }

                // `key_state == KeyState::Pressed` from here down.
                let raw_sym = keysym_handle
                    .raw_syms()
                    .first()
                    .copied()
                    .unwrap_or_else(|| keysym_handle.modified_sym());
                let mod_sym = keysym_handle.modified_sym();
                if Self::is_idle_wake_suppressed_key(keycode.raw(), raw_sym.raw(), mod_sym.raw()) {
                    suppress_idle_wake = true;
                }

                let result = if state.is_session_locked() {
                    if state.session_lock.policy.allow_vt_switch_while_locked
                        && let Some(vt) = vt_switch_target(mod_sym.raw())
                    {
                        state.pending_vt_switch = Some(vt);
                        FilterResult::Intercept(Vec::new())
                    } else if state.session_lock.policy.allow_media_keys
                        && let Some((chord, matched_sym, actions)) = state
                            .dispatch_workflow_key_candidates(
                                modifiers,
                                &keysym_handle,
                                false,
                                true,
                                is_repeat,
                            )
                    {
                        if !actions.is_empty() {
                            let media_key =
                                crate::session_lock::classify_locked_media_key(matched_sym.raw())
                                    .or_else(|| {
                                        crate::session_lock::classify_locked_media_key(
                                            raw_sym.raw(),
                                        )
                                    })
                                    .or_else(|| {
                                        crate::session_lock::classify_locked_media_key(
                                            mod_sym.raw(),
                                        )
                                    });
                            if let Some(key) = media_key {
                                state.session_lock.record_media_key(key);
                            }
                        }
                        matched_chord = Some(chord);
                        FilterResult::Intercept(actions)
                    } else {
                        FilterResult::Forward
                    }
                } else if let Some(vt) = vt_switch_target(mod_sym.raw()) {
                    state.pending_vt_switch = Some(vt);
                    FilterResult::Intercept(Vec::new())
                } else if state.core.is_overview_active() {
                    let key_mods = KeyModifiers {
                        mod_key: modifiers.logo || modifiers.alt,
                        shift: modifiers.shift,
                        ctrl: modifiers.ctrl,
                    };
                    let typed_char = (!modifiers.ctrl && !modifiers.logo && !modifiers.alt)
                        .then(|| mod_sym.key_char())
                        .flatten()
                        .filter(|ch| !ch.is_control());
                    let outcome = if typed_char.is_some() {
                        let key_name = if mod_sym.raw() == xkb::keysyms::KEY_ISO_Left_Tab {
                            "ISO_Left_Tab".to_owned()
                        } else {
                            xkb::keysym_get_name(mod_sym)
                        };
                        state.overview_key_outcome(&key_name, key_mods, typed_char)
                    } else {
                        let (candidate_syms, sym_count) =
                            Self::keybind_candidate_syms(&keysym_handle);
                        let mut matched = OverviewKeyOutcome::Swallow;
                        for &cand_sym in &candidate_syms[..sym_count] {
                            let key_name = if cand_sym.raw() == xkb::keysyms::KEY_ISO_Left_Tab {
                                "ISO_Left_Tab".to_owned()
                            } else {
                                xkb::keysym_get_name(cand_sym)
                            };
                            if key_name.is_empty() {
                                continue;
                            }
                            let next = state.overview_key_outcome(&key_name, key_mods, None);
                            if !matches!(next, OverviewKeyOutcome::Swallow) {
                                matched = next;
                                break;
                            }
                        }
                        matched
                    };
                    match outcome {
                        OverviewKeyOutcome::Actions(actions) => FilterResult::Intercept(actions),
                        OverviewKeyOutcome::CloseWindow(win_id) => {
                            overview_close_window = Some(win_id);
                            FilterResult::Intercept(Vec::new())
                        }
                        OverviewKeyOutcome::Swallow => FilterResult::Intercept(Vec::new()),
                    }
                } else if state.dnd_active
                    && (mod_sym.raw() == xkb::keysyms::KEY_Escape
                        || raw_sym.raw() == xkb::keysyms::KEY_Escape)
                {
                    cancel_dnd = true;
                    FilterResult::Intercept(Vec::new())
                } else if let Some((chord, _, actions)) = state.dispatch_workflow_key_candidates(
                    modifiers,
                    &keysym_handle,
                    state.core.has_active_fullscreen(),
                    false,
                    is_repeat,
                ) {
                    matched_chord = Some(chord);
                    FilterResult::Intercept(actions)
                } else {
                    FilterResult::Forward
                };

                match result {
                    FilterResult::Intercept(actions) => {
                        state.suppressed_keys.insert(keycode);
                        FilterResult::Intercept(actions)
                    }
                    FilterResult::Forward => {
                        if is_repeat && state.suppressed_keys.contains(&keycode) {
                            FilterResult::Intercept(Vec::new())
                        } else {
                            state.suppressed_keys.remove(&keycode);
                            FilterResult::Forward
                        }
                    }
                }
            },
        );

        // If a modifier required by an armed key-repeat chord was released (e.g. releasing `Mod`
        // while holding `H` during `Mod+Shift+H` resize), disarm the repeat immediately.
        if key_state == KeyState::Released
            && let Some(ref repeat) = self.active_key_repeat
        {
            let mods = self.keyboard.modifier_state();
            let req = repeat.chord.modifiers;
            if (req.mod_key && !mods.logo && !mods.alt)
                || (req.shift && !mods.shift)
                || (req.ctrl && !mods.ctrl)
            {
                self.active_key_repeat = None;
            }
        }

        // Keep cached XKB layout and locked modifier flags (`Caps Lock`, `Num Lock`) in sync so
        // `kylver.osd` and `kylver-shell` immediately receive `compositor.changed`.
        let mod_state = self.keyboard.modifier_state();
        let next_locks = KeyboardLockState {
            caps_lock: mod_state.caps_lock,
            num_lock: mod_state.num_lock,
        };
        let locks_changed = self.keyboard_locks != next_locks;
        if locks_changed {
            self.keyboard_locks = next_locks;
        }
        let active_group = Layout(mod_state.serialized.layout_effective);
        if self.xkb_runtime.sync_active_layout_from_xkb(active_group) || locks_changed {
            self.push_shell_state_snapshot();
        }

        // If a suppressed modifier key release changed XKB modifier state (for example, releasing
        // `Super` that was originally pressed while Overview was open and held across exit),
        // broadcast the updated modifier mask to the focused surface without leaking a stray key
        // release event.
        if suppressed_release
            && prev_modifiers.serialized != mod_state.serialized
            && (!self.core.is_locked()
                || matches!(
                    self.keyboard.current_focus(),
                    Some(FocusTarget::LockSurface(_))
                ))
            && let Some(focus) = self.keyboard.current_focus()
        {
            let seat = self.seat.clone();
            KeyboardTarget::modifiers(&focus, &seat, self, mod_state, serial);
        }

        if key_state == KeyState::Pressed && !suppress_idle_wake {
            self.notify_user_activity(now);
        }

        let intercepted_actions = match routing {
            ImeKeyRouting::HandledByIme => return,
            ImeKeyRouting::Fallthrough(actions) => actions,
        };

        if key_state == KeyState::Pressed
            && !self.core.is_locked()
            && !cancel_dnd
            && overview_close_window.is_none()
            && intercepted_actions.is_none()
            && let Some(client_id) = self
                .keyboard
                .current_focus()
                .and_then(|f| f.wl_surface().and_then(|s| s.client()).map(|c| c.id()))
        {
            self.record_input_serial(serial, client_id, now);
        }

        if cancel_dnd {
            self.cancel_dnd(serial, time);
        } else if let Some(win_id) = overview_close_window {
            let _ = self.close_window(win_id);
        } else if let Some(actions) = intercepted_actions {
            let had_actions = !actions.is_empty();
            if key_state == KeyState::Pressed
                && !is_repeat
                && let Some(chord) = matched_chord
                && actions.iter().any(kylver_luau::action_is_repeatable)
            {
                self.arm_key_repeat(keycode, chord, now);
            }
            for action in actions {
                self.dispatch(action);
            }
            // If the user switched workspaces mid-drag (e.g. `Mod+2` while dragging a
            // file), immediately deliver `wl_data_device::enter` to the newly visible
            // window under the pointer.
            if had_actions && self.dnd_active {
                self.refresh_pointer_focus(time);
            }
        }
    }

    /// Resolves the sanitized scroll speed multiplier (`0.1..=10.0`, default `1.0`) for an axis
    /// event from explicit `device_ctx` or the cached [`Self::device_scroll_factors`] map.
    fn resolve_scroll_factor(&self, device_ctx: Option<&InputDeviceContext>, dev_id: &str) -> f64 {
        let raw = device_ctx.map(|ctx| ctx.scroll_factor).unwrap_or_else(|| {
            self.device_scroll_factors
                .get(dev_id)
                .copied()
                .unwrap_or(DEFAULT_SCROLL_FACTOR)
        });
        if raw.is_finite() {
            raw.clamp(MIN_SCROLL_FACTOR, MAX_SCROLL_FACTOR)
        } else {
            DEFAULT_SCROLL_FACTOR
        }
    }

    /// Resolves an optional Wayland output connector mapping for a touchscreen or tablet device.
    fn resolve_mapped_output<'a>(
        &'a self,
        device_ctx: Option<&'a InputDeviceContext>,
        dev_id: &str,
    ) -> Option<&'a str> {
        device_ctx
            .and_then(|ctx| ctx.mapped_output.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.device_mapped_outputs
                    .get(dev_id)
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
    }

    /// Maps an [`AbsolutePositionEvent`] into global logical compositor coordinates, honoring an
    /// optional `mapped_output` connector name and otherwise targeting the focused or primary
    /// independent output.
    fn map_absolute_event_to_logical<B: InputBackend, E: AbsolutePositionEvent<B>>(
        &self,
        event: &E,
        mapped_output: Option<&str>,
    ) -> Point<f64, Logical> {
        let target_output = mapped_output
            .and_then(|name| {
                self.outputs
                    .iter()
                    .find(|out| out.enabled && out.is_independent() && out.info.name == name)
            })
            .or_else(|| {
                self.focused_output()
                    .filter(|out| out.enabled && out.is_independent())
                    .or_else(|| self.primary_output())
            });

        if let Some(out) = target_output {
            let logical = out.logical_size();
            let w = logical.width.max(1);
            let h = logical.height.max(1);
            let rel = event.position_transformed((w, h).into());
            (
                f64::from(out.logical_rect.x) + rel.x,
                f64::from(out.logical_rect.y) + rel.y,
            )
                .into()
        } else {
            let out_size = self.core.output_size();
            event.position_transformed((out_size.width.max(1), out_size.height.max(1)).into())
        }
    }

    /// Returns `true` if `surface` belongs to a client with an active `zwp_tablet_seat_v2` object.
    #[must_use]
    fn surface_supports_tablet(&self, surface: &WlSurface) -> bool {
        surface
            .client()
            .is_some_and(|client| self.tablet_seat_clients.contains_key(&client.id()))
    }

    /// Focuses the touched or stylus-tapped managed window or `OnDemand` shell panel during an
    /// unlocked interaction, honoring modal redirects and exclusive shell keyboard panels.
    fn focus_surface_on_direct_contact(
        &mut self,
        pos: Point<f64, Logical>,
        hit: Option<&(FocusTarget, Point<f64, Logical>, Option<WindowId>)>,
        serial: Serial,
    ) {
        self.sync_pointer_output_focus(pos);
        match hit {
            Some((FocusTarget::ShellPanel(panel_surface), _, None)) => {
                if self.shell.exclusive_keyboard_surface().is_none()
                    && self
                        .shell
                        .panel_for_surface(panel_surface)
                        .is_some_and(|p| {
                            p.keyboard_interactivity == KeyboardInteractivity::OnDemand
                        })
                {
                    let keyboard = self.keyboard.clone();
                    keyboard.set_focus(
                        self,
                        Some(FocusTarget::ShellPanel(panel_surface.clone())),
                        serial,
                    );
                }
            }
            Some((_, _, Some(win_id))) => {
                let win_id = *win_id;
                if let Some(modal_id) = self.topmost_modal_descendant(win_id) {
                    self.redirect_focus_to_modal(modal_id, serial);
                    return;
                }
                self.dispatch(Action::FocusWindow { id: win_id });
                let expected = self.focused_window_target();
                if self.shell.exclusive_keyboard_surface().is_none()
                    && self.keyboard.current_focus() != expected
                {
                    let keyboard = self.keyboard.clone();
                    keyboard.set_focus(self, expected, serial);
                }
            }
            _ => {}
        }
    }

    /// Delivers a logical `wl_touch` contact-down event at `pos`, enforcing lock-screen isolation,
    /// overview isolation, multi-finger grab attribution, focus updates, slot tracking, and
    /// `xdg_activation_v1` input serial recording strictly for the actual receiving client.
    pub fn handle_touch_down(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time_msec: u32) {
        self.notify_user_activity(Instant::now());
        let serial = SERIAL_COUNTER.next_serial();

        if self.core.is_locked() {
            let _ = self.poll_session_lock();
            let lock_under = if let Some(grab_data) = self.touch.grab_start_data() {
                match grab_data.focus {
                    Some((FocusTarget::LockSurface(lock_surf), origin)) => {
                        Some((FocusTarget::LockSurface(lock_surf), origin))
                    }
                    _ => None,
                }
            } else {
                match self.lock_surface_under_point(pos) {
                    Some((FocusTarget::LockSurface(lock_surf), origin)) => {
                        Some((FocusTarget::LockSurface(lock_surf), origin))
                    }
                    _ => None,
                }
            };
            if let Some((target, origin)) = lock_under {
                if !self.touch.is_grabbed()
                    && self.keyboard.current_focus().as_ref() != Some(&target)
                {
                    let keyboard = self.keyboard.clone();
                    if keyboard.is_grabbed() {
                        keyboard.unset_grab(self);
                    }
                    keyboard.set_focus(self, Some(target.clone()), serial);
                }
                self.active_touch_points.insert(slot, target.clone());
                self.active_touch_origins.insert(slot, origin);
                self.touch_unframed_slots.insert(slot);
                self.lock_touch_frame_pending = true;
                let touch = self.touch.clone();
                touch.down(
                    self,
                    Some((target, origin)),
                    &TouchDownEventData {
                        slot,
                        location: pos,
                        serial,
                        time: time_msec,
                    },
                );
            }
            return;
        }

        if self.core.is_overview_active() {
            if let Some(grab_data) = self.touch.grab_start_data() {
                if let Some((target @ FocusTarget::ShellPanel(_), origin)) = grab_data.focus {
                    let receiving_client =
                        target.wl_surface().and_then(|s| s.client()).map(|c| c.id());
                    self.active_touch_points.insert(slot, target.clone());
                    self.active_touch_origins.insert(slot, origin);
                    self.touch_unframed_slots.insert(slot);
                    let touch = self.touch.clone();
                    touch.down(
                        self,
                        Some((target, origin)),
                        &TouchDownEventData {
                            slot,
                            location: pos,
                            serial,
                            time: time_msec,
                        },
                    );
                    if let Some(client_id) = receiving_client {
                        self.record_input_serial(serial, client_id, Instant::now());
                    }
                }
                return;
            }

            if let Some((FocusTarget::ShellPanel(panel_surface), origin)) = self
                .shell_panel_under_point_in_layers(
                    pos,
                    panel_layer_rank(PanelLayer::Bar),
                    panel_layer_rank(PanelLayer::Overlay),
                )
            {
                if self.shell.exclusive_keyboard_surface().is_none()
                    && self
                        .shell
                        .panel_for_surface(&panel_surface)
                        .is_some_and(|p| {
                            p.keyboard_interactivity == KeyboardInteractivity::OnDemand
                        })
                {
                    let keyboard = self.keyboard.clone();
                    keyboard.set_focus(
                        self,
                        Some(FocusTarget::ShellPanel(panel_surface.clone())),
                        serial,
                    );
                }
                let target = FocusTarget::ShellPanel(panel_surface);
                let receiving_client = target.wl_surface().and_then(|s| s.client()).map(|c| c.id());
                self.active_touch_points.insert(slot, target.clone());
                self.active_touch_origins.insert(slot, origin);
                self.touch_unframed_slots.insert(slot);
                let touch = self.touch.clone();
                touch.down(
                    self,
                    Some((target, origin)),
                    &TouchDownEventData {
                        slot,
                        location: pos,
                        serial,
                        time: time_msec,
                    },
                );
                if let Some(client_id) = receiving_client {
                    self.record_input_serial(serial, client_id, Instant::now());
                }
                return;
            }

            if let Some(item) = self.overview_item_at(pos.x as f32, pos.y as f32) {
                self.dispatch(Action::OverviewSelectItem(item));
                self.dispatch(Action::CloseOverview {
                    mode: CloseOverviewMode::Confirm,
                });
            } else {
                self.dispatch(Action::CloseOverview {
                    mode: CloseOverviewMode::Cancel,
                });
            }
            self.sync_pointer_focus_if_changed(time_msec);
            return;
        }

        // If a Smithay `TouchDownGrab` is already active, secondary fingers belong to the
        // existing grab target (do NOT focus another window mid-gesture or attribute the
        // activation serial to an unrelated client).
        if let Some(grab_data) = self.touch.grab_start_data() {
            let Some((grab_target, grab_origin)) = grab_data.focus else {
                return;
            };
            let receiving_client = grab_target
                .wl_surface()
                .and_then(|s| s.client())
                .map(|c| c.id());
            self.active_touch_points.insert(slot, grab_target.clone());
            self.active_touch_origins.insert(slot, grab_origin);
            self.touch_unframed_slots.insert(slot);
            let touch = self.touch.clone();
            touch.down(
                self,
                Some((grab_target, grab_origin)),
                &TouchDownEventData {
                    slot,
                    location: pos,
                    serial,
                    time: time_msec,
                },
            );
            if let Some(client_id) = receiving_client {
                self.record_input_serial(serial, client_id, Instant::now());
            }
            return;
        }

        // First finger down with no active grab: if empty desktop is tapped (`hit.is_none()`),
        // return early WITHOUT calling `touch.down(self, None, ...)` so Smithay 0.7 does not
        // install an un-releasable `TouchDownGrab { focus: None }`.
        let Some((target, origin, hit_window)) = self.surface_under_point_with_window(pos) else {
            return;
        };
        let hit_ref = (target.clone(), origin, hit_window);
        self.focus_surface_on_direct_contact(pos, Some(&hit_ref), serial);

        let receiving_client = target.wl_surface().and_then(|s| s.client()).map(|c| c.id());
        self.active_touch_points.insert(slot, target.clone());
        self.active_touch_origins.insert(slot, origin);
        self.touch_unframed_slots.insert(slot);

        let touch = self.touch.clone();
        touch.down(
            self,
            Some((target, origin)),
            &TouchDownEventData {
                slot,
                location: pos,
                serial,
                time: time_msec,
            },
        );
        if let Some(client_id) = receiving_client {
            self.record_input_serial(serial, client_id, Instant::now());
        }
    }

    /// Delivers a logical `wl_touch` motion event at `pos` for `slot`, enforcing lock-screen
    /// isolation so pre-lock contacts can never leak motion to background windows.
    pub fn handle_touch_motion(
        &mut self,
        slot: TouchSlot,
        pos: Point<f64, Logical>,
        time_msec: u32,
    ) {
        self.notify_user_activity(Instant::now());
        if self.core.is_locked() {
            if !matches!(
                self.active_touch_points.get(&slot),
                Some(FocusTarget::LockSurface(_))
            ) {
                return;
            }
            self.touch_unframed_slots.insert(slot);
            self.lock_touch_frame_pending = true;
            let under = self.lock_surface_under_point(pos);
            let touch = self.touch.clone();
            touch.motion(
                self,
                under,
                &TouchMotionEventData {
                    slot,
                    location: pos,
                    time: time_msec,
                },
            );
            return;
        }

        if !self.active_touch_points.contains_key(&slot) {
            return;
        }
        self.touch_unframed_slots.insert(slot);
        let under = self.surface_under_point(pos);
        let touch = self.touch.clone();
        touch.motion(
            self,
            under,
            &TouchMotionEventData {
                slot,
                location: pos,
                time: time_msec,
            },
        );
    }

    /// Delivers a `wl_touch` contact-up event for `slot`, dropping non-lock-surface slots safely
    /// while locked.
    pub fn handle_touch_up(&mut self, slot: TouchSlot, time_msec: u32) {
        self.notify_user_activity(Instant::now());
        let prev = self.active_touch_points.remove(&slot);
        self.active_touch_origins.remove(&slot);
        self.touch_unframed_slots.remove(&slot);
        let Some(prev) = prev else {
            return;
        };
        if self.core.is_locked() {
            if !matches!(prev, FocusTarget::LockSurface(_)) {
                return;
            }
            self.lock_touch_frame_pending = true;
        }
        let serial = SERIAL_COUNTER.next_serial();
        let touch = self.touch.clone();
        touch.up(
            self,
            &TouchUpEventData {
                slot,
                serial,
                time: time_msec,
            },
        );
    }

    /// Cancels active `wl_touch` sessions and clears tracked contact slots.
    pub fn handle_touch_cancel(&mut self, _slot: TouchSlot) {
        self.cancel_active_touches();
    }

    /// Emits `wl_touch::frame` to finalize the current batch of touch events, suppressing frames
    /// while locked unless a lock-surface touch event occurred since lock entry.
    pub fn handle_touch_frame(&mut self) {
        if self.core.is_locked() && !std::mem::take(&mut self.lock_touch_frame_pending) {
            return;
        }
        self.touch_unframed_slots.clear();
        let touch = self.touch.clone();
        touch.frame(self);
    }

    /// Handles a touchpad pinch-begin event, forwarding to the focused Wayland client via
    /// `zwp_pointer_gestures_v1` when unlocked, outside overview, and `pinch_to_client` is enabled.
    pub fn handle_pinch_begin(&mut self, fingers: u32, time_msec: u32) {
        self.notify_user_activity(Instant::now());
        if self.core.is_locked() || self.core.is_overview_active() {
            return;
        }
        if !self.input_store.snapshot().config.gestures.pinch_to_client {
            return;
        }
        if self.active_gesture_owner.is_some() {
            self.cancel_active_gestures(SERIAL_COUNTER.next_serial(), time_msec);
        }
        let serial = SERIAL_COUNTER.next_serial();
        self.active_gesture_owner = Some(ActiveGestureOwner::ClientPinch);
        let pointer = self.pointer.clone();
        pointer.gesture_pinch_begin(
            self,
            &PointerGesturePinchBeginEvent {
                serial,
                time: time_msec,
                fingers,
            },
        );
    }

    /// Handles a touchpad pinch-update event when a client-owned pinch is active.
    pub fn handle_pinch_update(
        &mut self,
        delta: Point<f64, Logical>,
        scale: f64,
        rotation: f64,
        time_msec: u32,
    ) {
        self.notify_user_activity(Instant::now());
        if self.core.is_locked()
            || self.active_gesture_owner != Some(ActiveGestureOwner::ClientPinch)
        {
            return;
        }
        let pointer = self.pointer.clone();
        pointer.gesture_pinch_update(
            self,
            &PointerGesturePinchUpdateEvent {
                time: time_msec,
                delta,
                scale,
                rotation,
            },
        );
    }

    /// Handles a touchpad pinch-end event when a client-owned pinch is active.
    pub fn handle_pinch_end(&mut self, cancelled: bool, time_msec: u32) {
        self.notify_user_activity(Instant::now());
        if self.active_gesture_owner != Some(ActiveGestureOwner::ClientPinch) {
            return;
        }
        self.active_gesture_owner = None;
        if self.core.is_locked() {
            return;
        }
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.pointer.clone();
        pointer.gesture_pinch_end(
            self,
            &PointerGesturePinchEndEvent {
                serial,
                time: time_msec,
                cancelled,
            },
        );
    }

    /// Handles a touchpad hold-begin event, forwarding to the focused Wayland client via
    /// `zwp_pointer_gestures_v1` when unlocked, outside overview, and `pinch_to_client` is enabled.
    pub fn handle_hold_begin(&mut self, fingers: u32, time_msec: u32) {
        self.notify_user_activity(Instant::now());
        if self.core.is_locked() || self.core.is_overview_active() {
            return;
        }
        if !self.input_store.snapshot().config.gestures.pinch_to_client {
            return;
        }
        if self.active_gesture_owner.is_some() {
            self.cancel_active_gestures(SERIAL_COUNTER.next_serial(), time_msec);
        }
        let serial = SERIAL_COUNTER.next_serial();
        self.active_gesture_owner = Some(ActiveGestureOwner::ClientHold);
        let pointer = self.pointer.clone();
        pointer.gesture_hold_begin(
            self,
            &PointerGestureHoldBeginEvent {
                serial,
                time: time_msec,
                fingers,
            },
        );
    }

    /// Handles a touchpad hold-end event when a client-owned hold is active.
    pub fn handle_hold_end(&mut self, cancelled: bool, time_msec: u32) {
        self.notify_user_activity(Instant::now());
        if self.active_gesture_owner != Some(ActiveGestureOwner::ClientHold) {
            return;
        }
        self.active_gesture_owner = None;
        if self.core.is_locked() {
            return;
        }
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.pointer.clone();
        pointer.gesture_hold_end(
            self,
            &PointerGestureHoldEndEvent {
                serial,
                time: time_msec,
                cancelled,
            },
        );
    }

    fn track_active_tablet_tool(&mut self, desc: &TabletToolDescriptor) {
        if !self.active_tablet_tools.contains(desc) {
            self.active_tablet_tools.push(desc.clone());
        }
    }

    fn untrack_active_tablet_tool(&mut self, desc: &TabletToolDescriptor) {
        self.active_tablet_tools.retain(|existing| existing != desc);
    }

    /// Processes a backend input event (keyboard shortcuts, pointer focus, touch, gestures,
    /// graphics tablet tools, and forwarding).
    pub fn handle_input_event<B: InputBackend>(&mut self, event: InputEvent<B>) {
        self.handle_input_event_with_device_context(event, None);
    }

    /// Processes a backend input event with optional originating hardware [`InputDeviceContext`]
    /// (`scroll_factor` and `mapped_output`), falling back to cached per-device maps keyed by
    /// `Event::device(&event).id()`.
    pub fn handle_input_event_with_device_context<B: InputBackend>(
        &mut self,
        event: InputEvent<B>,
        device_ctx: Option<&InputDeviceContext>,
    ) {
        match event {
            InputEvent::Keyboard { event } => {
                self.handle_key_event(event.key_code(), event.state(), Event::time_msec(&event));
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
                let pos: Point<f64, Logical> =
                    if let Some(bounds) = self.outputs.independent_bounding_rect() {
                        let span_w = (bounds.width.round() as i32).max(1);
                        let span_h = (bounds.height.round() as i32).max(1);
                        let rel = event.position_transformed((span_w, span_h).into());
                        (f64::from(bounds.x) + rel.x, f64::from(bounds.y) + rel.y).into()
                    } else {
                        let out_size = self.core.output_size();
                        event.position_transformed((out_size.width, out_size.height).into())
                    };
                self.apply_pointer_motion(pos, event.time_msec());
            }
            InputEvent::PointerButton { event } => {
                self.apply_pointer_button(event.button_code(), event.state(), event.time_msec());
            }
            InputEvent::PointerAxis { event } => {
                self.notify_user_activity(Instant::now());
                let dev_id = event.device().id();
                let scroll_factor = self.resolve_scroll_factor(device_ctx, &dev_id);
                let source = event.source();
                let horizontal_v120 = event
                    .amount_v120(Axis::Horizontal)
                    .filter(|v| v.is_finite())
                    .map(|v| v * scroll_factor);
                let vertical_v120 = event
                    .amount_v120(Axis::Vertical)
                    .filter(|v| v.is_finite())
                    .map(|v| v * scroll_factor);
                let horizontal = event
                    .amount(Axis::Horizontal)
                    .filter(|v| v.is_finite())
                    .map(|v| v * scroll_factor)
                    .or_else(|| horizontal_v120.map(|v| v * 15.0 / 120.0))
                    .unwrap_or(0.0);
                let vertical = event
                    .amount(Axis::Vertical)
                    .filter(|v| v.is_finite())
                    .map(|v| v * scroll_factor)
                    .or_else(|| vertical_v120.map(|v| v * 15.0 / 120.0))
                    .unwrap_or(0.0);

                if !self.core.is_locked() && self.core.is_overview_active() {
                    self.handle_overview_scroll_axis(horizontal, vertical);
                    return;
                }

                if !self.core.is_locked() && self.is_mod_held() {
                    if horizontal != 0.0 || vertical != 0.0 {
                        self.dispatch(Action::LayoutScrollAxis {
                            dx: horizontal as f32,
                            dy: vertical as f32,
                            modifiers: KeyModifiers {
                                mod_key: true,
                                shift: self.modifiers.shift,
                                ctrl: self.modifiers.ctrl,
                            },
                        });
                    }
                    return;
                }

                let mut frame = AxisFrame::new(event.time_msec()).source(source);
                if horizontal != 0.0 {
                    frame = frame
                        .value(Axis::Horizontal, horizontal)
                        .relative_direction(
                            Axis::Horizontal,
                            event.relative_direction(Axis::Horizontal),
                        );
                }
                if vertical != 0.0 {
                    frame = frame.value(Axis::Vertical, vertical).relative_direction(
                        Axis::Vertical,
                        event.relative_direction(Axis::Vertical),
                    );
                }
                if matches!(source, AxisSource::Wheel | AxisSource::WheelTilt) {
                    if let Some(steps) = horizontal_v120
                        .map(|v| v.round() as i32)
                        .filter(|&v| v != 0)
                    {
                        frame = frame.v120(Axis::Horizontal, steps);
                    }
                    if let Some(steps) = vertical_v120.map(|v| v.round() as i32).filter(|&v| v != 0)
                    {
                        frame = frame.v120(Axis::Vertical, steps);
                    }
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
            InputEvent::TouchDown { event } => {
                let dev_id = event.device().id();
                let mapped_output = self
                    .resolve_mapped_output(device_ctx, &dev_id)
                    .map(str::to_owned);
                let pos = self.map_absolute_event_to_logical(&event, mapped_output.as_deref());
                self.handle_touch_down(event.slot(), pos, event.time_msec());
            }
            InputEvent::TouchMotion { event } => {
                let dev_id = event.device().id();
                let mapped_output = self
                    .resolve_mapped_output(device_ctx, &dev_id)
                    .map(str::to_owned);
                let pos = self.map_absolute_event_to_logical(&event, mapped_output.as_deref());
                self.handle_touch_motion(event.slot(), pos, event.time_msec());
            }
            InputEvent::TouchUp { event } => {
                self.handle_touch_up(event.slot(), event.time_msec());
            }
            InputEvent::TouchCancel { event } => {
                self.handle_touch_cancel(event.slot());
            }
            InputEvent::TouchFrame { .. } => {
                self.handle_touch_frame();
            }
            InputEvent::GestureSwipeBegin { event } => {
                self.notify_user_activity(Instant::now());
                if self.core.is_locked() {
                    self.active_swipe = None;
                    self.active_gesture_owner = None;
                    return;
                }
                let fingers = event.fingers();
                let time_ms = event.time_msec();
                if self.active_gesture_owner.is_some() {
                    self.cancel_active_gestures(SERIAL_COUNTER.next_serial(), time_ms);
                }
                let gestures = self.input_store.snapshot().config.gestures;
                let owner = if self.is_pointer_locked() {
                    ActiveGestureOwner::ClientSwipe
                } else if gestures.workspace_swipe_fingers > 0
                    && fingers == gestures.workspace_swipe_fingers
                {
                    ActiveGestureOwner::CompositorWorkspace
                } else if gestures.overview_swipe_fingers > 0
                    && fingers == gestures.overview_swipe_fingers
                {
                    ActiveGestureOwner::CompositorOverview
                } else {
                    ActiveGestureOwner::ClientSwipe
                };
                if owner == ActiveGestureOwner::ClientSwipe && self.core.is_overview_active() {
                    return;
                }
                self.active_gesture_owner = Some(owner);

                match owner {
                    ActiveGestureOwner::CompositorWorkspace => {
                        self.active_swipe = Some(ActiveSwipeGesture {
                            fingers,
                            accum_dx: 0.0,
                            accum_dy: 0.0,
                            last_time_ms: time_ms,
                            vx: 0.0,
                            vy: 0.0,
                            locked_axis: None,
                        });
                        if !self.core.is_overview_active() {
                            self.dispatch(Action::LayoutGesture {
                                phase: GesturePhase::Begin,
                                fingers,
                                dx: 0.0,
                                dy: 0.0,
                                vx: 0.0,
                                vy: 0.0,
                            });
                        }
                    }
                    ActiveGestureOwner::CompositorOverview => {
                        self.active_swipe = Some(ActiveSwipeGesture {
                            fingers,
                            accum_dx: 0.0,
                            accum_dy: 0.0,
                            last_time_ms: time_ms,
                            vx: 0.0,
                            vy: 0.0,
                            locked_axis: None,
                        });
                    }
                    ActiveGestureOwner::ClientSwipe => {
                        self.active_swipe = None;
                        let serial = SERIAL_COUNTER.next_serial();
                        let pointer = self.pointer.clone();
                        pointer.gesture_swipe_begin(
                            self,
                            &PointerGestureSwipeBeginEvent {
                                serial,
                                time: time_ms,
                                fingers,
                            },
                        );
                    }
                    ActiveGestureOwner::ClientPinch | ActiveGestureOwner::ClientHold => {}
                }
            }
            InputEvent::GestureSwipeUpdate { event } => {
                self.notify_user_activity(Instant::now());
                if self.core.is_locked() {
                    self.active_swipe = None;
                    self.active_gesture_owner = None;
                    return;
                }
                let delta = event.delta();
                let time_ms = event.time_msec();
                match self.active_gesture_owner {
                    Some(ActiveGestureOwner::ClientSwipe) => {
                        let pointer = self.pointer.clone();
                        pointer.gesture_swipe_update(
                            self,
                            &PointerGestureSwipeUpdateEvent {
                                time: time_ms,
                                delta,
                            },
                        );
                    }
                    Some(
                        owner @ (ActiveGestureOwner::CompositorWorkspace
                        | ActiveGestureOwner::CompositorOverview),
                    ) => {
                        let overview_active = self.core.is_overview_active();
                        let invert_x = self
                            .input_store
                            .snapshot()
                            .config
                            .gestures
                            .workspace_swipe_invert;
                        let x_sign = if invert_x { -1.0 } else { 1.0 };
                        let Some(swipe) = self.active_swipe.as_mut() else {
                            return;
                        };
                        let dt_ms = time_ms.wrapping_sub(swipe.last_time_ms);
                        swipe.last_time_ms = time_ms;
                        swipe.accum_dx += delta.x;
                        swipe.accum_dy += delta.y;
                        let cam_dx = -delta.x * 2.0 * x_sign;
                        let cam_dy = -delta.y * 2.0;
                        if dt_ms > 0 && dt_ms < 500 {
                            let dt_s = f64::from(dt_ms) / 1000.0;
                            let inst_vx = cam_dx / dt_s;
                            let inst_vy = cam_dy / dt_s;
                            const VEL_SMOOTHING: f64 = 0.35;
                            swipe.vx = swipe.vx * (1.0 - VEL_SMOOTHING) + inst_vx * VEL_SMOOTHING;
                            swipe.vy = swipe.vy * (1.0 - VEL_SMOOTHING) + inst_vy * VEL_SMOOTHING;
                        }
                        if owner == ActiveGestureOwner::CompositorWorkspace
                            && overview_active
                            && swipe.locked_axis.is_none()
                            && swipe.accum_dx.abs().max(swipe.accum_dy.abs()) >= 8.0
                        {
                            swipe.locked_axis =
                                Some(if swipe.accum_dy.abs() > swipe.accum_dx.abs() {
                                    SwipeAxis::Vertical
                                } else {
                                    SwipeAxis::Horizontal
                                });
                        }
                        let fingers = swipe.fingers;
                        let locked_axis = swipe.locked_axis;
                        let vx = swipe.vx;
                        let vy = swipe.vy;
                        if owner == ActiveGestureOwner::CompositorWorkspace {
                            if overview_active {
                                if self.core.overview().is_filtered()
                                    && locked_axis == Some(SwipeAxis::Horizontal)
                                    && delta.x != 0.0
                                {
                                    self.dispatch(Action::OverviewPanCamera(cam_dx as f32));
                                }
                            } else {
                                self.dispatch(Action::LayoutGesture {
                                    phase: GesturePhase::Update,
                                    fingers,
                                    dx: cam_dx as f32,
                                    dy: cam_dy as f32,
                                    vx: vx as f32,
                                    vy: vy as f32,
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
            InputEvent::GestureSwipeEnd { event } => {
                self.notify_user_activity(Instant::now());
                if self.core.is_locked() {
                    self.active_swipe = None;
                    self.active_gesture_owner = None;
                    return;
                }
                let cancelled = event.cancelled();
                let time_ms = event.time_msec();
                match self.active_gesture_owner.take() {
                    Some(ActiveGestureOwner::ClientSwipe) => {
                        self.active_swipe = None;
                        let serial = SERIAL_COUNTER.next_serial();
                        let pointer = self.pointer.clone();
                        pointer.gesture_swipe_end(
                            self,
                            &PointerGestureSwipeEndEvent {
                                serial,
                                time: time_ms,
                                cancelled,
                            },
                        );
                    }
                    Some(ActiveGestureOwner::CompositorWorkspace) => {
                        let Some(swipe) = self.active_swipe.take() else {
                            return;
                        };
                        let overview_active = self.core.is_overview_active();
                        if !overview_active {
                            self.dispatch(Action::LayoutGesture {
                                phase: if cancelled {
                                    GesturePhase::Cancel
                                } else {
                                    GesturePhase::End
                                },
                                fingers: swipe.fingers,
                                dx: 0.0,
                                dy: 0.0,
                                vx: swipe.vx as f32,
                                vy: swipe.vy as f32,
                            });
                        } else if !cancelled
                            && !self.core.overview().is_filtered()
                            && swipe.locked_axis == Some(SwipeAxis::Vertical)
                            && swipe.accum_dy.abs() > 40.0
                        {
                            let delta = if swipe.accum_dy < 0.0 { 1 } else { -1 };
                            self.dispatch(Action::OverviewJumpSection(delta));
                        }
                    }
                    Some(ActiveGestureOwner::CompositorOverview) => {
                        let Some(swipe) = self.active_swipe.take() else {
                            return;
                        };
                        let overview_active = self.core.is_overview_active();
                        if !cancelled {
                            if swipe.accum_dy < -40.0 && !overview_active {
                                self.dispatch(Action::OpenOverview);
                            } else if swipe.accum_dy > 40.0 && overview_active {
                                self.dispatch(Action::CloseOverview {
                                    mode: CloseOverviewMode::Confirm,
                                });
                            }
                        }
                    }
                    _ => {
                        self.active_swipe = None;
                    }
                }
            }
            InputEvent::GesturePinchBegin { event } => {
                self.handle_pinch_begin(event.fingers(), event.time_msec());
            }
            InputEvent::GesturePinchUpdate { event } => {
                self.handle_pinch_update(
                    event.delta(),
                    event.scale(),
                    event.rotation(),
                    event.time_msec(),
                );
            }
            InputEvent::GesturePinchEnd { event } => {
                self.handle_pinch_end(event.cancelled(), event.time_msec());
            }
            InputEvent::GestureHoldBegin { event } => {
                self.handle_hold_begin(event.fingers(), event.time_msec());
            }
            InputEvent::GestureHoldEnd { event } => {
                self.handle_hold_end(event.cancelled(), event.time_msec());
            }
            InputEvent::TabletToolProximity { event } => {
                self.notify_user_activity(Instant::now());
                let time_ms = event.time_msec();
                if self.core.is_locked() {
                    self.cancel_active_tablet_tools(time_ms, false);
                    return;
                }
                let dev_id = event.device().id();
                let mapped_output = self
                    .resolve_mapped_output(device_ctx, &dev_id)
                    .map(str::to_owned);
                let raw_pos = self.map_absolute_event_to_logical(&event, mapped_output.as_deref());
                let pos = self.clamp_pointer(raw_pos);
                let serial = SERIAL_COUNTER.next_serial();
                let dh = self.display_handle.clone();
                let tablet_seat = self.seat.tablet_seat();
                let tablet_desc = TabletDescriptor::from(&event.device());
                let tablet = tablet_seat.add_tablet::<Self>(&dh, &tablet_desc);
                let tool_desc = event.tool();
                let tool = tablet_seat.add_tool::<Self>(self, &dh, &tool_desc);

                match event.state() {
                    ProximityState::In => {
                        self.track_active_tablet_tool(&tool_desc);
                        self.pointer_location = pos;
                        self.needs_redraw = true;
                        if self.core.is_overview_active() || self.tablet_fallback_tip_down {
                            tool.proximity_out(time_ms);
                            self.apply_pointer_motion(pos, time_ms);
                            return;
                        }
                        let hit = self.surface_under_point(pos);
                        let wl_focus = hit.and_then(|(target, origin)| {
                            target.wl_surface().map(|s| (s.into_owned(), origin))
                        });
                        if let Some((wl, origin)) = wl_focus
                            && self.surface_supports_tablet(&wl)
                        {
                            tool.proximity_in(pos, (wl, origin), &tablet, serial, time_ms);
                            self.sync_cursor_output_membership();
                        } else {
                            self.apply_pointer_motion(pos, time_ms);
                        }
                    }
                    ProximityState::Out => {
                        self.untrack_active_tablet_tool(&tool_desc);
                        tool.proximity_out(time_ms);
                        if std::mem::take(&mut self.tablet_fallback_tip_down) {
                            self.apply_pointer_button(0x110, ButtonState::Released, time_ms);
                        }
                        let held_buttons: Vec<u32> = self.tablet_fallback_buttons.drain().collect();
                        for button in held_buttons {
                            self.apply_pointer_button(button, ButtonState::Released, time_ms);
                        }
                    }
                }
            }
            InputEvent::TabletToolAxis { event } => {
                self.notify_user_activity(Instant::now());
                let time_ms = event.time_msec();
                if self.core.is_locked() {
                    self.cancel_active_tablet_tools(time_ms, false);
                    return;
                }
                let dev_id = event.device().id();
                let mapped_output = self
                    .resolve_mapped_output(device_ctx, &dev_id)
                    .map(str::to_owned);
                let raw_pos = self.map_absolute_event_to_logical(&event, mapped_output.as_deref());
                let pos = self.clamp_pointer(raw_pos);
                let serial = SERIAL_COUNTER.next_serial();
                let dh = self.display_handle.clone();
                let tablet_seat = self.seat.tablet_seat();
                let tablet_desc = TabletDescriptor::from(&event.device());
                let tablet = tablet_seat.add_tablet::<Self>(&dh, &tablet_desc);
                let tool_desc = event.tool();
                let tool = tablet_seat.add_tool::<Self>(self, &dh, &tool_desc);
                self.track_active_tablet_tool(&tool_desc);

                self.pointer_location = pos;
                self.needs_redraw = true;
                if self.core.is_overview_active() || self.tablet_fallback_tip_down {
                    tool.proximity_out(time_ms);
                    self.apply_pointer_motion(pos, time_ms);
                    return;
                }
                let hit = self.surface_under_point(pos);
                let wl_focus = hit.and_then(|(target, origin)| {
                    target.wl_surface().map(|s| (s.into_owned(), origin))
                });
                if let Some((wl, origin)) = wl_focus
                    && self.surface_supports_tablet(&wl)
                {
                    queue_tablet_tool_axes(&tool, &event);
                    tool.motion(pos, Some((wl, origin)), &tablet, serial, time_ms);
                    self.sync_cursor_output_membership();
                } else {
                    tool.proximity_out(time_ms);
                    self.apply_pointer_motion(pos, time_ms);
                }
            }
            InputEvent::TabletToolTip { event } => {
                self.notify_user_activity(Instant::now());
                let time_ms = event.time_msec();
                if self.core.is_locked() {
                    self.cancel_active_tablet_tools(time_ms, false);
                    return;
                }
                let dev_id = event.device().id();
                let mapped_output = self
                    .resolve_mapped_output(device_ctx, &dev_id)
                    .map(str::to_owned);
                let raw_pos = self.map_absolute_event_to_logical(&event, mapped_output.as_deref());
                let pos = self.clamp_pointer(raw_pos);
                let serial = SERIAL_COUNTER.next_serial();
                let dh = self.display_handle.clone();
                let tablet_seat = self.seat.tablet_seat();
                let tablet_desc = TabletDescriptor::from(&event.device());
                let tablet = tablet_seat.add_tablet::<Self>(&dh, &tablet_desc);
                let tool_desc = event.tool();
                let tool = tablet_seat.add_tool::<Self>(self, &dh, &tool_desc);
                self.track_active_tablet_tool(&tool_desc);

                self.pointer_location = pos;
                self.needs_redraw = true;

                // If an active fallback pointer tip-down drag is finishing, always release it on
                // the fallback pointer path even if the stylus crossed onto a tablet-aware client.
                if event.tip_state() == TabletToolTipState::Up
                    && std::mem::take(&mut self.tablet_fallback_tip_down)
                {
                    tool.proximity_out(time_ms);
                    self.apply_pointer_motion(pos, time_ms);
                    self.apply_pointer_button(0x110, ButtonState::Released, time_ms);
                    return;
                }

                if self.core.is_overview_active() {
                    tool.proximity_out(time_ms);
                    self.apply_pointer_motion(pos, time_ms);
                    if event.tip_state() == TabletToolTipState::Down {
                        self.tablet_fallback_tip_down = true;
                        self.apply_pointer_button(0x110, ButtonState::Pressed, time_ms);
                    }
                    return;
                }

                let hit = self.surface_under_point_with_window(pos);
                let wl_focus = hit.as_ref().and_then(|(target, origin, _)| {
                    target.wl_surface().map(|s| (s.into_owned(), *origin))
                });
                if let Some((wl, origin)) = wl_focus
                    && self.surface_supports_tablet(&wl)
                {
                    let client_id = wl.client().map(|c| c.id());
                    if event.tip_state() == TabletToolTipState::Down {
                        self.focus_surface_on_direct_contact(pos, hit.as_ref(), serial);
                    }
                    queue_tablet_tool_axes(&tool, &event);
                    tool.motion(pos, Some((wl, origin)), &tablet, serial, time_ms);
                    self.sync_cursor_output_membership();
                    match event.tip_state() {
                        TabletToolTipState::Down => {
                            tool.tip_down(serial, time_ms);
                            if let Some(cid) = client_id {
                                self.record_input_serial(serial, cid, Instant::now());
                            }
                        }
                        TabletToolTipState::Up => {
                            tool.tip_up(time_ms);
                        }
                    }
                } else {
                    tool.proximity_out(time_ms);
                    self.apply_pointer_motion(pos, time_ms);
                    match event.tip_state() {
                        TabletToolTipState::Down => {
                            self.tablet_fallback_tip_down = true;
                            self.apply_pointer_button(0x110, ButtonState::Pressed, time_ms);
                        }
                        TabletToolTipState::Up => {
                            // Only emit a synthetic release if a matching synthetic press occurred
                            // (already handled above); never synthesize unmatched releases.
                        }
                    }
                }
            }
            InputEvent::TabletToolButton { event } => {
                self.notify_user_activity(Instant::now());
                let time_ms = event.time_msec();
                if self.core.is_locked() {
                    self.cancel_active_tablet_tools(time_ms, false);
                    return;
                }
                let serial = SERIAL_COUNTER.next_serial();
                let dh = self.display_handle.clone();
                let tablet_seat = self.seat.tablet_seat();
                let tool_desc = event.tool();
                let tool = tablet_seat.add_tool::<Self>(self, &dh, &tool_desc);
                self.track_active_tablet_tool(&tool_desc);
                let mapped_button = match event.button() {
                    0x14b => 0x111, // BTN_STYLUS -> BTN_RIGHT
                    0x14c => 0x112, // BTN_STYLUS2 -> BTN_MIDDLE
                    other => other,
                };

                // Always pair a release with any prior synthetic fallback button press regardless
                // of which surface is currently under the stylus.
                if event.button_state() == ButtonState::Released
                    && self.tablet_fallback_buttons.remove(&mapped_button)
                {
                    self.apply_pointer_button(mapped_button, ButtonState::Released, time_ms);
                    return;
                }

                if self.core.is_overview_active() {
                    tool.proximity_out(time_ms);
                    if event.button_state() == ButtonState::Pressed {
                        self.tablet_fallback_buttons.insert(mapped_button);
                        self.apply_pointer_button(mapped_button, ButtonState::Pressed, time_ms);
                    }
                    return;
                }

                let hit = self.surface_under_point(self.pointer_location);
                let wl_focus =
                    hit.and_then(|(target, _)| target.wl_surface().map(|s| s.into_owned()));
                if let Some(wl) = wl_focus
                    && self.surface_supports_tablet(&wl)
                {
                    tool.button(event.button(), event.button_state(), serial, time_ms);
                    if event.button_state() == ButtonState::Pressed
                        && let Some(client) = wl.client()
                    {
                        self.record_input_serial(serial, client.id(), Instant::now());
                    }
                } else if event.button_state() == ButtonState::Pressed {
                    self.tablet_fallback_buttons.insert(mapped_button);
                    self.apply_pointer_button(mapped_button, ButtonState::Pressed, time_ms);
                }
            }
            InputEvent::SwitchToggle { event } => {
                // Lid opened (`SwitchState::Off`) counts as user activity; lid closed
                // (`SwitchState::On`) explicitly does NOT reset idle timers.
                if event.switch() == Some(Switch::Lid) && event.state() == SwitchState::Off {
                    self.notify_user_activity(Instant::now());
                }
            }
            _ => {}
        }
    }

    fn active_window_visual_pose_ref<'a>(
        &'a self,
        w: &'a kylver_core::WindowState,
        sliding: bool,
    ) -> Option<(&'a WindowPose, f32, f32)> {
        if let Some(visual) = self.reconciler.visual_pose_ref(w.id) {
            Some(visual)
        } else if self.core.is_overview_active() {
            let (sx, sy) = self.reconciler.overview_scroll_offset();
            Some((&w.desired_pose, -sx, -sy))
        } else if !sliding || w.workspace != self.core.active_workspace() {
            Some((&w.desired_pose, 0.0, 0.0))
        } else {
            None
        }
    }

    pub(crate) fn surface_under_pointer(&self) -> Option<(FocusTarget, Point<f64, Logical>)> {
        self.surface_under_point(self.pointer_location)
    }

    pub(crate) fn surface_under_point(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        self.surface_under_point_with_window(pos)
            .map(|(target, origin, _)| (target, origin))
    }

    fn lock_surface_under_point(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        if pos == self.pointer_location {
            return self.lock_surface_under_pointer();
        }
        if self.core.session_lock_phase() != kylver_core::SessionLockPhase::Locked {
            return None;
        }
        let out = self
            .outputs
            .output_at_point(pos)
            .or_else(|| self.outputs.primary_output())?;
        let entry = self.session_lock.committed_surface_for_output(out.id)?;
        let origin: Point<f64, Logical> =
            (f64::from(out.logical_rect.x), f64::from(out.logical_rect.y)).into();
        Some((
            FocusTarget::LockSurface(entry.lock_surface.wl_surface().clone()),
            origin,
        ))
    }

    fn surface_under_pointer_with_window(
        &self,
    ) -> Option<(FocusTarget, Point<f64, Logical>, Option<WindowId>)> {
        self.surface_under_point_with_window(self.pointer_location)
    }

    fn surface_under_point_with_window(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(FocusTarget, Point<f64, Logical>, Option<WindowId>)> {
        if self.core.is_locked() {
            return self
                .lock_surface_under_point(pos)
                .map(|(target, origin)| (target, origin, None));
        }

        if self.core.is_overview_active() {
            return self
                .shell_panel_under_point_in_layers(
                    pos,
                    panel_layer_rank(PanelLayer::Bar),
                    panel_layer_rank(PanelLayer::Overlay),
                )
                .map(|(target, origin)| (target, origin, None));
        }

        // 1. Topmost Overlay & Top shell panels intercept pointer/touch input above popups &
        //    windows (Top is skipped while a fullscreen window covers that output).
        if let Some((target, origin)) = self.shell_panel_under_point_in_layers(
            pos,
            panel_layer_rank(PanelLayer::Top),
            panel_layer_rank(PanelLayer::Overlay),
        ) {
            return Some((target, origin, None));
        }

        // 2. Popups and X11 override-redirect menus sit above regular windows and the bar.
        if let Some((target, origin)) = self.popup_surface_under_point(pos) {
            return Some((target, origin, None));
        }

        // 3. Docked Bar layer panels sit above managed windows (unless fullscreen).
        if let Some((target, origin)) = self.shell_panel_under_point_in_layers(
            pos,
            panel_layer_rank(PanelLayer::Bar),
            panel_layer_rank(PanelLayer::Bar),
        ) {
            return Some((target, origin, None));
        }

        let px = pos.x;
        let py = pos.y;
        let sliding = self.reconciler.is_workspace_sliding();

        // 4. Find the topmost visible managed window across all enabled outputs containing
        //    global logical `(px, py)` in a single zero-clone, zero-allocation pass (ordering by
        //    highest `(z_index, id)`), then resolve subsurfaces via `under_from_surface_tree`.
        let mut best: Option<(i32, WindowId, f32, f32, f32)> = None;
        for &win_id in self.core.window_order() {
            let Some(w) = self.core.window(win_id) else {
                continue;
            };
            if !self.core.is_workspace_visible(w.workspace) {
                continue;
            }
            let Some((pose, offset_x, offset_y)) = self.active_window_visual_pose_ref(w, sliding)
            else {
                continue;
            };
            if pose.hidden || (pose.opacity <= 0.01 && w.desired_pose.opacity <= 0.01) {
                continue;
            }
            let effective_z = self.effective_modal_z_index(win_id, pose.z_index);
            if let Some((best_z, best_id, ..)) = best
                && (effective_z, win_id) <= (best_z, best_id)
            {
                continue;
            }
            let vis_w = (pose.rect.width * pose.scale).max(1.0);
            let vis_h = (pose.rect.height * pose.scale).max(1.0);
            let vis_x = (pose.rect.x + offset_x) + (pose.rect.width - vis_w) * pose.anchor.x;
            let vis_y = (pose.rect.y + offset_y) + (pose.rect.height - vis_h) * pose.anchor.y;
            if px < f64::from(vis_x)
                || py < f64::from(vis_y)
                || px >= f64::from(vis_x + vis_w)
                || py >= f64::from(vis_y + vis_h)
            {
                continue;
            }
            if self
                .windows
                .get(&win_id)
                .and_then(ManagedWindow::wl_surface)
                .is_none()
            {
                continue;
            }
            best = Some((effective_z, win_id, vis_x, vis_y, pose.scale));
        }

        if let Some((_, win_id, vis_x, vis_y, scale)) = best
            && let Some(window) = self.windows.get(&win_id)
            && let Some(wl_surface) = window.wl_surface()
        {
            let geo_offset = if window.as_wayland().is_some() {
                window_geometry_offset(&wl_surface)
            } else {
                (0, 0).into()
            };
            let insets = crate::ssd_input::window_content_insets(
                self,
                win_id,
                kylver_ssd::SsdNegotiationPolicy::default(),
            );
            let pose_scale = f64::from(scale.clamp(0.05, 8.0));
            let content_origin_x = vis_x + insets.left * scale;
            let content_origin_y = vis_y + insets.top * scale;
            let surface_origin: Point<f64, Logical> = (
                f64::from(
                    content_origin_x.round() as i32
                        - (f64::from(geo_offset.x) * pose_scale).round() as i32,
                ),
                f64::from(
                    content_origin_y.round() as i32
                        - (f64::from(geo_offset.y) * pose_scale).round() as i32,
                ),
            )
                .into();
            let rel: Point<f64, Logical> = (px - surface_origin.x, py - surface_origin.y).into();
            if let ManagedWindow::X11(x11) = window {
                return Some((FocusTarget::X11(x11.clone()), surface_origin, Some(win_id)));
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
                return Some((FocusTarget::Wayland(surf), hit_origin, Some(win_id)));
            }
            return Some((
                FocusTarget::Wayland(wl_surface),
                surface_origin,
                Some(win_id),
            ));
        }

        // 5. Bottom and Background shell panels sit behind managed windows.
        self.shell_panel_under_point_in_layers(
            pos,
            panel_layer_rank(PanelLayer::Background),
            panel_layer_rank(PanelLayer::Bottom),
        )
        .map(|(target, origin)| (target, origin, None))
    }

    fn popup_surface_under_pointer(&self) -> Option<(FocusTarget, Point<f64, Logical>)> {
        self.popup_surface_under_point(self.pointer_location)
    }

    fn popup_surface_under_point(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        if self.core.is_overview_active() {
            return None;
        }
        let px = pos.x;
        let py = pos.y;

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

        // 2. Check native Wayland xdg_popup trees across all visible outputs front-to-back
        //    without cloning `WindowPose` (zero heap allocation when no popups are active).
        let sliding = self.reconciler.is_workspace_sliding();
        let mut popup_parents: Vec<(i32, WindowId, f32, f32)> = Vec::new();
        for &win_id in self.core.window_order() {
            let Some(w) = self.core.window(win_id) else {
                continue;
            };
            if !self.core.is_workspace_visible(w.workspace) {
                continue;
            }
            let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&win_id) else {
                continue;
            };
            if PopupManager::popups_for_surface(toplevel.wl_surface())
                .next()
                .is_none()
            {
                continue;
            }
            let Some((pose, offset_x, offset_y)) = self.active_window_visual_pose_ref(w, sliding)
            else {
                continue;
            };
            if pose.hidden || (pose.opacity <= 0.01 && w.desired_pose.opacity <= 0.01) {
                continue;
            }
            popup_parents.push((
                pose.z_index,
                win_id,
                pose.rect.x + offset_x,
                pose.rect.y + offset_y,
            ));
        }

        if popup_parents.len() > 1 {
            popup_parents.sort_unstable_by_key(|a| std::cmp::Reverse((a.0, a.1)));
        }

        for (_, win_id, win_x, win_y) in popup_parents {
            let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&win_id) else {
                continue;
            };
            let insets = crate::ssd_input::window_content_insets(
                self,
                win_id,
                kylver_ssd::SsdNegotiationPolicy::default(),
            );
            let win_origin_x = (win_x + insets.left).round() as i32;
            let win_origin_y = (win_y + insets.top).round() as i32;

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
        let insets = crate::ssd_input::window_content_insets(
            self,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let content_rect = insets.content_rect(pose.rect);
        (content_rect.x.round() as i32, content_rect.y.round() as i32).into()
    }

    fn unconstrain_popup(&self, surface: &PopupSurface, positioner: PositionerState) {
        let popup = PopupKind::Xdg(surface.clone());
        let parent_origin = self.popup_parent_toplevel_origin(&popup);

        let parent_output_id = find_popup_root_surface(&popup)
            .ok()
            .and_then(|root| self.surface_to_window.get(&root.id()).copied())
            .and_then(|win_id| self.core.output_for_window(win_id))
            .unwrap_or_else(|| self.core.focused_output());

        let target = if let Some(out_core) = self.core.output(parent_output_id) {
            let bounds = if self.core.has_fullscreen_on_output(parent_output_id) {
                out_core.logical_rect
            } else {
                out_core.usable_global_rect()
            };
            Rectangle::new(
                (
                    bounds.x.round() as i32 - parent_origin.x,
                    bounds.y.round() as i32 - parent_origin.y,
                )
                    .into(),
                (
                    (bounds.width.round() as i32).max(1),
                    (bounds.height.round() as i32).max(1),
                )
                    .into(),
            )
        } else {
            let out = self.core.output_size();
            let top = if self.core.has_active_fullscreen() {
                0
            } else {
                self.core.top_inset()
            };
            Rectangle::new(
                (-parent_origin.x, top - parent_origin.y).into(),
                (out.width.max(1), (out.height - top).max(1)).into(),
            )
        };

        let unconstrained = positioner.get_unconstrained_geometry(target);
        surface.with_pending_state(|state| {
            state.geometry = unconstrained;
            state.positioner = positioner;
        });
    }
}

fn rects_overlap(a: Rect, b: Rect) -> bool {
    let ax1 = a.x + a.width.max(0.0);
    let ay1 = a.y + a.height.max(0.0);
    let bx1 = b.x + b.width.max(0.0);
    let by1 = b.y + b.height.max(0.0);
    a.x < bx1 && ax1 > b.x && a.y < by1 && ay1 > b.y
}

fn ceil_scale_from_120(scale_120: u32) -> i32 {
    i32::try_from(scale_120.max(60).div_ceil(120).max(1)).unwrap_or(1)
}

const fn wl_output_transform_from_quarter_turns(turns: u8) -> wl_output::Transform {
    match turns % 4 {
        1 => wl_output::Transform::_90,
        2 => wl_output::Transform::_180,
        3 => wl_output::Transform::_270,
        _ => wl_output::Transform::Normal,
    }
}

fn leave_surface_tree_on_output(surface: &WlSurface, output_id: OutputId, output: &Output) {
    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |surf, states, &()| {
            if let Some(lock) = states.data_map.get::<Mutex<SurfaceOutputState>>() {
                let mut guard = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.entered.retain(|&oid| oid != output_id);
            }
            output.leave(surf);
        },
        |_, _, &()| true,
    );
}

fn surface_tree_has_frame_callbacks(surface: &WlSurface) -> bool {
    let found = std::cell::Cell::new(false);
    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| {
            if found.get() {
                TraversalAction::Break
            } else {
                TraversalAction::DoChildren(())
            }
        },
        |_surf, states, &()| {
            if !found.get()
                && !states
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .current()
                    .frame_callbacks
                    .is_empty()
            {
                found.set(true);
            }
        },
        |_, _, &()| !found.get(),
    );
    found.get()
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

/// Returns `true` when output-local logical point `(local_px, local_py)` lies inside both
/// `panel.geometry` and the panel `wl_surface`'s committed `input_region`.
///
/// Per the Wayland specification, `SurfaceAttributes::input_region == None` means the entire
/// surface accepts input, whereas `Some(region)` restricts input to points inside `region`
/// (in surface-local logical coordinates), so an empty `wl_region` makes the panel click-through.
#[must_use]
pub(crate) fn shell_panel_contains_input_point(
    panel: &ShellPanelRecord,
    local_px: f64,
    local_py: f64,
) -> bool {
    if !panel.geometry.contains(local_px, local_py) {
        return false;
    }
    let surf_x = local_px - f64::from(panel.geometry.x);
    let surf_y = local_py - f64::from(panel.geometry.y);
    let surf_pt: Point<i32, Logical> = (surf_x.floor() as i32, surf_y.floor() as i32).into();
    with_states(&panel.surface, |states| {
        states
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .input_region
            .as_ref()
            .is_none_or(|region| region.contains(surf_pt))
    })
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
        let _ = add_pre_commit_hook::<Self, _>(surface, |state, _dh, surface| {
            let syncobj_enabled = state.drm_syncobj_state.is_some();
            let is_subsurface = get_parent(surface).is_some();
            let maybe_acquire = with_states(surface, |states| {
                let (kind, mut visual_dirty, input_region_changed) = {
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
                    let opaque_changed = match (&pending.opaque_region, &cur_opaque_rects) {
                        (None, None) => false,
                        (Some(p), Some(c)) => {
                            p.rects.len() != c.len()
                                || p.rects.iter().zip(c.iter()).any(|((pk, pr), (ck, cr))| {
                                    std::mem::discriminant(pk) != std::mem::discriminant(ck)
                                        || pr != cr
                                })
                        }
                        _ => true,
                    };
                    let input_region_changed = match (&pending.input_region, &cur_input_rects) {
                        (None, None) => false,
                        (Some(p), Some(c)) => {
                            p.rects.len() != c.len()
                                || p.rects.iter().zip(c.iter()).any(|((pk, pr), (ck, cr))| {
                                    std::mem::discriminant(pk) != std::mem::discriminant(ck)
                                        || pr != cr
                                })
                        }
                        _ => true,
                    };
                    let dirty = kind != PendingBufferCommitKind::None
                        || !pending.damage.is_empty()
                        || pending.buffer_delta.is_some()
                        || pending.buffer_scale != cur_scale
                        || pending.buffer_transform != cur_transform
                        || opaque_changed;
                    (kind, dirty, input_region_changed)
                };
                if !visual_dirty {
                    let mut vp = states.cached_state.get::<ViewportCachedState>();
                    let cur_src = vp.current().src;
                    let cur_size = vp.current().size();
                    let pending = vp.pending();
                    if pending.src != cur_src || pending.size() != cur_size {
                        visual_dirty = true;
                    }
                }
                if !visual_dirty && is_subsurface {
                    let mut sub = states.cached_state.get::<SubsurfaceCachedState>();
                    let cur_loc = sub.current().location;
                    let pending_loc = sub.pending().location;
                    if pending_loc != cur_loc {
                        visual_dirty = true;
                    }
                }
                if !visual_dirty {
                    let mut pres = states.cached_state.get::<PresentationFeedbackCachedState>();
                    if !pres.pending().callbacks.is_empty() {
                        visual_dirty = true;
                    }
                }
                if !visual_dirty {
                    let mut ct = states.cached_state.get::<ContentTypeSurfaceCachedState>();
                    let cur_ct = *ct.current().content_type();
                    let pending_ct = *ct.pending().content_type();
                    if pending_ct != cur_ct {
                        visual_dirty = true;
                    }
                }
                states
                    .data_map
                    .insert_if_missing_threadsafe(PendingCommitBufferFlag::default);
                if let Some(flag) = states.data_map.get::<PendingCommitBufferFlag>() {
                    let mut guard = flag
                        .commits
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.push_back(PendingCommitInfo {
                        kind,
                        visual_dirty,
                        input_region_changed,
                    });
                }
                if !syncobj_enabled || kind != PendingBufferCommitKind::NewBuffer {
                    return None;
                }
                let mut sync_state = states.cached_state.get::<DrmSyncobjCachedState>();
                let pending = sync_state.pending();
                pending.release_point.as_ref()?;
                pending.acquire_point.clone()
            });
            let Some(acquire_point) = maybe_acquire else {
                return;
            };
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
        });
    }

    fn commit(&mut self, surface: &WlSurface) {
        // Read fallback logical buffer dimensions, attached buffer, commit kind, visual-dirty
        // flag, and surface delta BEFORE `on_commit_buffer_handler` takes the buffer assignment
        // out of `SurfaceAttributes`.
        let (fallback_size, committed_buffer, commit_info, buffer_delta) =
            with_states(surface, |states| {
                let commit_info = states
                    .data_map
                    .get::<PendingCommitBufferFlag>()
                    .and_then(|flag| {
                        let mut guard = flag
                            .commits
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.pop_front()
                    })
                    .unwrap_or(PendingCommitInfo {
                        kind: PendingBufferCommitKind::None,
                        visual_dirty: true,
                        input_region_changed: false,
                    });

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
                        let newly_attached = (commit_info.kind
                            == PendingBufferCommitKind::NewBuffer)
                            .then(|| buf.clone());
                        (size, newly_attached)
                    }
                    Some(BufferAssignment::Removed) | None => (None, None),
                };
                (size, buffer, commit_info, attrs.buffer_delta)
            });

        let commit_buffer_kind = commit_info.kind;
        let owning_window = self.window_id_for_surface(surface);
        let surface_visible = owning_window.is_none_or(|id| self.is_window_visible(id));
        if surface_visible {
            if commit_info.visual_dirty {
                self.needs_redraw = true;
            }
        } else if commit_buffer_kind == PendingBufferCommitKind::NewBuffer {
            self.inactive_sync_commit = true;
        }
        if commit_info.visual_dirty
            && !self.core.is_locked()
            && self.image_capture.has_damage_tracking_sessions()
        {
            if let Some(win_id) = owning_window {
                self.image_capture.mark_window_dirty(win_id);
                if surface_visible {
                    if let Some(out_name) = self
                        .core
                        .output_for_window(win_id)
                        .and_then(|oid| self.outputs.get(oid))
                        .map(|out| out.info.name.clone())
                    {
                        self.image_capture.mark_output_dirty(&out_name);
                    } else {
                        self.image_capture.mark_all_outputs_dirty();
                    }
                }
            } else {
                let is_cursor_surf = matches!(
                    self.cursor_status,
                    CursorImageStatus::Surface(ref cs) if cs == surface
                );
                if is_cursor_surf {
                    self.image_capture.mark_cursor_dirty(true);
                } else if surface_visible {
                    self.image_capture.mark_all_outputs_dirty();
                }
            }
        }

        match commit_buffer_kind {
            PendingBufferCommitKind::NewBuffer => {
                if let Some(ref buf) = committed_buffer
                    && get_single_pixel_buffer(buf).is_err()
                {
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

        if self.session_lock.contains_surface(&surface.id()) {
            let has_valid_wl_buffer = (commit_buffer_kind == PendingBufferCommitKind::NewBuffer
                && committed_buffer.as_ref().is_some_and(Resource::is_alive))
                || fallback_size.is_some()
                || (self.track_renderer_buffers
                    && with_renderer_surface_state(surface, |s| s.buffer().is_some())
                        .unwrap_or(false));
            self.on_lock_surface_commit(surface, has_valid_wl_buffer);
            return;
        }

        // Notify PopupManager of popup surface commits and ensure initial configure is sent.
        self.popups.commit(surface);
        let _ = crate::ime::on_ime_popup_commit(self, surface, fallback_size);
        let is_popup_surface = self.popups.find_popup(surface).is_some();
        if let Some(PopupKind::Xdg(ref popup)) = self.popups.find_popup(surface)
            && !popup.is_initial_configure_sent()
            && let Err(err) = popup.send_configure()
        {
            warn!(error = %err, "failed to send initial xdg_popup configure on commit");
        }
        if is_popup_surface
            || commit_buffer_kind == PendingBufferCommitKind::Removed
            || commit_info.input_region_changed
        {
            self.sync_pointer_focus_if_changed(self.elapsed_ms());
        }

        if get_parent(surface).is_some() {
            if let Some(win_id) = self.window_id_for_surface(surface) {
                self.sync_window_output_membership(win_id);
            } else if matches!(self.cursor_status, CursorImageStatus::Surface(_)) {
                self.sync_cursor_output_membership();
            }
        }

        if self.idle_tracker.inhibitor_surface_count() > 0
            && (get_parent(surface).is_some()
                || commit_buffer_kind == PendingBufferCommitKind::Removed
                || self.idle_tracker.is_inhibited())
        {
            self.recompute_idle_inhibition(Instant::now());
        }

        if let Some(panel_target) = self
            .shell
            .panels()
            .find(|panel| panel.surface == *surface)
            .and_then(|panel| {
                panel
                    .output_id
                    .and_then(|oid| self.outputs.get(oid))
                    .filter(|out| out.is_independent())
                    .or_else(|| self.focused_output())
                    .or_else(|| self.primary_output())
                    .map(|out| (out.id, out.logical_rect))
            })
        {
            self.sync_surface_outputs_inner(surface, panel_target.1, Some(panel_target.0));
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

        self.sync_window_metadata(win_id);

        // If a newly mapped transient child window has `xdg_toplevel::set_parent` pointing at a
        // window that recently received an overview close request, rescue it immediately.
        if self.core.is_overview_active() && !self.recent_overview_close_requests.is_empty() {
            let _ = self.maybe_rescue_overview_close_modal_for_child(win_id);
        }

        // Resolve logical committed size honoring `xdg_surface::set_window_geometry` and
        // `wp_viewporter` destination size so Chromium delegated overlays (which may attach a 1x1
        // `wp_single_pixel_buffer_v1` stretched via `wp_viewport` to the root surface) do not
        // report bogus 1x1 window sizes or trigger spurious resize crossfades. For bufferless
        // `kylver_rune_surface_v1` windows, fall back to the logical dimensions from
        // `commit_frame`.
        let committed_size =
            resolve_committed_surface_size(surface, self.track_renderer_buffers, fallback_size)
                .or_else(|| {
                    self.rune_surfaces
                        .surface(&surface.id())
                        .and_then(RuneSurfaceRecord::logical_size)
                });
        if let Some(size) = committed_size {
            // Once a toplevel commits its first mapped buffer/frame, its initial workspace
            // placement is settled so late `set_parent` calls never teleport mapped windows.
            self.pending_toplevel_placement.remove(&win_id);
            if self
                .core
                .window(win_id)
                .is_none_or(|w| w.committed_size != size)
            {
                self.dispatch(Action::WindowCommittedSize { id: win_id, size });
            }
        }

        // For floating Wayland windows with fixed client dimensions (`min_size == max_size > 0`,
        // common in windowed games and dialogs), expand the outer floating frame by any active SSD
        // chrome insets so the titlebar/borders never crop the bottom or right edge of the client.
        if matches!(self.windows.get(&win_id), Some(ManagedWindow::Wayland(_)))
            && self.core.grabbed_window() != Some(win_id)
            && let Some(win) = self.core.window(win_id)
            && !win.fullscreen
            && (win.floating || self.core.is_floating_layout())
        {
            let fixed_client_size = with_states(surface, |states| {
                let mut guard = states.cached_state.get::<SurfaceCachedState>();
                let cur = guard.current();
                if cur.min_size.w > 0 && cur.min_size.h > 0 && cur.min_size == cur.max_size {
                    Some((cur.min_size.w, cur.min_size.h))
                } else {
                    None
                }
            });
            if let Some((min_w, min_h)) = fixed_client_size {
                let insets = crate::ssd_input::floating_window_ssd_insets(
                    self,
                    win_id,
                    kylver_ssd::SsdNegotiationPolicy::default(),
                );
                let usable = self
                    .core
                    .output_for_window(win_id)
                    .and_then(|oid| self.core.output(oid))
                    .map(kylver_core::OutputCoreState::usable_global_rect)
                    .unwrap_or_else(|| {
                        let out = self.core.output_size();
                        let top = self.core.top_inset();
                        Rect::new(
                            0.0,
                            top as f32,
                            (out.width as f32).max(1.0),
                            ((out.height - top).max(1)) as f32,
                        )
                    });
                let max_w = usable.width.max(1.0);
                let max_h = usable.height.max(1.0);
                let target_outer_w = (min_w as f32 + insets.left + insets.right).min(max_w);
                let target_outer_h = (min_h as f32 + insets.top + insets.bottom).min(max_h);
                let cur_rect = win.desired_pose.rect;
                if (cur_rect.width - target_outer_w).abs() > 0.5
                    || (cur_rect.height - target_outer_h).abs() > 0.5
                {
                    let min_x = usable.x;
                    let max_x = (usable.x + max_w - target_outer_w).max(min_x);
                    let min_y = usable.y;
                    let max_y = (usable.y + max_h - target_outer_h).max(min_y);
                    let x = cur_rect.x.clamp(min_x, max_x);
                    let y = cur_rect.y.clamp(min_y, max_y);
                    self.dispatch(Action::SetFloatingRect {
                        id: win_id,
                        rect: Rect::new(x, y, target_outer_w, target_outer_h),
                    });
                }
            }
        }
    }

    fn destroyed(&mut self, surface: &WlSurface) {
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
        let initial_workspace = self.core.active_workspace();
        let raw_prev_focus = self.core.focused_window();
        let prev_focus = self.resolve_pending_prev_focus(initial_workspace, raw_prev_focus);
        let inherited_fullscreen = raw_prev_focus
            .and_then(|pf| self.pending_toplevel_placement.get(&pf))
            .filter(|entry| entry.initial_workspace == initial_workspace)
            .map(|entry| {
                (
                    entry.exited_fullscreen.clone(),
                    entry.prev_last_fullscreen_focus,
                )
            });
        let pre_fullscreen: Vec<WindowId> = self
            .core
            .window_order()
            .iter()
            .copied()
            .filter(|&wid| {
                self.core
                    .window(wid)
                    .is_some_and(|w| w.workspace == initial_workspace && w.fullscreen)
            })
            .collect();
        let pre_last_fullscreen_focus = self.core.last_fullscreen_focus(initial_workspace);
        self.enter_surface_on_focused_output(&wl_surface);
        self.windows.insert(id, ManagedWindow::Wayland(surface));
        self.surface_to_window.insert(wl_id, id);
        let (app_id, title) = self
            .windows
            .get(&id)
            .map(managed_window_metadata)
            .unwrap_or_default();
        info!(?id, "new xdg_toplevel");
        self.dispatch(Action::WindowAdded { id });
        let mut exited_fullscreen: Vec<WindowId> = pre_fullscreen
            .into_iter()
            .filter(|&wid| {
                self.core
                    .window(wid)
                    .is_some_and(|w| w.workspace == initial_workspace && !w.fullscreen)
            })
            .collect();
        let mut prev_last_fullscreen_focus = (!exited_fullscreen.is_empty())
            .then_some(pre_last_fullscreen_focus)
            .flatten();
        if let Some((inherited_fs, inherited_lff)) = inherited_fullscreen {
            for wid in inherited_fs {
                if !exited_fullscreen.contains(&wid) {
                    exited_fullscreen.push(wid);
                }
            }
            if prev_last_fullscreen_focus.is_none() {
                prev_last_fullscreen_focus = inherited_lff;
            }
        }
        self.pending_toplevel_placement.insert(
            id,
            PendingToplevelPlacement {
                initial_workspace,
                prev_focus,
                exited_fullscreen,
                prev_last_fullscreen_focus,
            },
        );
        self.foreign_toplevels
            .register::<Self>(&mut self.foreign_toplevel_list, id, title, app_id);
        self.sync_window_output_membership(id);
        let _ = self.sync_window_metadata(id);
        // Capture `pidfd` on toplevel creation to eliminate connect-to-stash PID reuse races.
        self.capture_wayland_window_pidfd(id);
        // Multi-window scope isolation guard: only resolve systemd unit on map when at least one
        // stashed window is already frozen or awaiting freeze (zero D-Bus overhead otherwise).
        if (!self.stash.frozen_units().is_empty() || self.stash.has_pending_freeze_deadlines())
            && let Some(unit) = self.resolve_wayland_window_systemd_unit(id)
        {
            let downgraded = self.stash.thaw_unit_if_frozen(&unit);
            for win_id in downgraded {
                self.mirror_window_suspend_state(win_id, StashSuspendState::WaylandSuspended);
            }
        }
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let wl_id = surface.wl_surface().id();
        self.prune_touch_points_for_surface(&wl_id);
        if let Some(id) = self.surface_to_window.get(&wl_id).copied() {
            let _ = self.stash.resume_window(id);
            self.recent_overview_close_requests.remove(&id);
            if let Some((pid, _)) = self.wayland_window_pidfds.remove(&id)
                && !self
                    .wayland_window_pidfds
                    .values()
                    .any(|(other_pid, _)| *other_pid == pid)
            {
                self.stash.invalidate_pid_cache(pid);
            }
            let was_focused = self.core.focused_window() == Some(id);
            let was_modal = self.modal_windows.remove(&id);
            let modal_parent = if was_modal {
                self.modal_parent_window(id)
            } else {
                None
            };
            self.pending_toplevel_placement.remove(&id);
            self.surface_to_window.remove(&wl_id);
            self.windows.remove(&id);
            if was_modal || !self.modal_windows.is_empty() {
                self.sync_core_modal_parents();
            }
            self.foreign_toplevels
                .remove(&mut self.foreign_toplevel_list, id);
            info!(?id, "xdg_toplevel destroyed");
            if was_modal {
                self.restore_focus_after_modal(modal_parent, was_focused);
            }
            self.dispatch(Action::WindowRemoved { id });
        }
        if !self.rune_surfaces.prune_dead_surfaces().is_empty() {
            self.needs_redraw = true;
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        let popup_kind = PopupKind::Xdg(surface.clone());
        let parent_win = find_popup_root_surface(&popup_kind)
            .ok()
            .and_then(|root| self.surface_to_window.get(&root.id()).copied());
        if let Some(win_id) = parent_win
            && let Some(out_id) = self.core.output_for_window(win_id)
            && let Some(bounds) = self.outputs.get(out_id).map(|out| out.logical_rect)
        {
            self.update_surface_outputs(surface.wl_surface(), bounds);
        } else {
            self.enter_surface_on_focused_output(surface.wl_surface());
        }
        self.unconstrain_popup(&surface, positioner);
        if let Err(err) = self.popups.track_popup(popup_kind) {
            warn!(error = %err, "failed to track xdg_popup");
        }
        if let Some(win_id) = parent_win {
            self.sync_window_output_membership(win_id);
        }
        if let Err(err) = surface.send_configure() {
            warn!(error = %err, "failed to configure xdg_popup");
        }
        self.recompute_idle_inhibition(Instant::now());
        self.needs_redraw = true;
    }

    fn popup_destroyed(&mut self, _surface: PopupSurface) {
        self.popups.cleanup();
        self.sync_pointer_focus_if_changed(self.elapsed_ms());
        self.recompute_idle_inhibition(Instant::now());
        self.needs_redraw = true;
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        if self.core.is_locked() {
            surface.send_popup_done();
            return;
        }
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
                let keyboard = self
                    .shell
                    .exclusive_keyboard_surface()
                    .is_none()
                    .then(|| seat.get_keyboard())
                    .flatten();
                let ime_keyboard_grab_active = keyboard
                    .as_ref()
                    .is_some_and(crate::ime::is_ime_keyboard_grab);

                // Do not treat an active IME keyboard grab as a conflicting grab: let the popup's
                // pointer grab proceed and leave the IME keyboard grab intact.
                if let Some(ref keyboard) = keyboard
                    && !ime_keyboard_grab_active
                    && keyboard.is_grabbed()
                    && !(keyboard.has_grab(serial)
                        || keyboard.has_grab(grab.previous_serial().unwrap_or(serial)))
                {
                    grab.ungrab(PopupUngrabStrategy::All);
                    return;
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
                if let Some(keyboard) = keyboard
                    && !ime_keyboard_grab_active
                {
                    keyboard.set_focus(self, grab.current_grab(), serial);
                    keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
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
        let popup_kind = PopupKind::Xdg(surface.clone());
        if let Ok(root) = find_popup_root_surface(&popup_kind)
            && let Some(&win_id) = self.surface_to_window.get(&root.id())
        {
            self.sync_window_output_membership(win_id);
        }
        surface.send_repositioned(token);
        if let Err(err) = surface.send_configure() {
            warn!(error = %err, "failed to configure repositioned xdg_popup");
        }
        self.sync_pointer_focus_if_changed(self.elapsed_ms());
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

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: wl_seat::WlSeat,
        _serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        if let Some(&id) = self.surface_to_window.get(&surface.wl_surface().id()) {
            let pointer = (
                self.pointer_location.x as f32,
                self.pointer_location.y as f32,
            );
            let mapped = match edges {
                xdg_toplevel::ResizeEdge::Top => Some(ResizeEdges::TOP),
                xdg_toplevel::ResizeEdge::Bottom => Some(ResizeEdges::BOTTOM),
                xdg_toplevel::ResizeEdge::Left => Some(ResizeEdges::LEFT),
                xdg_toplevel::ResizeEdge::Right => Some(ResizeEdges::RIGHT),
                xdg_toplevel::ResizeEdge::TopLeft => Some(ResizeEdges::TOP_LEFT),
                xdg_toplevel::ResizeEdge::TopRight => Some(ResizeEdges::TOP_RIGHT),
                xdg_toplevel::ResizeEdge::BottomLeft => Some(ResizeEdges::BOTTOM_LEFT),
                xdg_toplevel::ResizeEdge::BottomRight => Some(ResizeEdges::BOTTOM_RIGHT),
                _ => None,
            };
            self.dispatch(Action::BeginResize {
                window: id,
                pointer,
                edges: mapped,
            });
        }
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        let configured = if let Some(&id) = self.surface_to_window.get(&surface.wl_surface().id()) {
            let before = self.core.window(id).map(|w| {
                (
                    w.configured_size,
                    w.activated,
                    w.configured_tiled,
                    w.configured_fullscreen,
                    w.configured_maximized,
                )
            });
            self.dispatch(Action::SetMaximized {
                id,
                maximized: true,
            });
            let after = self.core.window(id).map(|w| {
                (
                    w.configured_size,
                    w.activated,
                    w.configured_tiled,
                    w.configured_fullscreen,
                    w.configured_maximized,
                )
            });
            before != after
        } else {
            false
        };
        if !configured {
            surface.send_configure();
        }
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        let configured = if let Some(&id) = self.surface_to_window.get(&surface.wl_surface().id()) {
            let before = self.core.window(id).map(|w| {
                (
                    w.configured_size,
                    w.activated,
                    w.configured_tiled,
                    w.configured_fullscreen,
                    w.configured_maximized,
                )
            });
            self.dispatch(Action::SetMaximized {
                id,
                maximized: false,
            });
            let after = self.core.window(id).map(|w| {
                (
                    w.configured_size,
                    w.activated,
                    w.configured_tiled,
                    w.configured_fullscreen,
                    w.configured_maximized,
                )
            });
            before != after
        } else {
            false
        };
        if !configured {
            surface.send_configure();
        }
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

    fn title_changed(&mut self, surface: ToplevelSurface) {
        if let Some(&win_id) = self.surface_to_window.get(&surface.wl_surface().id())
            && self.sync_window_metadata(win_id)
        {
            return;
        }
        self.push_shell_state_snapshot();
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        if let Some(&win_id) = self.surface_to_window.get(&surface.wl_surface().id())
            && self.sync_window_metadata(win_id)
        {
            return;
        }
        self.push_shell_state_snapshot();
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        if !self.modal_windows.is_empty() {
            self.sync_core_modal_parents();
        }
        let Some(&id) = self.surface_to_window.get(&surface.wl_surface().id()) else {
            return;
        };
        if self.maybe_rescue_overview_close_modal_for_child(id) {
            return;
        }
        let relocated = self.relocate_unmapped_child_to_parent_workspace(id);
        if !relocated && self.modal_windows.contains(&id) {
            self.apply_modal_presentation(id, &surface);
        }
    }
}

impl XdgDialogHandler for KylverState {
    fn modal_changed(&mut self, toplevel: ToplevelSurface, is_modal: bool) {
        let Some(&id) = self.surface_to_window.get(&toplevel.wl_surface().id()) else {
            return;
        };
        if is_modal {
            self.modal_windows.insert(id);
            self.sync_core_modal_parents();
            if self.maybe_rescue_overview_close_modal_for_child(id) {
                return;
            }
            self.apply_modal_presentation(id, &toplevel);
        } else {
            let was_focused = self.core.focused_window() == Some(id);
            let parent_id = self.modal_parent_window(id);
            if self.modal_windows.remove(&id) {
                self.sync_core_modal_parents();
                self.restore_focus_after_modal(parent_id, was_focused);
            }
        }
    }
}

impl XdgSystemBellHandler for KylverState {
    fn ring(&mut self, surface: Option<WlSurface>) {
        let _ = self.ring_system_bell_at(surface.as_ref(), Instant::now());
    }
}

impl ForeignToplevelListHandler for KylverState {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.foreign_toplevel_list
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
        if self.core.is_locked() {
            set_data_device_focus(&self.display_handle, seat, None);
            set_primary_focus(&self.display_handle, seat, None);
            crate::ime::sync_text_input_focus(self, None);
            return;
        }
        let client = focused
            .and_then(WaylandFocus::wl_surface)
            .and_then(|s| self.display_handle.get_client(s.id()).ok());
        set_data_device_focus(&self.display_handle, seat, client.clone());
        set_primary_focus(&self.display_handle, seat, client);
        crate::ime::sync_text_input_focus(self, focused);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        if self.core.is_locked() {
            let Some(lock_client) = self.session_lock.active_client_id() else {
                return;
            };
            if let CursorImageStatus::Surface(ref surf) = image
                && !surf.client().is_some_and(|c| c.id() == lock_client)
            {
                return;
            }
        }
        self.set_cursor_status(image);
        self.sync_image_copy_cursors();
        self.needs_redraw = true;
    }

    fn led_state_changed(&mut self, _seat: &Seat<Self>, led_state: LedState) {
        self.record_led_state(led_state);
    }
}

impl TabletSeatHandler for KylverState {
    fn tablet_tool_image(&mut self, _tool: &TabletToolDescriptor, image: CursorImageStatus) {
        if self.core.is_locked() {
            return;
        }
        self.set_cursor_status(image);
        self.sync_image_copy_cursors();
        self.needs_redraw = true;
    }
}

impl FractionalScaleHandler for KylverState {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        self.sync_surface_preferred_scale(&surface);
    }
}

impl XdgActivationHandler for KylverState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        let now = Instant::now();
        self.xdg_activation_state
            .retain_tokens(|_, d| d.timestamp.elapsed() <= MAX_ACTIVATION_TOKEN_AGE);
        self.prune_expired_input_serials(now);

        let is_trusted_shell = data
            .client_id
            .as_ref()
            .is_some_and(|cid| self.is_client_id_trusted_shell(cid));

        let trusted = if is_trusted_shell {
            true
        } else {
            let serial_valid = data.serial.as_ref().is_some_and(|(serial, seat_res)| {
                Seat::<Self>::from_resource(seat_res).is_some_and(|s| s == self.seat)
                    && data
                        .client_id
                        .as_ref()
                        .is_some_and(|cid| self.is_recent_input_serial(*serial, cid, now))
            });
            serial_valid && self.is_requester_focused(&data)
        };

        // Enforce per-client quota for non-shell clients before global pool checks, evicting
        // only this same client's oldest token (preferring its oldest untrusted token).
        if !is_trusted_shell && let Some(ref cid) = data.client_id {
            let client_tokens = self
                .xdg_activation_state
                .tokens()
                .filter(|(_, d)| d.client_id.as_ref() == Some(cid))
                .count();
            if client_tokens >= MAX_ACTIVATION_TOKENS_PER_CLIENT {
                let evict = self
                    .oldest_token_matching(|d| {
                        d.client_id.as_ref() == Some(cid) && !Self::token_is_trusted(d)
                    })
                    .or_else(|| self.oldest_token_matching(|d| d.client_id.as_ref() == Some(cid)));
                if let Some(evict) = evict {
                    self.xdg_activation_state.remove_token(&evict);
                }
            }
        }

        if !trusted {
            let untrusted_count = self
                .xdg_activation_state
                .tokens()
                .filter(|(_, d)| Self::token_is_untrusted_client(d))
                .count();
            if untrusted_count >= MAX_UNTRUSTED_ACTIVATION_TOKENS
                || self.xdg_activation_state.tokens().count() >= MAX_ACTIVATION_TOKENS
            {
                debug!(
                    client_id = ?data.client_id,
                    untrusted_count,
                    total_count = self.xdg_activation_state.tokens().count(),
                    cap = MAX_ACTIVATION_TOKENS,
                    untrusted_cap = MAX_UNTRUSTED_ACTIVATION_TOKENS,
                    "rejecting untrusted xdg_activation_v1 token: pool cap reached"
                );
                return false;
            }
        } else if self.xdg_activation_state.tokens().count() >= MAX_ACTIVATION_TOKENS {
            let evict = if is_trusted_shell {
                self.oldest_token_matching(Self::token_is_untrusted_client)
                    .or_else(|| {
                        self.oldest_token_matching(|d| {
                            d.client_id
                                .as_ref()
                                .is_some_and(|cid| !self.is_client_id_trusted_shell(cid))
                        })
                    })
            } else {
                self.oldest_token_matching(Self::token_is_untrusted_client)
            };
            if let Some(evict) = evict {
                self.xdg_activation_state.remove_token(&evict);
            } else {
                debug!(
                    client_id = ?data.client_id,
                    cap = MAX_ACTIVATION_TOKENS,
                    "rejecting xdg_activation_v1 token: pool saturated with trusted/external tokens"
                );
                return false;
            }
        }

        data.user_data
            .insert_if_missing_threadsafe(|| ActivationTokenVerdict { trusted });
        true
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        // Always consume single-use tokens immediately so replays are impossible.
        self.xdg_activation_state.remove_token(&token);

        if self.core.is_locked() {
            debug!(
                surface_id = ?surface.id(),
                "ignoring xdg_activation_v1 request while session is locked"
            );
            return;
        }

        let Some(&id) = self.surface_to_window.get(&surface.id()) else {
            debug!(
                surface_id = ?surface.id(),
                "ignoring xdg_activation_v1 request for unmanaged surface"
            );
            return;
        };

        // Always thaw a frozen stashed window immediately when targeted by `xdg_activation_v1`.
        if self.stash.thaw_window(id) {
            self.mirror_window_suspend_state(id, StashSuspendState::WaylandSuspended);
        }

        // Close-triggered `"Save changes?"` rescue: if an overview close request was recently sent
        // to this window (or its parent), unstash/exit overview directly onto it even without a
        // user input serial inside the client.
        if self.maybe_rescue_overview_close_activation(id) {
            return;
        }

        let age = token_data.timestamp.elapsed();
        let fresh = age <= MAX_ACTIVATION_TOKEN_AGE;
        let verdict_trusted = token_data
            .user_data
            .get::<ActivationTokenVerdict>()
            .is_some_and(|v| v.trusted);
        let is_external = token_data.client_id.is_none();

        if fresh && (is_external || verdict_trusted) {
            self.unrouted_new_windows.remove(&id);
            if let Some(win) = self.core.window(id).cloned() {
                if win.stashed {
                    let target_workspace = self.core.active_workspace();
                    self.dispatch(Action::UnstashWindow {
                        id,
                        target_workspace,
                    });
                } else {
                    let ws = win.workspace;
                    if ws != self.core.active_workspace() {
                        self.dispatch(Action::SwitchWorkspace(ws));
                    }
                    self.dispatch(Action::FocusWindow { id });
                }
            } else {
                self.dispatch(Action::FocusWindow { id });
            }
        } else {
            let reason = if !fresh {
                "stale-token"
            } else if token_data.serial.is_none() {
                "missing-serial"
            } else {
                "untrusted-or-unfocused-requester"
            };
            debug!(
                window_id = id.0,
                reason,
                age_ms = age.as_millis(),
                client_id = ?token_data.client_id,
                "rejecting xdg_activation_v1 focus steal; marking target window urgent"
            );
            self.dispatch(Action::SetUrgent { id, urgent: true });
        }
    }
}

impl SelectionHandler for KylverState {
    type SelectionUserData = SelectionOrigin;

    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        _seat: Seat<Self>,
    ) {
        self.on_selection_changed(ty, source);
    }

    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        user_data: &Self::SelectionUserData,
    ) {
        if self.core.is_locked() {
            debug!(?ty, %mime_type, "blocked selection send while session is locked");
            return;
        }
        match user_data {
            SelectionOrigin::XWayland(_xwm) => {
                if let (Some(xwm), Some(loop_handle)) =
                    (self.xwm.as_mut(), self.xwayland_loop_handle.as_ref())
                    && let Err(err) = xwm.send_selection(ty, mime_type, fd, loop_handle.clone())
                {
                    debug!(?ty, error = %err, "failed to forward X11 selection to Wayland");
                }
            }
            SelectionOrigin::CompositorPersisted(generation) => {
                self.on_send_persisted_selection(*generation, &mime_type, fd);
            }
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
        seat: Seat<Self>,
    ) {
        if self.core.is_locked() {
            if let Some(pointer) = seat.get_pointer() {
                let serial = SERIAL_COUNTER.next_serial();
                let time_ms = self.elapsed_ms();
                pointer.unset_grab(self, serial, time_ms);
            }
            self.dnd_active = false;
            self.dnd_icon = None;
            self.needs_redraw = true;
            debug!("rejected Wayland DnD grab while session is locked");
            return;
        }
        self.deactivate_pointer_constraint();
        self.dnd_active = true;
        self.dnd_icon = icon.map(|surface| DndIcon {
            surface,
            offset: (0, 0).into(),
        });
        self.sync_dnd_icon_output_membership();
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
        if self.core.is_locked() {
            return;
        }
        // If the pointer hasn't moved since this window mapped, enter the surface under the
        // current cursor so FPS pointer lock activates immediately without requiring a mouse jiggle.
        let currently_focused = pointer
            .current_focus()
            .and_then(|f| f.wl_surface().map(std::borrow::Cow::into_owned))
            .is_some_and(|wl| wl == *surface);

        if !currently_focused
            && !self.has_active_pointer_constraint()
            && let Some((target, origin)) = self.surface_under_pointer()
            && target.wl_surface().is_some_and(|wl| wl.as_ref() == surface)
        {
            let serial = SERIAL_COUNTER.next_serial();
            self.last_pointer_surface_local = Some(self.pointer_location - origin);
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
        if self.core.is_locked() || !location.x.is_finite() || !location.y.is_finite() {
            return;
        }
        let focused = pointer
            .current_focus()
            .and_then(|f| f.wl_surface().map(std::borrow::Cow::into_owned))
            .is_some_and(|wl| wl == *surface);
        if !focused {
            return;
        }
        let active_lock = with_pointer_constraint(surface, pointer, |constraint| {
            matches!(
                constraint.as_deref(),
                Some(PointerConstraint::Locked(_))
                    if constraint.as_ref().is_some_and(|c| c.is_active())
            )
        });
        if active_lock && let Some(bounds) = self.surface_bounds_for_wl(surface) {
            let local_x = location.x.clamp(0.0, (bounds.size.w - 1.0).max(0.0));
            let local_y = location.y.clamp(0.0, (bounds.size.h - 1.0).max(0.0));
            let next = self.clamp_pointer((bounds.loc.x + local_x, bounds.loc.y + local_y).into());
            self.pointer_location = next;
            pointer.set_location(next);
            self.sync_cursor_output_membership();
            self.sync_image_copy_cursors();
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
delegate_xdg_dialog!(KylverState);
delegate_xdg_system_bell!(KylverState);
delegate_foreign_toplevel_list!(KylverState);
delegate_seat!(KylverState);
// `wl_data_device` and `zwp_primary_selection_v1` are delegated in `crate::data_control` so
// `WlDataDevice` and `ZwpPrimarySelectionDeviceV1` can record exact owner & source liveness
// as well as `(ClientId, ObjectId)` selection ownership for stash freeze exemption.
delegate_viewporter!(KylverState);
delegate_single_pixel_buffer!(KylverState);
delegate_fractional_scale!(KylverState);
delegate_xdg_activation!(KylverState);
delegate_cursor_shape!(KylverState);
delegate_relative_pointer!(KylverState);
delegate_pointer_constraints!(KylverState);
delegate_pointer_gestures!(KylverState);
delegate_idle_inhibit!(KylverState);
delegate_presentation!(KylverState);
delegate_content_type!(KylverState);
delegate_xwayland_shell!(KylverState);
delegate_xwayland_keyboard_grab!(KylverState);

delegate_global_dispatch!(KylverState: [
    ZwpTabletManagerV2: ()
] => TabletManagerState);

delegate_dispatch!(KylverState: [
    ZwpTabletV2: TabletUserData
] => TabletManagerState);

delegate_dispatch!(KylverState: [
    ZwpTabletToolV2: TabletToolUserData
] => TabletManagerState);

impl Dispatch<ZwpTabletManagerV2, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpTabletManagerV2,
        request: zwp_tablet_manager_v2::Request,
        data: &(),
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let is_get_seat = matches!(
            request,
            zwp_tablet_manager_v2::Request::GetTabletSeat { .. }
        );
        <TabletManagerState as Dispatch<ZwpTabletManagerV2, (), Self>>::request(
            state, client, resource, request, data, dhandle, data_init,
        );
        if is_get_seat {
            let count = state.tablet_seat_clients.entry(client.id()).or_insert(0);
            *count = count.saturating_add(1);
        }
    }
}

impl Dispatch<ZwpTabletSeatV2, TabletSeatUserData> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpTabletSeatV2,
        request: zwp_tablet_seat_v2::Request,
        data: &TabletSeatUserData,
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        <TabletManagerState as Dispatch<ZwpTabletSeatV2, TabletSeatUserData, Self>>::request(
            state, client, resource, request, data, dhandle, data_init,
        );
    }

    fn destroyed(
        state: &mut Self,
        client_id: ClientId,
        resource: &ZwpTabletSeatV2,
        data: &TabletSeatUserData,
    ) {
        <TabletManagerState as Dispatch<ZwpTabletSeatV2, TabletSeatUserData, Self>>::destroyed(
            state,
            client_id.clone(),
            resource,
            data,
        );
        if let Some(count) = state.tablet_seat_clients.get_mut(&client_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.tablet_seat_clients.remove(&client_id);
            }
        }
    }
}

fn build_input_watcher(store: &InputConfigStore) -> Option<ThemeWatcher> {
    let mut watched_files: Vec<PathBuf> = store.system_paths().to_vec();
    if let Some(user_path) = store.user_path() {
        watched_files.push(user_path.to_path_buf());
    }
    if watched_files.is_empty() {
        return None;
    }
    match ThemeWatcher::new(watched_files, Vec::new()) {
        Ok(watcher) => Some(watcher),
        Err(err) => {
            warn!(error = %err, "failed to initialize input.toml hot-reload watcher");
            None
        }
    }
}

fn queue_tablet_tool_axes<B: InputBackend, E: TabletToolEvent<B>>(
    tool: &TabletToolHandle,
    event: &E,
) {
    if event.pressure_has_changed() {
        tool.pressure(event.pressure());
    }
    if event.distance_has_changed() {
        tool.distance(event.distance());
    }
    if event.tilt_has_changed() {
        tool.tilt(event.tilt());
    }
    if event.rotation_has_changed() {
        tool.rotation(event.rotation());
    }
    if event.slider_has_changed() {
        tool.slider_position(event.slider_position());
    }
    if event.wheel_has_changed() {
        tool.wheel(event.wheel_delta(), event.wheel_delta_discrete());
    }
}

/// Resolves `window_id`'s immediate parent from `raw_parent` while breaking any directed cycle
/// deterministically (dropping the unique outgoing edge from the lowest [`WindowId`] in the
/// cycle) so the resulting modal-parent graph is strictly a DAG.
fn resolve_acyclic_modal_parent(
    window_id: WindowId,
    raw_parent: impl Fn(WindowId) -> Option<WindowId>,
) -> Option<WindowId> {
    let parent_id = raw_parent(window_id)?;
    let mut path = [WindowId(0); MAX_MODAL_CHAIN_DEPTH];
    path[0] = window_id;
    path[1] = parent_id;
    let mut len = 2usize;
    let mut cursor = parent_id;

    while let Some(next) = raw_parent(cursor) {
        if let Some(cycle_start) = path[..len].iter().position(|&seen| seen == next) {
            if cycle_start == 0 {
                let min_in_cycle = path[..len].iter().copied().min();
                if min_in_cycle == Some(window_id) {
                    return None;
                }
            }
            return Some(parent_id);
        }
        if len >= MAX_MODAL_CHAIN_DEPTH {
            return None;
        }
        path[len] = next;
        len += 1;
        cursor = next;
    }

    Some(parent_id)
}

/// Resolves a committed surface's logical size, preferring `xdg_surface::set_window_geometry`
/// when positive, then `wp_viewporter`-adjusted `RendererSurfaceState::surface_size` (or
/// `ViewportCachedState::size` in headless mode), and finally raw buffer dimensions divided by
/// `buffer_scale`.
#[must_use]
pub fn resolve_committed_surface_size(
    surface: &WlSurface,
    track_renderer_buffers: bool,
    fallback_buffer_size: Option<Size>,
) -> Option<Size> {
    let xdg_geo_size = with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry
            .and_then(|geo| {
                (geo.size.w > 0 && geo.size.h > 0).then(|| Size::new(geo.size.w, geo.size.h))
            })
    });
    if xdg_geo_size.is_some() {
        return xdg_geo_size;
    }

    if track_renderer_buffers
        && let Some(surf_size) = with_renderer_surface_state(surface, |rs| rs.surface_size())
            .flatten()
            .filter(|sz| sz.w > 0 && sz.h > 0)
    {
        return Some(Size::new(surf_size.w, surf_size.h));
    }

    let viewport_dst = with_states(surface, |states| {
        states
            .cached_state
            .get::<ViewportCachedState>()
            .current()
            .size()
            .filter(|sz| sz.w > 0 && sz.h > 0)
            .map(|sz| Size::new(sz.w, sz.h))
    });
    viewport_dst.or(fallback_buffer_size)
}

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

pub(crate) fn managed_window_metadata(window: &ManagedWindow) -> (String, String) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::wayland_server::Display;

    #[test]
    fn set_layout_resolves_short_and_full_ids_and_rejects_unknown() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let layouts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let theme_store = ThemeStore::load_from_paths(None, Some(tmp.path().join("theme.toml")));
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-state-set-layout-test".to_owned(),
            Size::new(1280, 720),
            false,
            Some(&layouts_dir),
            None,
            None,
            theme_store,
        )
        .expect("init KylverState");

        // Full ID (case-insensitive / trimmed)
        let res = state
            .set_layout("  kylver.dwindle  ")
            .expect("set full dwindle id");
        assert_eq!(res, "kylver.dwindle");
        assert_eq!(state.core.active_layout_id(), "kylver.dwindle");

        // Direct switch back via short name ("master")
        let res = state.set_layout("master").expect("set short master id");
        assert_eq!(res, "kylver.master");
        assert_eq!(state.core.active_layout_id(), "kylver.master");

        // Short name ("scroll") with uppercase to verify case-insensitive matching
        let res = state.set_layout("SCROLL").expect("set short scroll id");
        assert_eq!(res, "kylver.scroll");
        assert_eq!(state.core.active_layout_id(), "kylver.scroll");

        // Setting the already-active layout succeeds without changing layout or dirtying redraw
        state.needs_redraw = false;
        let res = state
            .set_layout("kylver.scroll")
            .expect("re-set already active scroll id");
        assert_eq!(res, "kylver.scroll");
        assert_eq!(state.core.active_layout_id(), "kylver.scroll");
        assert!(!state.needs_redraw);

        // Unknown and empty IDs return Err and leave active layout untouched
        let err = state
            .set_layout("nonexistent")
            .expect_err("reject unknown layout");
        assert!(err.contains("nonexistent"));
        assert_eq!(state.core.active_layout_id(), "kylver.scroll");

        let empty_err = state.set_layout("   ").expect_err("reject empty layout");
        assert!(empty_err.contains("not registered"));
        assert_eq!(state.core.active_layout_id(), "kylver.scroll");
    }

    #[test]
    fn workspace_layouts_persist_across_restart_and_hotkey_does_not_cycle() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let theme_path = tmp.path().join("theme.toml");
        let layouts_toml = tmp.path().join("layouts.toml");
        let layouts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");

        // Session 1: verify SwitchWorkspace(1) does not cycle layout, CycleWorkspaceLayout &
        // set_layout persist per-workspace selections to `layouts.toml`.
        {
            let display: Display<KylverState> = Display::new().expect("display 1");
            let theme_store = ThemeStore::load_from_paths(None, Some(theme_path.clone()));
            let mut state = KylverState::new_with_theme_store(
                display.handle(),
                "kylver-persist-layouts-1".to_owned(),
                Size::new(1280, 720),
                false,
                Some(&layouts_dir),
                None,
                None,
                theme_store,
            )
            .expect("init state 1");

            assert_eq!(state.core.active_workspace(), 1);
            assert_eq!(state.core.active_layout_id(), "kylver.master");

            // Repeating Mod+1 (`SwitchWorkspace(1)`) must NOT cycle layout or create layouts.toml.
            state.dispatch(Action::SwitchWorkspace(1));
            assert_eq!(state.core.active_layout_id(), "kylver.master");
            assert!(!layouts_toml.exists());

            // Clicking the workspace bar icon (`CycleWorkspaceLayout`) advances ws 1 -> dwindle
            // and persists `layouts.toml`.
            state.dispatch(Action::CycleWorkspaceLayout);
            assert_eq!(state.core.active_layout_id(), "kylver.dwindle");
            assert!(layouts_toml.is_file());

            // Switch to ws 2 and pick floating -> both ws 1 and ws 2 are persisted.
            state.dispatch(Action::SwitchWorkspace(2));
            let _ = state.set_layout("floating").expect("set ws2 floating");
            assert_eq!(state.core.workspace_layout_id(1), "kylver.dwindle");
            assert_eq!(state.core.workspace_layout_id(2), "kylver.floating");

            let saved = WorkspaceLayoutConfig::load_from_path(&layouts_toml).expect("load saved");
            assert_eq!(
                saved.workspaces.get(&1).map(String::as_str),
                Some("kylver.dwindle")
            );
            assert_eq!(
                saved.workspaces.get(&2).map(String::as_str),
                Some("kylver.floating")
            );
        }

        // Session 2: fresh compositor restores both persisted workspace layouts on startup,
        // and live-reloads external edits to `layouts.toml`.
        {
            let display: Display<KylverState> = Display::new().expect("display 2");
            let theme_store = ThemeStore::load_from_paths(None, Some(theme_path.clone()));
            let mut state = KylverState::new_with_theme_store(
                display.handle(),
                "kylver-persist-layouts-2".to_owned(),
                Size::new(1280, 720),
                false,
                Some(&layouts_dir),
                None,
                None,
                theme_store,
            )
            .expect("init state 2");

            assert_eq!(state.core.active_workspace(), 1);
            assert_eq!(state.core.active_layout_id(), "kylver.dwindle");
            assert_eq!(state.core.workspace_layout_id(2), "kylver.floating");

            // External edit to layouts.toml updates live state via reload_workspace_layouts().
            std::fs::write(
                &layouts_toml,
                "[workspaces]\n1 = \"scroll\"\n3 = \"floating\"\n",
            )
            .expect("write external layouts.toml");
            state.reload_workspace_layouts();
            assert_eq!(state.core.workspace_layout_id(1), "kylver.scroll");
            assert_eq!(state.core.workspace_layout_id(2), "kylver.master");
            assert_eq!(state.core.workspace_layout_id(3), "kylver.floating");
        }

        // Session 3: explicit `--layout` CLI/test override takes precedence on workspace 1 while
        // still restoring other persisted workspaces.
        {
            let display: Display<KylverState> = Display::new().expect("display 3");
            let theme_store = ThemeStore::load_from_paths(None, Some(theme_path));
            let state = KylverState::new_with_theme_store(
                display.handle(),
                "kylver-persist-layouts-3".to_owned(),
                Size::new(1280, 720),
                false,
                Some(&layouts_dir),
                None,
                Some("kylver.master"),
                theme_store,
            )
            .expect("init state 3");

            assert_eq!(state.core.workspace_layout_id(1), "kylver.master");
            assert_eq!(state.core.workspace_layout_id(3), "kylver.floating");
        }
    }

    #[test]
    fn overview_key_outcome_covers_command_chords_and_filter_typing() {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-overview-keymap-unit".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let w1 = state.core.allocate_window_id();
        let w2 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w1 });
        state.dispatch(Action::WindowMetadataChanged {
            id: w1,
            app_id: "org.mozilla.firefox".to_owned(),
            title: "Firefox".to_owned(),
        });
        state.dispatch(Action::WindowAdded { id: w2 });
        state.dispatch(Action::WindowMetadataChanged {
            id: w2,
            app_id: "code-oss".to_owned(),
            title: "Code".to_owned(),
        });
        state.dispatch(Action::OpenOverview);
        assert_eq!(state.core.overview().selected, Some(w2));

        let none = KeyModifiers::default();
        let ctrl = KeyModifiers {
            ctrl: true,
            ..KeyModifiers::default()
        };
        let mod_key = KeyModifiers {
            mod_key: true,
            ..KeyModifiers::default()
        };

        // Mod+W and Delete close the currently selected window.
        assert!(matches!(
            state.overview_key_outcome("w", mod_key, None),
            OverviewKeyOutcome::CloseWindow(id) if id == w2
        ));
        assert!(matches!(
            state.overview_key_outcome("Delete", none, None),
            OverviewKeyOutcome::CloseWindow(id) if id == w2
        ));
        // NumLock-OFF KP_Delete closes selected window; NumLock-ON KP_Decimal / printable '.'
        // appends '.' to the filter query instead of closing.
        assert!(matches!(
            state.overview_key_outcome("KP_Delete", none, None),
            OverviewKeyOutcome::CloseWindow(id) if id == w2
        ));
        assert!(matches!(
            state.overview_key_outcome("KP_Decimal", none, Some('.')),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewFilterAppend(".".to_owned())]
        ));
        assert!(matches!(
            state.overview_key_outcome("KP_Delete", none, Some('.')),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewFilterAppend(".".to_owned())]
        ));

        // Space is swallowed when filter_query is empty; printable 'w' appends instead of closing.
        assert!(matches!(
            state.overview_key_outcome("space", none, Some(' ')),
            OverviewKeyOutcome::Swallow
        ));
        assert!(matches!(
            state.overview_key_outcome("w", none, Some('w')),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewFilterAppend("w".to_owned())]
        ));

        // Ctrl+W / Ctrl+BackSpace pop word; Ctrl+U clears; BackSpace pops single char.
        assert!(matches!(
            state.overview_key_outcome("w", ctrl, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewFilterPopWord]
        ));
        assert!(matches!(
            state.overview_key_outcome("BackSpace", ctrl, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewFilterPopWord]
        ));
        assert!(matches!(
            state.overview_key_outcome("BackSpace", none, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewFilterPop]
        ));
        assert!(matches!(
            state.overview_key_outcome("u", ctrl, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewFilterClear]
        ));

        // 2D arrows, Ctrl+H/J/K/L, Ctrl+P/N, Mod+PageUp/PageDown/U/I, Home/End, Tab/Shift+Tab,
        // Mod+1..9, and Ctrl+1..9.
        assert!(matches!(
            state.overview_key_outcome("Left", none, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewMoveSelection(OverviewDirection::Left)]
        ));
        assert!(matches!(
            state.overview_key_outcome("Right", none, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewMoveSelection(OverviewDirection::Right)]
        ));
        assert!(matches!(
            state.overview_key_outcome("Up", none, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewMoveSelection(OverviewDirection::Up)]
        ));
        assert!(matches!(
            state.overview_key_outcome("Down", none, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewMoveSelection(OverviewDirection::Down)]
        ));
        assert!(matches!(
            state.overview_key_outcome("h", ctrl, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewMoveSelection(OverviewDirection::Left)]
        ));
        assert!(matches!(
            state.overview_key_outcome("p", ctrl, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewSelectDelta(-1)]
        ));
        assert!(matches!(
            state.overview_key_outcome("l", ctrl, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewMoveSelection(OverviewDirection::Right)]
        ));
        assert!(matches!(
            state.overview_key_outcome("n", ctrl, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewSelectDelta(1)]
        ));
        assert!(matches!(
            state.overview_key_outcome("k", ctrl, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewMoveSelection(OverviewDirection::Up)]
        ));
        assert!(matches!(
            state.overview_key_outcome("j", ctrl, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewMoveSelection(OverviewDirection::Down)]
        ));
        for up_key in ["Page_Up", "Prior", "u"] {
            assert!(matches!(
                state.overview_key_outcome(up_key, mod_key, None),
                OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewJumpSection(-1)]
            ));
        }
        for down_key in ["Page_Down", "Next", "i"] {
            assert!(matches!(
                state.overview_key_outcome(down_key, mod_key, None),
                OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewJumpSection(1)]
            ));
        }
        assert!(matches!(
            state.overview_key_outcome("Page_Up", none, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewJumpSection(-1)]
        ));
        assert!(matches!(
            state.overview_key_outcome("Page_Down", none, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewJumpSection(1)]
        ));
        assert!(matches!(
            state.overview_key_outcome("Home", none, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewSelectItem(OverviewItemId::Window(w1))]
        ));
        assert!(matches!(
            state.overview_key_outcome("End", none, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewSelectItem(OverviewItemId::Window(w2))]
        ));
        assert!(matches!(
            state.overview_key_outcome("Tab", none, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewSelectDelta(1)]
        ));
        assert!(matches!(
            state.overview_key_outcome("ISO_Left_Tab", none, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewSelectDelta(-1)]
        ));
        assert!(matches!(
            state.overview_key_outcome("3", mod_key, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::SwitchWorkspace(3)]
        ));
        assert!(matches!(
            state.overview_key_outcome("2", ctrl, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewSelectIndex(1)]
        ));

        let shift = KeyModifiers {
            shift: true,
            ..KeyModifiers::default()
        };
        assert!(matches!(
            state.overview_key_outcome("Tab", shift, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewSelectDelta(-1)]
        ));

        // Mod+O cancels overview; Mod+S toggles stash on selected card;
        // Return confirms in place while Shift+Return pulls into current workspace.
        assert!(matches!(
            state.overview_key_outcome("o", mod_key, None),
            OverviewKeyOutcome::Actions(ref a)
                if a == &[Action::CloseOverview { mode: CloseOverviewMode::Cancel }]
        ));
        assert!(matches!(
            state.overview_key_outcome("s", mod_key, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::ToggleStashSelectedInOverview]
        ));
        assert!(matches!(
            state.overview_key_outcome("Return", none, None),
            OverviewKeyOutcome::Actions(ref a)
                if a == &[Action::CloseOverview { mode: CloseOverviewMode::Confirm }]
        ));
        assert!(matches!(
            state.overview_key_outcome("Return", shift, None),
            OverviewKeyOutcome::Actions(ref a)
                if a == &[Action::CloseOverview { mode: CloseOverviewMode::PullToCurrent }]
        ));
        assert!(matches!(
            state.overview_key_outcome("KP_Enter", shift, None),
            OverviewKeyOutcome::Actions(ref a)
                if a == &[Action::CloseOverview { mode: CloseOverviewMode::PullToCurrent }]
        ));

        // While filtering (even with matches), Delete / KP_Delete are swallowed so reflex
        // text-editing taps never close a window, whereas Mod+W still closes anytime.
        state.dispatch(Action::OverviewSetFilter("code".to_owned()));
        assert_eq!(state.core.overview().selected, Some(w2));
        assert!(matches!(
            state.overview_key_outcome("Delete", none, None),
            OverviewKeyOutcome::Swallow
        ));
        assert!(matches!(
            state.overview_key_outcome("KP_Delete", none, None),
            OverviewKeyOutcome::Swallow
        ));
        assert!(matches!(
            state.overview_key_outcome("w", mod_key, None),
            OverviewKeyOutcome::CloseWindow(id) if id == w2
        ));

        // Ghost app items: Return/Shift+Return/Home/End operate on `filtered_items` /
        // `selected_item` even when `selected` (window-only) is None, while Mod+W/Delete swallow.
        state.dispatch(Action::SyncAppCatalog(vec![kylver_core::AppCatalogEntry {
            desktop_id: "org.gimp.GIMP".to_owned(),
            name: "GIMP".to_owned(),
            exec_basename: "gimp".to_owned(),
            ..kylver_core::AppCatalogEntry::default()
        }]));
        state.dispatch(Action::OverviewSetFilter("gimp".to_owned()));
        assert_eq!(
            state.core.overview().selected_item,
            Some(OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()))
        );
        assert_eq!(state.core.overview().selected, None);
        assert!(matches!(
            state.overview_key_outcome("Return", none, None),
            OverviewKeyOutcome::Actions(ref a)
                if a == &[Action::CloseOverview { mode: CloseOverviewMode::Confirm }]
        ));
        assert!(matches!(
            state.overview_key_outcome("Return", shift, None),
            OverviewKeyOutcome::Actions(ref a)
                if a == &[Action::CloseOverview { mode: CloseOverviewMode::PullToCurrent }]
        ));
        assert!(matches!(
            state.overview_key_outcome("Home", none, None),
            OverviewKeyOutcome::Actions(ref a)
                if a == &[Action::OverviewSelectItem(OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()))]
        ));
        assert!(matches!(
            state.overview_key_outcome("End", none, None),
            OverviewKeyOutcome::Actions(ref a)
                if a == &[Action::OverviewSelectItem(OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()))]
        ));
        assert!(matches!(
            state.overview_key_outcome("w", mod_key, None),
            OverviewKeyOutcome::Swallow
        ));
        assert!(matches!(
            state.overview_key_outcome("Delete", none, None),
            OverviewKeyOutcome::Swallow
        ));

        // Non-empty filter with 0 matches: Space appends ' ', Escape clears filter first.
        state.dispatch(Action::OverviewSetFilter("zzznomatch".to_owned()));
        assert!(state.core.overview().items.is_empty());
        assert_eq!(state.core.overview().selected, None);
        assert!(matches!(
            state.overview_key_outcome("space", none, Some(' ')),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewFilterAppend(" ".to_owned())]
        ));
        assert!(matches!(
            state.overview_key_outcome("Escape", none, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewFilterClear]
        ));
        // On 0 matches: Return, End, Mod+W, Delete are all swallowed safely.
        assert!(matches!(
            state.overview_key_outcome("Return", none, None),
            OverviewKeyOutcome::Swallow
        ));
        assert!(matches!(
            state.overview_key_outcome("KP_Enter", none, None),
            OverviewKeyOutcome::Swallow
        ));
        assert!(matches!(
            state.overview_key_outcome("End", none, None),
            OverviewKeyOutcome::Swallow
        ));
        assert!(matches!(
            state.overview_key_outcome("w", mod_key, None),
            OverviewKeyOutcome::Swallow
        ));
        assert!(matches!(
            state.overview_key_outcome("Delete", none, None),
            OverviewKeyOutcome::Swallow
        ));

        // Phase 1 host stash/resume stub mirrors WaylandSuspended on stash and Active on unstash.
        state.dispatch(Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        });
        assert_eq!(state.core.focused_window(), Some(w2));
        state.dispatch(Action::StashFocused);
        assert!(state.core.is_window_stashed(w2));
        assert_eq!(
            state.core.window(w2).expect("w2").stash_suspend_state,
            StashSuspendState::WaylandSuspended
        );
        assert!(state.core.window(w2).expect("w2").configured_suspended);

        // `focus_window` must reject stashed windows without switching workspaces!
        state.dispatch(Action::SwitchWorkspace(2));
        assert_eq!(state.core.active_workspace(), 2);
        assert!(
            !state.focus_window(w2),
            "focus_window must return false for a stashed window"
        );
        assert_eq!(
            state.core.active_workspace(),
            2,
            "focus_window on a stashed window must not spuriously switch workspaces"
        );
        state.dispatch(Action::SwitchWorkspace(1));

        state.dispatch(Action::UnstashWindow {
            id: w2,
            target_workspace: 1,
        });
        assert!(!state.core.is_window_stashed(w2));
        assert_eq!(
            state.core.window(w2).expect("w2").stash_suspend_state,
            StashSuspendState::Active
        );
        assert!(!state.core.window(w2).expect("w2").configured_suspended);
    }

    #[test]
    fn overview_pointer_scroll_hit_testing_shift_click_and_backdrop_cancel() {
        const BTN_LEFT: u32 = 0x110;

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-overview-pointer-v2-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        state.dispatch(Action::SetTopInset(32));

        // Create windows across WS 1 and WS 2 so overview has multiple sections & vertical scroll.
        let mut ws1_wins = Vec::new();
        for i in 0..4 {
            let id = state.core.allocate_window_id();
            state.dispatch(Action::WindowAdded { id });
            state.dispatch(Action::WindowMetadataChanged {
                id,
                app_id: "foot".to_owned(),
                title: format!("Term {i}"),
            });
            ws1_wins.push(id);
        }
        state.dispatch(Action::SwitchWorkspace(2));
        let mut ws2_wins = Vec::new();
        for i in 0..4 {
            let id = state.core.allocate_window_id();
            state.dispatch(Action::WindowAdded { id });
            state.dispatch(Action::WindowMetadataChanged {
                id,
                app_id: "firefox".to_owned(),
                title: format!("Browser {i}"),
            });
            ws2_wins.push(id);
        }
        state.dispatch(Action::SwitchWorkspace(1));
        state.dispatch(Action::OpenOverview);
        let _ = state
            .reconciler
            .reconcile_with_animations(&state.core, 0.016, false);

        // 1. Unfiltered mouse wheel scroll moves `camera_y` vertically (not `camera_x`).
        let cam_y_before = state.core.overview().camera_y;
        let cam_x_before = state.core.overview().camera_x;
        state.handle_overview_scroll_axis(0.0, 120.0);
        assert_eq!(state.core.overview().camera_x, cam_x_before);
        assert!(
            state.core.overview().camera_y > cam_y_before,
            "unfiltered vertical wheel must scroll overview vertically"
        );
        let _ = state
            .reconciler
            .reconcile_with_animations(&state.core, 0.016, false);

        // 2. Scrolled hit-testing hits square `cell_rect` and aligned `label_rect`, and rejects
        //    points above the top viewport clip (`top_inset`).
        let (sx, sy) = state.reconciler.overview_scroll_offset();
        let target_win = ws2_wins[0];
        let target_card = state
            .core
            .overview()
            .cards
            .iter()
            .find(|c| c.window_id() == Some(target_win))
            .expect("ws2 card present")
            .clone();
        let cell_cx = target_card.cell_rect.x - sx + target_card.cell_rect.width * 0.5;
        let cell_cy = target_card.cell_rect.y - sy + target_card.cell_rect.height * 0.5;
        let label_cx = target_card.label_rect.x - sx + target_card.label_rect.width * 0.5;
        let label_cy = target_card.label_rect.y - sy + target_card.label_rect.height * 0.5;
        assert_eq!(
            state.overview_item_at(cell_cx, cell_cy),
            Some(OverviewItemId::Window(target_win))
        );
        assert_eq!(
            state.overview_item_at(label_cx, label_cy),
            Some(OverviewItemId::Window(target_win))
        );
        assert_eq!(
            state.overview_item_at(cell_cx, 10.0),
            None,
            "pointer over top status bar clip band must not hit scrolled overview cards"
        );

        // 3. Pointer hover updates `overview.hovered_item`.
        state.handle_overview_pointer_motion(
            Point::from((f64::from(cell_cx), f64::from(cell_cy))),
            Point::from((0.0, 0.0)),
            100,
        );
        assert_eq!(
            state.core.overview().hovered_item,
            Some(OverviewItemId::Window(target_win))
        );

        // 4. Filtered mouse wheel scroll pans `camera_x` horizontally (not `camera_y`).
        state.dispatch(Action::OverviewSetFilter("e".to_owned()));
        let _ = state
            .reconciler
            .reconcile_with_animations(&state.core, 0.016, false);
        let f_cam_x_before = state.core.overview().camera_x;
        let f_cam_y_before = state.core.overview().camera_y;
        state.handle_overview_scroll_axis(0.0, 30.0);
        assert_eq!(state.core.overview().camera_y, f_cam_y_before);
        assert!(
            state.core.overview().camera_x > f_cam_x_before,
            "filtered wheel must pan centered single row horizontally"
        );
        state.dispatch(Action::OverviewFilterClear);
        state.dispatch(Action::OverviewJumpSection(1));
        let _ = state
            .reconciler
            .reconcile_with_animations(&state.core, 0.016, false);

        // 5. Shift+Left-Click pulls `ws2_wins[0]` from WS 2 into origin WS 1 and closes overview.
        let (sx2, sy2) = state.reconciler.overview_scroll_offset();
        let pull_card = state
            .core
            .overview()
            .cards
            .iter()
            .find(|c| c.window_id() == Some(target_win))
            .expect("ws2 card after jump")
            .clone();
        let pull_x = pull_card.cell_rect.x - sx2 + pull_card.cell_rect.width * 0.5;
        let pull_y = pull_card.cell_rect.y - sy2 + pull_card.cell_rect.height * 0.5;
        state.pointer_location = Point::from((f64::from(pull_x), f64::from(pull_y)));
        state.modifiers.shift = true;
        state.apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 200);
        state.modifiers.shift = false;
        assert!(!state.core.is_overview_active());
        assert_eq!(state.core.active_workspace(), 1);
        assert_eq!(
            state.core.window(target_win).expect("pulled win").workspace,
            1
        );
        assert_eq!(state.core.focused_window(), Some(target_win));

        // 6. Re-open overview and left-click empty backdrop -> cancels back to origin.
        state.dispatch(Action::OpenOverview);
        let _ = state
            .reconciler
            .reconcile_with_animations(&state.core, 0.016, false);
        state.pointer_location = Point::from((4.0, 40.0));
        state.apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 300);
        assert!(!state.core.is_overview_active());
        assert_eq!(state.core.active_workspace(), 1);
        assert_eq!(state.core.focused_window(), Some(target_win));
    }

    #[test]
    fn overview_item_at_rejects_points_outside_focused_output_on_adjacent_monitors() {
        use kylver_core::OutputCoreState;

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-overview-bounds-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        // Add an adjacent monitor to the right (x = 1280..2560) and one below (y = 720..1440).
        state.dispatch(Action::OutputAdded(OutputCoreState {
            id: OutputId(2),
            name: "DP-RIGHT".to_owned(),
            logical_rect: Rect::new(1280.0, 0.0, 1280.0, 720.0),
            scale_120: 120,
            transform: 0,
            insets: OutputInsets::default(),
            active_workspace: 2,
            prev_workspace: 2,
            mirror_of: None,
            enabled: true,
        }));
        state.dispatch(Action::OutputAdded(OutputCoreState {
            id: OutputId(3),
            name: "DP-BELOW".to_owned(),
            logical_rect: Rect::new(0.0, 720.0, 1280.0, 720.0),
            scale_120: 120,
            transform: 0,
            insets: OutputInsets::default(),
            active_workspace: 3,
            prev_workspace: 3,
            mirror_of: None,
            enabled: true,
        }));
        state.dispatch(Action::FocusOutput {
            id: OutputId::DEFAULT,
        });

        // Populate enough windows on WS 1 (3 rows) that cards overflow vertically below y=720
        // and horizontally beyond x=1280 when filtered.
        for i in 0..12 {
            let id = state.core.allocate_window_id();
            state.dispatch(Action::WindowAdded { id });
            state.dispatch(Action::WindowMetadataChanged {
                id,
                app_id: "foot".to_owned(),
                title: format!("Terminal {i}"),
            });
        }
        state.dispatch(Action::OpenOverview);
        state.dispatch(Action::OverviewSelectIndex(0));
        let _ = state
            .reconciler
            .reconcile_with_animations(&state.core, 0.016, false);

        // Find a card whose scrolled rect extends beyond the focused output's bottom edge (y >= 720).
        let (sx, sy) = state.reconciler.overview_scroll_offset();
        let below_card = state
            .core
            .overview()
            .cards
            .iter()
            .find(|c| c.cell_rect.y - sy + c.cell_rect.height * 0.5 >= 720.0)
            .expect("expected card scrolled past focused output bottom edge");
        let below_x = below_card.cell_rect.x - sx + below_card.cell_rect.width * 0.5;
        let below_y = below_card.cell_rect.y - sy + below_card.cell_rect.height * 0.5;
        assert!(below_y >= 720.0);
        assert_eq!(
            state.overview_item_at(below_x, below_y),
            None,
            "click on monitor below focused output must NOT hit clipped-off overview card"
        );

        // Filter to a single horizontal row overflowing beyond x >= 1280 on the right monitor.
        state.dispatch(Action::OverviewSetFilter("terminal".to_owned()));
        let _ = state
            .reconciler
            .reconcile_with_animations(&state.core, 0.016, false);
        let (fsx, fsy) = state.reconciler.overview_scroll_offset();
        let right_card = state
            .core
            .overview()
            .cards
            .iter()
            .find(|c| c.cell_rect.x - fsx + c.cell_rect.width * 0.5 >= 1280.0)
            .expect("expected filtered card overflowing past focused output right edge");
        let right_x = right_card.cell_rect.x - fsx + right_card.cell_rect.width * 0.5;
        let right_y = right_card.cell_rect.y - fsy + right_card.cell_rect.height * 0.5;
        assert!(right_x >= 1280.0);
        assert_eq!(
            state.overview_item_at(right_x, right_y),
            None,
            "click on monitor right of focused output must NOT hit clipped-off filtered card"
        );
        // Also reject coordinates left of focused output.
        assert_eq!(state.overview_item_at(-10.0, 360.0), None);
    }

    #[test]
    fn numlock_on_keypad_keys_type_into_overview_filter_instead_of_closing() {
        const EV_NUMLOCK: u32 = 69;
        const EV_KP1: u32 = 79;
        const EV_KPDOT: u32 = 83;

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-overview-numlock-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let w1 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w1 });
        state.dispatch(Action::WindowMetadataChanged {
            id: w1,
            app_id: "app.v1".to_owned(),
            title: "Release 1.0".to_owned(),
        });
        state.dispatch(Action::OpenOverview);

        // Turn NumLock ON via XKB keycode, then press KP_1 and KP_Dot (<KPDL>).
        for (idx, ev) in [EV_NUMLOCK, EV_KP1, EV_KPDOT].into_iter().enumerate() {
            let t = 10 + idx as u32 * 10;
            state.handle_key_event(Keycode::new(ev + 8), KeyState::Pressed, t);
            state.handle_key_event(Keycode::new(ev + 8), KeyState::Released, t + 1);
        }
        assert!(state.core.is_overview_active());
        assert_eq!(
            state.core.overview().filter_query,
            "1.",
            "NumLock-ON keypad 1 and decimal must append '1.' to overview filter"
        );
        assert_eq!(state.core.overview().items, vec![w1]);
    }

    #[test]
    fn window_at_visual_does_not_phantom_hit_incoming_window_over_outgoing_region_mid_slide() {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-slide-hit-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        // Place w1 on WS 1 and w2 on WS 2, both occupying the full viewport at rest.
        let w1 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w1 });
        for _ in 0..80 {
            let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }
        state.dispatch(Action::SwitchWorkspace(2));
        let w2 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w2 });
        for _ in 0..100 {
            let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }
        state.dispatch(Action::SwitchWorkspace(1));
        for _ in 0..100 {
            let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }

        // Start slide WS 1 -> WS 2 and step briefly so w1 is still near the top (`y < 0..~500`)
        // while incoming w2 is near the bottom (`y > ~500`).
        state.dispatch(Action::SwitchWorkspace(2));
        assert!(state.reconciler.is_workspace_sliding());
        let _ = state
            .reconciler
            .reconcile_with_animations(&state.core, 0.02, true);

        let w2_desired = state.core.window(w2).expect("w2").desired_pose.rect;
        let w2_visual = state.visual_pose(w2).expect("w2 visual pose").rect;
        assert!(
            w2_visual.y > w2_desired.y + 100.0,
            "w2 must still be sliding up from below ({} vs {})",
            w2_visual.y,
            w2_desired.y
        );

        // Probe a point inside w2's un-offset `desired_pose` (which is currently occupied by
        // outgoing w1 near the top of the screen, strictly above incoming w2's live visual top).
        let probe_x = w2_desired.x + w2_desired.width * 0.5;
        let probe_y = w2_desired.y + 20.0;
        assert!(probe_y < w2_visual.y);
        assert!(
            state.core.window_at(probe_x, probe_y).is_some(),
            "sanity: un-offset core desired_pose contains probe point"
        );
        assert_eq!(
            state.window_at_visual(probe_x, probe_y),
            None,
            "window_at_visual must not fall back to un-offset core.window_at over outgoing region mid-slide"
        );

        // Probing inside incoming w2's live visual bounds still hits w2 accurately.
        let live_y = (w2_visual.y + 20.0).min(700.0);
        assert_eq!(
            state.window_at_visual(probe_x, live_y).map(|(id, _, _)| id),
            Some(w2)
        );
    }

    #[test]
    fn decorations_dirty_skips_idle_and_geometry_ticks_and_tracks_all_mutations_and_overview_scale()
    {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let layouts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-state-deco-dirty-test".to_owned(),
            Size::new(1280, 720),
            false,
            Some(&layouts_dir),
            None,
            None,
            ThemeStore::load_from_paths(None, None),
        )
        .expect("init KylverState");

        let step_16ms = |state: &mut KylverState| -> bool {
            state.last_tick = Instant::now()
                .checked_sub(std::time::Duration::from_millis(16))
                .unwrap_or(state.last_tick);
            state.tick_animations()
        };

        // 1. Starts dirty, clears on first tick, stays clean across idle ticks.
        assert!(state.decorations_dirty);
        assert_eq!(state.decoration_sync_count, 0);
        let _ = step_16ms(&mut state);
        assert!(!state.decorations_dirty);
        assert_eq!(state.decoration_sync_count, 1);

        for _ in 0..5 {
            assert!(!step_16ms(&mut state));
        }
        assert!(!state.decorations_dirty);
        assert_eq!(
            state.decoration_sync_count, 1,
            "idle ticks must not re-sync decorations"
        );

        // 2. Add two windows and settle their spawn scale pop-in.
        let w1 = state.core.allocate_window_id();
        let w2 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w1 });
        state.dispatch(Action::WindowAdded { id: w2 });
        assert!(state.decorations_dirty);

        for _ in 0..180 {
            if !step_16ms(&mut state) {
                break;
            }
        }
        assert!(!state.reconciler.is_animating());
        assert!(!state.reconciler.is_scale_animating());
        assert!(!state.decorations_dirty);
        let count_after_spawn = state.decoration_sync_count;
        for _ in 0..5 {
            assert!(!step_16ms(&mut state));
        }
        assert_eq!(
            state.decoration_sync_count, count_after_spawn,
            "settled windows must not trigger decoration sync on idle ticks"
        );

        // 3. Pure geometry resize springs must sync once (from dispatch), NOT on subsequent
        //    geometry-only spring frames.
        state.dispatch(Action::ResizeFocused { dx: 120.0, dy: 0.0 });
        assert!(state.decorations_dirty);
        assert!(step_16ms(&mut state));
        assert!(!state.decorations_dirty);
        let count_after_resize_first_tick = state.decoration_sync_count;
        assert_eq!(count_after_resize_first_tick, count_after_spawn + 1);
        assert!(state.reconciler.is_animating());
        assert!(!state.reconciler.is_scale_animating());

        let mut extra_geometry_frames = 0_usize;
        for _ in 0..120 {
            let animating = step_16ms(&mut state);
            extra_geometry_frames += 1;
            if !animating {
                break;
            }
        }
        assert!(extra_geometry_frames > 1);
        assert_eq!(
            state.decoration_sync_count, count_after_resize_first_tick,
            "pure geometry springs must not needlessly re-sync decorations"
        );

        // 4. Focus change re-dirties decorations.
        state.dispatch(Action::FocusWindow { id: w1 });
        assert!(state.decorations_dirty);
        let before = state.decoration_sync_count;
        let _ = step_16ms(&mut state);
        assert!(!state.decorations_dirty);
        assert_eq!(state.decoration_sync_count, before + 1);

        // 5. Layout change re-dirties decorations.
        let _ = state.set_layout("dwindle").expect("switch layout");
        assert!(state.decorations_dirty);
        let before = state.decoration_sync_count;
        let _ = step_16ms(&mut state);
        assert!(!state.decorations_dirty);
        assert_eq!(state.decoration_sync_count, before + 1);

        // 6. Theme / roundness / decoration reload re-dirty decorations.
        let _ = state.set_theme_roundness(150);
        assert!(state.decorations_dirty);
        let before = state.decoration_sync_count;
        let _ = step_16ms(&mut state);
        assert!(!state.decorations_dirty);
        assert_eq!(state.decoration_sync_count, before + 1);

        let _ = state.reload_theme();
        assert!(state.decorations_dirty);
        let before = state.decoration_sync_count;
        let _ = step_16ms(&mut state);
        assert!(!state.decorations_dirty);
        assert_eq!(state.decoration_sync_count, before + 1);

        state.reload_decorations();
        assert!(state.decorations_dirty);
        let before = state.decoration_sync_count;
        let _ = step_16ms(&mut state);
        assert!(!state.decorations_dirty);
        assert_eq!(state.decoration_sync_count, before + 1);

        // 7. Window metadata change re-dirties decorations.
        state.dispatch(Action::WindowMetadataChanged {
            id: w1,
            app_id: "com.mitchellh.ghostty".to_owned(),
            title: "Ghostty".to_owned(),
        });
        assert!(state.decorations_dirty);
        let before = state.decoration_sync_count;
        let _ = step_16ms(&mut state);
        assert!(!state.decorations_dirty);
        assert_eq!(state.decoration_sync_count, before + 1);

        // Settle any pending springs before overview transition test.
        for _ in 0..180 {
            if !step_16ms(&mut state) {
                break;
            }
        }

        // 8. Overview zoom-in and zoom-out keep syncing through the EXACT final settling frame,
        //    then stop on subsequent idle ticks.
        state.dispatch(Action::OpenOverview);
        assert!(state.decorations_dirty);
        let mut synced_on_overview_settle = false;
        for _ in 0..240 {
            let scale_was_anim = state.reconciler.is_scale_animating();
            let before = state.decoration_sync_count;
            let _ = step_16ms(&mut state);
            if scale_was_anim && !state.reconciler.is_scale_animating() {
                assert_eq!(
                    state.decoration_sync_count,
                    before + 1,
                    "overview zoom-in settling frame must sync final scale"
                );
                synced_on_overview_settle = true;
                break;
            }
        }
        assert!(synced_on_overview_settle);
        let count_settled_in = state.decoration_sync_count;
        for _ in 0..5 {
            let _ = step_16ms(&mut state);
        }
        assert_eq!(
            state.decoration_sync_count, count_settled_in,
            "settled overview must skip redundant decoration syncs"
        );

        state.dispatch(Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        });
        assert!(state.decorations_dirty);
        let mut synced_on_close_settle = false;
        for _ in 0..240 {
            let scale_was_anim = state.reconciler.is_scale_animating();
            let before = state.decoration_sync_count;
            let _ = step_16ms(&mut state);
            if scale_was_anim && !state.reconciler.is_scale_animating() {
                assert_eq!(
                    state.decoration_sync_count,
                    before + 1,
                    "overview zoom-out settling frame must sync final scale = 1.0"
                );
                assert_eq!(state.reconciler.visual_scale(w1), Some(1.0));
                synced_on_close_settle = true;
                break;
            }
        }
        assert!(synced_on_close_settle);
        let count_settled_out = state.decoration_sync_count;
        for _ in 0..5 {
            let _ = step_16ms(&mut state);
        }
        assert_eq!(state.decoration_sync_count, count_settled_out);
    }

    #[test]
    fn pointer_motion_hover_focus_respects_policy_hover_focusable_and_workspace_slide() {
        use std::os::unix::net::UnixStream;
        use wayland_client::{
            Connection, Dispatch, QueueHandle,
            protocol::{wl_compositor, wl_registry, wl_surface},
        };
        use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

        #[derive(Default)]
        struct HoverTestClient {
            compositor: Option<wl_compositor::WlCompositor>,
            wm_base: Option<xdg_wm_base::XdgWmBase>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for HoverTestClient {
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
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<wl_compositor::WlCompositor, ()> for HoverTestClient {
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
        impl Dispatch<wl_surface::WlSurface, ()> for HoverTestClient {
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
        impl Dispatch<xdg_wm_base::XdgWmBase, ()> for HoverTestClient {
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
        impl Dispatch<xdg_surface::XdgSurface, ()> for HoverTestClient {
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
        impl Dispatch<xdg_toplevel::XdgToplevel, ()> for HoverTestClient {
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

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let layouts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-hover-focus-unit-test".to_owned(),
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
        let mut queue = conn.new_event_queue::<HoverTestClient>();
        let qh = queue.handle();
        let mut client = HoverTestClient::default();
        let _registry = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<HoverTestClient>,
                    client: &mut HoverTestClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("dispatch server");
                display.flush_clients().expect("flush server");
                if let Some(guard) = queue.prepare_read() {
                    let _ = guard.read();
                }
                queue.dispatch_pending(client).expect("dispatch client");
            }
        };

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let compositor = client.compositor.clone().expect("wl_compositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");

        let s1 = compositor.create_surface(&qh, ());
        let x1 = wm_base.get_xdg_surface(&s1, &qh, ());
        let _t1 = x1.get_toplevel(&qh, ());
        s1.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let s2 = compositor.create_surface(&qh, ());
        let x2 = wm_base.get_xdg_surface(&s2, &qh, ());
        let _t2 = x2.get_toplevel(&qh, ());
        s2.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let mut ids: Vec<WindowId> = state.windows.keys().copied().collect();
        ids.sort();
        assert_eq!(ids.len(), 2);
        let (w1, w2) = (ids[0], ids[1]);

        for _ in 0..100 {
            let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }
        assert_eq!(state.core.focused_window(), Some(w2));
        assert_eq!(state.active_focus_policy(), FocusPolicy::Hover);

        let r1 = state.visual_pose(w1).expect("w1 pose").rect;
        let r2 = state.visual_pose(w2).expect("w2 pose").rect;
        let p1: Point<f64, Logical> = (
            f64::from(r1.x + r1.width * 0.5),
            f64::from(r1.y + r1.height * 0.5),
        )
            .into();
        let p2: Point<f64, Logical> = (
            f64::from(r2.x + r2.width * 0.5),
            f64::from(r2.y + r2.height * 0.5),
        )
            .into();

        // 1. Absolute pointer motion into w1 hover-focuses w1.
        state.apply_pointer_motion(p1, 10);
        assert_eq!(state.core.focused_window(), Some(w1));

        // 2. Relative pointer motion into w2 hover-focuses w2.
        let delta = p2 - state.pointer_location;
        assert!(state.apply_relative_pointer_motion(delta, delta, 20, 20_000));
        assert_eq!(state.core.focused_window(), Some(w2));

        // 3. `kylver.floating` emits `hover_focusable = false` for both regular and pinned
        //    floating windows and lets a focused regular window rise above a pinned floating one.
        let _ = state.set_layout("floating").expect("switch to floating");
        assert_eq!(state.active_focus_policy(), FocusPolicy::Click);
        state.dispatch(Action::ToggleFloating { id: w2 });
        for _ in 0..100 {
            let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }
        assert!(
            !state
                .core
                .window(w1)
                .expect("w1")
                .desired_pose
                .hover_focusable
                && !state
                    .core
                    .window(w2)
                    .expect("w2")
                    .desired_pose
                    .hover_focusable,
            "kylver.floating must emit hover_focusable = false for all windows including pinned floating"
        );
        let f_r1 = state.visual_pose(w1).expect("w1 floating pose").rect;
        state.apply_pointer_motion(
            (
                f64::from(f_r1.x + f_r1.width * 0.5),
                f64::from(f_r1.y + f_r1.height * 0.5),
            )
                .into(),
            30,
        );
        assert_eq!(
            state.core.focused_window(),
            Some(w2),
            "floating layout must not hover-focus another window"
        );
        // Focusing regular w1 raises it above pinned floating w2, and hovering w2 must not steal
        // focus back.
        state.dispatch(Action::FocusWindow { id: w1 });
        for _ in 0..100 {
            let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }
        assert!(
            state.core.window(w1).expect("w1").desired_pose.z_index
                > state.core.window(w2).expect("w2").desired_pose.z_index,
            "pinned floating w2 must not override z-index in floating mode"
        );
        let f_r2 = state.visual_pose(w2).expect("w2 floating pose").rect;
        state.apply_pointer_motion(
            (
                f64::from(f_r2.x + f_r2.width * 0.5),
                f64::from(f_r2.y + f_r2.height * 0.5),
            )
                .into(),
            35,
        );
        assert_eq!(
            state.core.focused_window(),
            Some(w1),
            "hovering a pinned floating window in floating mode must not steal focus"
        );
        // Restore w2 to non-floating before proceeding to scroll test below.
        state.dispatch(Action::ToggleFloating { id: w2 });

        // 4. `hover_focusable = false` on a peeking edge column in `kylver.scroll` must block
        //    hover focus even though `surface_under_pointer_with_window` hits the surface.
        let _ = state.set_layout("scroll").expect("switch to scroll");
        assert_eq!(state.active_focus_policy(), FocusPolicy::Hover);
        state.dispatch(Action::FocusWindow { id: w2 });
        state.dispatch(Action::LayoutCommand {
            command: "switch_preset_column_width".to_owned(),
            args: std::collections::BTreeMap::new(),
        });
        for _ in 0..120 {
            let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }
        let w1_scroll = state.core.window(w1).expect("w1 scroll");
        assert!(
            !w1_scroll.desired_pose.hover_focusable,
            "widened column 2 must leave peeking column 1 with hover_focusable = false"
        );
        let w1_vis = state.visual_pose(w1).expect("w1 scroll vis").rect;
        let peek_x = f64::from(((w1_vis.x + w1_vis.width) * 0.5).clamp(8.0, 40.0));
        let peek_y = f64::from(w1_vis.y + w1_vis.height * 0.5);
        state.apply_pointer_motion((peek_x, peek_y).into(), 40);
        assert_eq!(
            state
                .surface_under_pointer_with_window()
                .and_then(|(_, _, id)| id),
            Some(w1),
            "pointer must hit peeking w1 surface"
        );
        assert_eq!(
            state.core.focused_window(),
            Some(w2),
            "hover_focusable = false must prevent hover-focusing peeking column w1"
        );

        // 5. Mid-workspace-slide hit-testing must never phantom-hit an incoming WS 2 window over
        //    the outgoing WS 1 region.
        let _ = state.set_layout("master").expect("switch back to master");
        state.dispatch(Action::SwitchWorkspace(2));
        let s3 = compositor.create_surface(&qh, ());
        let x3 = wm_base.get_xdg_surface(&s3, &qh, ());
        let _t3 = x3.get_toplevel(&qh, ());
        s3.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let w3 = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != w1 && id != w2)
            .expect("w3 on WS 2");
        for _ in 0..100 {
            let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }
        state.dispatch(Action::SwitchWorkspace(1));
        for _ in 0..100 {
            let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }

        // Start slide WS 1 -> WS 2 and step briefly so incoming w3 is still near the bottom.
        state.dispatch(Action::SwitchWorkspace(2));
        assert!(state.reconciler.is_workspace_sliding());
        let _ = state
            .reconciler
            .reconcile_with_animations(&state.core, 0.02, true);
        let w3_desired = state.core.window(w3).expect("w3").desired_pose.rect;
        let w3_visual = state.visual_pose(w3).expect("w3 visual").rect;
        assert!(w3_visual.y > w3_desired.y + 100.0);

        let probe_x = f64::from(w3_desired.x + w3_desired.width * 0.5);
        let outgoing_y = f64::from(w3_desired.y + 20.0);
        state.apply_pointer_motion((probe_x, outgoing_y).into(), 50);
        assert_eq!(
            state
                .surface_under_pointer_with_window()
                .and_then(|(_, _, id)| id),
            None,
            "surface_under_pointer_with_window must not phantom-hit incoming w3 over outgoing WS 1 region mid-slide"
        );

        let incoming_y = f64::from((w3_visual.y + 20.0).min(700.0));
        state.apply_pointer_motion((probe_x, incoming_y).into(), 60);
        assert_eq!(
            state
                .surface_under_pointer_with_window()
                .and_then(|(_, _, id)| id),
            Some(w3),
            "pointer inside incoming w3 live visual bounds must hit w3"
        );
    }

    #[test]
    fn dispatch_trims_tab_badge_cache_refreshes_while_preserving_overview_badges() {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let layouts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-tab-badge-trim-test".to_owned(),
            Size::new(1280, 720),
            false,
            Some(&layouts_dir),
            None,
            Some("kylver.scroll"),
            ThemeStore::load_from_paths(None, None),
        )
        .expect("init KylverState with kylver.scroll");

        let w1 = state.core.allocate_window_id();
        let w2 = state.core.allocate_window_id();
        let w3 = state.core.allocate_window_id();

        // Each non-skipped action refreshes `tab_badge_cache` exactly ONCE (not twice!).
        let before = state.tab_badge_refresh_count;
        state.dispatch(Action::WindowAdded { id: w1 });
        assert_eq!(state.tab_badge_refresh_count, before + 1);
        state.dispatch(Action::WindowAdded { id: w2 });
        assert_eq!(state.tab_badge_refresh_count, before + 2);
        state.dispatch(Action::WindowAdded { id: w3 });
        assert_eq!(state.tab_badge_refresh_count, before + 3);

        // Combine w1 and w2 into a tabbed column.
        state.dispatch(Action::FocusWindow { id: w2 });
        let before_tab_ops = state.tab_badge_refresh_count;
        state.dispatch(Action::LayoutCommand {
            command: "consume_or_expel_left".to_owned(),
            args: std::collections::BTreeMap::new(),
        });
        assert_eq!(state.tab_badge_refresh_count, before_tab_ops + 1);
        state.dispatch(Action::LayoutCommand {
            command: "toggle_column_tabbed_display".to_owned(),
            args: std::collections::BTreeMap::new(),
        });
        assert_eq!(state.tab_badge_refresh_count, before_tab_ops + 2);

        // High-frequency / focus-only actions MUST skip `refresh_tab_badge_cache()` completely.
        let count_before_skips = state.tab_badge_refresh_count;
        state.dispatch(Action::FocusWindow { id: w3 });
        state.dispatch(Action::FocusWindow { id: w1 });
        state.dispatch(Action::UpdateGrab {
            pointer: (100.0, 100.0),
        });
        state.dispatch(Action::WindowCommittedSize {
            id: w1,
            size: Size::new(640, 700),
        });
        state.dispatch(Action::LayoutGesture {
            phase: GesturePhase::Update,
            fingers: 3,
            dx: 12.0,
            dy: 0.0,
            vx: 50.0,
            vy: 0.0,
        });
        assert_eq!(
            state.tab_badge_refresh_count, count_before_skips,
            "focus-only and high-frequency actions must not scan tab badges"
        );

        // Entering overview snapshots `tab_badge_cache` exactly ONCE and keeps badges accurate!
        state.dispatch(Action::OpenOverview);
        assert_eq!(
            state.tab_badge_refresh_count,
            count_before_skips + 1,
            "entering overview must snapshot tab badges once before stripping tab_strip"
        );
        assert_eq!(
            state.overview_badge_for_window(w1).as_deref(),
            Some("Tab 1/2")
        );
        assert_eq!(
            state.overview_badge_for_window(w2).as_deref(),
            Some("Tab 2/2")
        );
        assert_eq!(state.overview_badge_for_window(w3), None);

        // Overview hover/pan/filter actions also skip `refresh_tab_badge_cache()`.
        let count_in_overview = state.tab_badge_refresh_count;
        state.dispatch(Action::OverviewHoverWindow(Some(w1)));
        state.dispatch(Action::OverviewPanCamera(24.0));
        state.dispatch(Action::OverviewFilterAppend("a".to_owned()));
        state.dispatch(Action::OverviewFilterPop);
        state.dispatch(Action::OverviewFilterPopWord);
        state.dispatch(Action::OverviewFilterClear);
        state.dispatch(Action::OverviewSetFilter("test".to_owned()));
        assert_eq!(state.tab_badge_refresh_count, count_in_overview);
    }

    #[test]
    fn pointer_axis_wheel_emits_axis_value120_and_relative_direction_to_wayland_clients() {
        use rustix::fs::{MemfdFlags, memfd_create};
        use smithay::backend::input::{
            AxisRelativeDirection, Device, DeviceCapability, UnusedEvent,
        };
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;
        use wayland_client::{
            Connection, Dispatch, QueueHandle, WEnum,
            protocol::{
                wl_buffer::{self, WlBuffer},
                wl_compositor::{self, WlCompositor},
                wl_pointer::{self, WlPointer},
                wl_registry::{self, WlRegistry},
                wl_seat::{self, WlSeat},
                wl_shm::{self, Format as ShmFormat, WlShm},
                wl_shm_pool::{self, WlShmPool},
                wl_surface::{self, WlSurface},
            },
        };
        use wayland_protocols::xdg::shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        };

        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        struct WheelDevice;
        impl Device for WheelDevice {
            fn id(&self) -> String {
                "wheel-test".to_owned()
            }
            fn name(&self) -> String {
                "Wheel Test Mouse".to_owned()
            }
            fn has_capability(&self, cap: DeviceCapability) -> bool {
                cap == DeviceCapability::Pointer
            }
            fn usb_id(&self) -> Option<(u32, u32)> {
                None
            }
            fn syspath(&self) -> Option<PathBuf> {
                None
            }
        }

        struct WheelAxisEvent {
            time_us: u64,
            vert: Option<f64>,
            vert_v120: Option<f64>,
            horiz: Option<f64>,
            horiz_v120: Option<f64>,
            source: AxisSource,
        }
        impl Event<WheelBackend> for WheelAxisEvent {
            fn time(&self) -> u64 {
                self.time_us
            }
            fn device(&self) -> WheelDevice {
                WheelDevice
            }
        }
        impl PointerAxisEvent<WheelBackend> for WheelAxisEvent {
            fn amount(&self, axis: Axis) -> Option<f64> {
                match axis {
                    Axis::Horizontal => self.horiz,
                    Axis::Vertical => self.vert,
                }
            }
            fn amount_v120(&self, axis: Axis) -> Option<f64> {
                match axis {
                    Axis::Horizontal => self.horiz_v120,
                    Axis::Vertical => self.vert_v120,
                }
            }
            fn source(&self) -> AxisSource {
                self.source
            }
            fn relative_direction(&self, _axis: Axis) -> AxisRelativeDirection {
                AxisRelativeDirection::Identical
            }
        }

        struct WheelBackend;
        impl InputBackend for WheelBackend {
            type Device = WheelDevice;
            type KeyboardKeyEvent = UnusedEvent;
            type PointerAxisEvent = WheelAxisEvent;
            type PointerButtonEvent = UnusedEvent;
            type PointerMotionEvent = UnusedEvent;
            type PointerMotionAbsoluteEvent = UnusedEvent;
            type GestureSwipeBeginEvent = UnusedEvent;
            type GestureSwipeUpdateEvent = UnusedEvent;
            type GestureSwipeEndEvent = UnusedEvent;
            type GesturePinchBeginEvent = UnusedEvent;
            type GesturePinchUpdateEvent = UnusedEvent;
            type GesturePinchEndEvent = UnusedEvent;
            type GestureHoldBeginEvent = UnusedEvent;
            type GestureHoldEndEvent = UnusedEvent;
            type TouchDownEvent = UnusedEvent;
            type TouchUpEvent = UnusedEvent;
            type TouchMotionEvent = UnusedEvent;
            type TouchCancelEvent = UnusedEvent;
            type TouchFrameEvent = UnusedEvent;
            type TabletToolAxisEvent = UnusedEvent;
            type TabletToolProximityEvent = UnusedEvent;
            type TabletToolTipEvent = UnusedEvent;
            type TabletToolButtonEvent = UnusedEvent;
            type SwitchToggleEvent = UnusedEvent;
            type SpecialEvent = UnusedEvent;
        }

        #[derive(Default)]
        struct WheelClient {
            compositor: Option<WlCompositor>,
            shm: Option<WlShm>,
            wm_base: Option<XdgWmBase>,
            seat: Option<WlSeat>,
            pointer: Option<WlPointer>,
            axis_sources: Vec<wl_pointer::AxisSource>,
            axis_values: Vec<(wl_pointer::Axis, f64)>,
            axis_v120s: Vec<(wl_pointer::Axis, i32)>,
            axis_directions: Vec<(wl_pointer::Axis, wl_pointer::AxisRelativeDirection)>,
        }

        impl Dispatch<WlRegistry, ()> for WheelClient {
            fn event(
                state: &mut Self,
                registry: &WlRegistry,
                event: wl_registry::Event,
                _: &(),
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
                            state.compositor = Some(registry.bind::<WlCompositor, _, _>(
                                name,
                                version.min(5),
                                qh,
                                (),
                            ));
                        }
                        "wl_shm" => {
                            state.shm =
                                Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(registry.bind::<XdgWmBase, _, _>(
                                name,
                                version.min(3),
                                qh,
                                (),
                            ));
                        }
                        "wl_seat" => {
                            state.seat =
                                Some(registry.bind::<WlSeat, _, _>(name, version.min(9), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<WlCompositor, ()> for WheelClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wl_compositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSurface, ()> for WheelClient {
            fn event(
                _: &mut Self,
                _: &WlSurface,
                _: wl_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShm, ()> for WheelClient {
            fn event(
                _: &mut Self,
                _: &WlShm,
                _: wl_shm::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShmPool, ()> for WheelClient {
            fn event(
                _: &mut Self,
                _: &WlShmPool,
                _: wl_shm_pool::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlBuffer, ()> for WheelClient {
            fn event(
                _: &mut Self,
                _: &WlBuffer,
                _: wl_buffer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<XdgWmBase, ()> for WheelClient {
            fn event(
                _: &mut Self,
                wm_base: &XdgWmBase,
                event: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = event {
                    wm_base.pong(serial);
                }
            }
        }
        impl Dispatch<XdgSurface, ()> for WheelClient {
            fn event(
                _: &mut Self,
                xdg: &XdgSurface,
                event: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    xdg.ack_configure(serial);
                }
            }
        }
        impl Dispatch<XdgToplevel, ()> for WheelClient {
            fn event(
                _: &mut Self,
                _: &XdgToplevel,
                _: xdg_toplevel::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSeat, ()> for WheelClient {
            fn event(
                state: &mut Self,
                seat: &WlSeat,
                event: wl_seat::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_seat::Event::Capabilities {
                    capabilities: WEnum::Value(caps),
                } = event
                    && caps.contains(wl_seat::Capability::Pointer)
                    && state.pointer.is_none()
                {
                    state.pointer = Some(seat.get_pointer(qh, ()));
                }
            }
        }
        impl Dispatch<WlPointer, ()> for WheelClient {
            fn event(
                state: &mut Self,
                _: &WlPointer,
                event: wl_pointer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    wl_pointer::Event::AxisSource {
                        axis_source: WEnum::Value(src),
                    } => state.axis_sources.push(src),
                    wl_pointer::Event::Axis {
                        axis: WEnum::Value(axis),
                        value,
                        ..
                    } => state.axis_values.push((axis, value)),
                    wl_pointer::Event::AxisValue120 {
                        axis: WEnum::Value(axis),
                        value120,
                    } => state.axis_v120s.push((axis, value120)),
                    wl_pointer::Event::AxisRelativeDirection {
                        axis: WEnum::Value(axis),
                        direction: WEnum::Value(dir),
                    } => state.axis_directions.push((axis, dir)),
                    _ => {}
                }
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("create Display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-state-wheel-v120-test".to_owned(),
            Size::new(1280, 720),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");

        let conn = Connection::from_socket(client_sock).expect("client connection");
        let mut eq = conn.new_event_queue::<WheelClient>();
        let qh = eq.handle();
        let mut cstate = WheelClient::default();
        let _reg = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    eq: &mut wayland_client::EventQueue<WheelClient>,
                    cstate: &mut WheelClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(guard) = eq.prepare_read() {
                    let _ = guard.read();
                }
                let _ = eq.dispatch_pending(cstate);
            }
        };

        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);
        assert!(cstate.pointer.is_some(), "client must bind wl_pointer v9");

        let compositor = cstate.compositor.clone().expect("wl_compositor");
        let shm = cstate.shm.clone().expect("wl_shm");
        let wm_base = cstate.wm_base.clone().expect("xdg_wm_base");

        let memfd = memfd_create(c"kylver-wheel-test", MemfdFlags::CLOEXEC).expect("memfd_create");
        let file = std::fs::File::from(memfd);
        file.set_len(640 * 480 * 4).expect("set_len");
        let pool = shm.create_pool(file.as_fd(), 640 * 480 * 4, &qh, ());
        let buf = pool.create_buffer(0, 640, 480, 640 * 4, ShmFormat::Argb8888, &qh, ());

        let surf = compositor.create_surface(&qh, ());
        let xdg = wm_base.get_xdg_surface(&surf, &qh, ());
        let _toplevel = xdg.get_toplevel(&qh, ());
        surf.attach(Some(&buf), 0, 0);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

        // Move pointer onto the mapped window so `wl_pointer` enters it.
        state.apply_pointer_motion((200.0, 200.0).into(), 10);
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

        // Deliver a mouse wheel tick (both vertical +120 and horizontal -60 high-res v120).
        state.handle_input_event::<WheelBackend>(InputEvent::PointerAxis {
            event: WheelAxisEvent {
                time_us: 20_000,
                vert: Some(15.0),
                vert_v120: Some(120.0),
                horiz: Some(-7.5),
                horiz_v120: Some(-60.0),
                source: AxisSource::Wheel,
            },
        });
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

        assert_eq!(cstate.axis_sources, vec![wl_pointer::AxisSource::Wheel]);
        assert!(
            cstate
                .axis_v120s
                .contains(&(wl_pointer::Axis::VerticalScroll, 120)),
            "expected vertical axis_value120=120, got {:?}",
            cstate.axis_v120s
        );
        assert!(
            cstate
                .axis_v120s
                .contains(&(wl_pointer::Axis::HorizontalScroll, -60)),
            "expected horizontal axis_value120=-60, got {:?}",
            cstate.axis_v120s
        );
        assert!(
            cstate
                .axis_values
                .iter()
                .any(|&(a, v)| a == wl_pointer::Axis::VerticalScroll && (v - 15.0).abs() < 1e-6),
            "expected vertical axis=15.0, got {:?}",
            cstate.axis_values
        );
        assert!(
            cstate.axis_directions.contains(&(
                wl_pointer::Axis::VerticalScroll,
                wl_pointer::AxisRelativeDirection::Identical
            )),
            "expected vertical axis_relative_direction, got {:?}",
            cstate.axis_directions
        );
    }

    #[test]
    fn commit_filtering_ignores_empty_and_inactive_workspace_commits() {
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;

        use rustix::fs::{MemfdFlags, memfd_create};
        use smithay::reexports::wayland_protocols::xdg::shell::client::{
            xdg_surface, xdg_toplevel, xdg_wm_base,
        };
        use smithay::reexports::wayland_server::Display;
        use wayland_client::{
            Connection, Dispatch, QueueHandle,
            protocol::{
                wl_buffer, wl_callback, wl_compositor, wl_registry,
                wl_shm::{self, Format as ShmFormat},
                wl_shm_pool, wl_surface,
            },
        };

        #[derive(Default)]
        struct CommitClient {
            compositor: Option<wl_compositor::WlCompositor>,
            shm: Option<wl_shm::WlShm>,
            wm_base: Option<xdg_wm_base::XdgWmBase>,
            frame_done_count: usize,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for CommitClient {
            fn event(
                state: &mut Self,
                reg: &wl_registry::WlRegistry,
                ev: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                        }
                        "wl_shm" => {
                            state.shm = Some(reg.bind(name, version.min(1), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(reg.bind(name, version.min(5), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<wl_compositor::WlCompositor, ()> for CommitClient {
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
        impl Dispatch<wl_surface::WlSurface, ()> for CommitClient {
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
        impl Dispatch<wl_callback::WlCallback, ()> for CommitClient {
            fn event(
                state: &mut Self,
                _: &wl_callback::WlCallback,
                ev: wl_callback::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if matches!(ev, wl_callback::Event::Done { .. }) {
                    state.frame_done_count += 1;
                }
            }
        }
        impl Dispatch<wl_shm::WlShm, ()> for CommitClient {
            fn event(
                _: &mut Self,
                _: &wl_shm::WlShm,
                _: wl_shm::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_shm_pool::WlShmPool, ()> for CommitClient {
            fn event(
                _: &mut Self,
                _: &wl_shm_pool::WlShmPool,
                _: wl_shm_pool::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_buffer::WlBuffer, ()> for CommitClient {
            fn event(
                _: &mut Self,
                _: &wl_buffer::WlBuffer,
                _: wl_buffer::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<xdg_wm_base::XdgWmBase, ()> for CommitClient {
            fn event(
                _: &mut Self,
                wm: &xdg_wm_base::XdgWmBase,
                ev: xdg_wm_base::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = ev {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<xdg_surface::XdgSurface, ()> for CommitClient {
            fn event(
                _: &mut Self,
                surf: &xdg_surface::XdgSurface,
                ev: xdg_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = ev {
                    surf.ack_configure(serial);
                }
            }
        }
        impl Dispatch<xdg_toplevel::XdgToplevel, ()> for CommitClient {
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

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-commit-filter-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        let (server_sock, client_sock) = UnixStream::pair().expect("socketpair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert_client");
        let conn = Connection::from_socket(client_sock).expect("client conn");
        let mut eq = conn.new_event_queue::<CommitClient>();
        let qh = eq.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut cstate = CommitClient::default();

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    eq: &mut wayland_client::EventQueue<CommitClient>,
                    cstate: &mut CommitClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(guard) = eq.prepare_read() {
                    let _ = guard.read();
                }
                let _ = eq.dispatch_pending(cstate);
            }
        };

        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);
        let compositor = cstate.compositor.clone().expect("wl_compositor");
        let shm = cstate.shm.clone().expect("wl_shm");
        let wm_base = cstate.wm_base.clone().expect("xdg_wm_base");

        let memfd = memfd_create(c"kylver-commit-test", MemfdFlags::CLOEXEC).expect("memfd_create");
        let file = std::fs::File::from(memfd);
        file.set_len(256 * 256 * 4).expect("set_len");
        let pool = shm.create_pool(file.as_fd(), 256 * 256 * 4, &qh, ());
        let buf = pool.create_buffer(0, 256, 256, 256 * 4, ShmFormat::Argb8888, &qh, ());

        let surf = compositor.create_surface(&qh, ());
        let xdg = wm_base.get_xdg_surface(&surf, &qh, ());
        let _toplevel = xdg.get_toplevel(&qh, ());
        surf.attach(Some(&buf), 0, 0);
        surf.damage_buffer(0, 0, 256, 256);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

        // Initial buffer attach on active workspace 1 marks redraw dirty.
        assert!(state.take_needs_redraw());

        // 1. Frame-callback-only commit (no buffer, no damage) must NOT mark needs_redraw!
        let _cb1 = surf.frame(&qh, ());
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);
        assert!(
            !state.take_needs_redraw(),
            "frame-callback-only commit on visible surface must not trigger redraw"
        );
        assert!(state.has_visible_pending_frame_callbacks());
        assert!(!state.has_inactive_pending_frame_callbacks());
        state.send_visible_frame_callbacks();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);
        assert_eq!(cstate.frame_done_count, 1);

        // 2. Real damage commit on visible surface DOES mark needs_redraw.
        surf.damage_buffer(0, 0, 16, 16);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);
        assert!(
            state.take_needs_redraw(),
            "damaged commit on visible surface must trigger redraw"
        );

        // 3. Switch to workspace 2 (window stays on workspace 1 -> inactive).
        state.dispatch(Action::SwitchWorkspace(2));
        // Snap the workspace slide immediately so workspace 1 is genuinely hidden.
        let _ = state
            .reconciler
            .reconcile_with_animations(&state.core, 1.0, false);
        assert!(!state.reconciler.is_workspace_sliding());
        let _ = state.take_needs_redraw();
        let _ = state.take_inactive_sync_commit();

        // New buffer + damage + frame callback on inactive workspace 1 must NOT trigger redraw,
        // MUST flag inactive_sync_commit, and MUST only show up under inactive frame callbacks.
        let _cb2 = surf.frame(&qh, ());
        surf.attach(Some(&buf), 0, 0);
        surf.damage_buffer(0, 0, 256, 256);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);
        assert!(
            !state.take_needs_redraw(),
            "commit on inactive workspace must not trigger active-output redraw"
        );
        assert!(
            state.take_inactive_sync_commit(),
            "new-buffer commit on inactive workspace must flag inactive_sync_commit"
        );
        assert!(!state.has_visible_pending_frame_callbacks());
        assert!(state.has_inactive_pending_frame_callbacks());
        state.send_inactive_frame_callbacks();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);
        assert_eq!(cstate.frame_done_count, 2);
        assert!(!state.has_inactive_pending_frame_callbacks());
    }

    #[test]
    fn floating_ssd_configure_subtracts_chrome_and_expands_fixed_size_windows() {
        use std::os::unix::net::UnixStream;

        use smithay::reexports::wayland_protocols::xdg::shell::client::{
            xdg_surface, xdg_toplevel, xdg_wm_base,
        };
        use smithay::reexports::wayland_server::Display;
        use wayland_client::{
            Connection, Dispatch, QueueHandle,
            protocol::{wl_compositor, wl_registry, wl_surface},
        };

        #[derive(Default)]
        struct FloatingClient {
            compositor: Option<wl_compositor::WlCompositor>,
            wm_base: Option<xdg_wm_base::XdgWmBase>,
            last_configure_size: Option<(i32, i32)>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for FloatingClient {
            fn event(
                state: &mut Self,
                reg: &wl_registry::WlRegistry,
                ev: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(reg.bind(name, version.min(5), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<wl_compositor::WlCompositor, ()> for FloatingClient {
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
        impl Dispatch<wl_surface::WlSurface, ()> for FloatingClient {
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
        impl Dispatch<xdg_wm_base::XdgWmBase, ()> for FloatingClient {
            fn event(
                _: &mut Self,
                wm: &xdg_wm_base::XdgWmBase,
                ev: xdg_wm_base::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = ev {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<xdg_surface::XdgSurface, ()> for FloatingClient {
            fn event(
                _: &mut Self,
                surf: &xdg_surface::XdgSurface,
                ev: xdg_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = ev {
                    surf.ack_configure(serial);
                }
            }
        }
        impl Dispatch<xdg_toplevel::XdgToplevel, ()> for FloatingClient {
            fn event(
                state: &mut Self,
                _: &xdg_toplevel::XdgToplevel,
                ev: xdg_toplevel::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_toplevel::Event::Configure { width, height, .. } = ev {
                    state.last_configure_size = Some((width, height));
                }
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-floating-ssd-size-test".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        let (server_sock, client_sock) = UnixStream::pair().expect("socketpair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert_client");
        let conn = Connection::from_socket(client_sock).expect("client conn");
        let mut eq = conn.new_event_queue::<FloatingClient>();
        let qh = eq.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut cstate = FloatingClient::default();

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    eq: &mut wayland_client::EventQueue<FloatingClient>,
                    cstate: &mut FloatingClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(guard) = eq.prepare_read() {
                    let _ = guard.read();
                }
                let _ = eq.dispatch_pending(cstate);
            }
        };

        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);
        let compositor = cstate.compositor.clone().expect("wl_compositor");
        let wm_base = cstate.wm_base.clone().expect("xdg_wm_base");

        let surf = compositor.create_surface(&qh, ());
        let xdg = wm_base.get_xdg_surface(&surf, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

        let win_id = *state.core.window_order().first().expect("window id");
        state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(100.0, 100.0, 800.0, 600.0),
        });
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

        let insets = crate::ssd_input::desired_window_content_insets(
            &state,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        assert!(
            insets.top > 0.0,
            "floating non-CSD window must reserve FloatingTitlebar top inset"
        );
        let expected_w = (800.0 - insets.left - insets.right).round() as i32;
        let expected_h = (600.0 - insets.top - insets.bottom).round() as i32;
        assert_eq!(
            cstate.last_configure_size,
            Some((expected_w, expected_h)),
            "Wayland floating window must be configured with inner content dimensions"
        );

        // Fixed-size game (`min_size == max_size == 800x600`) must expand outer frame by chrome
        // insets so inner content_rect preserves the full 800x600 without bottom cropping.
        toplevel.set_min_size(800, 600);
        toplevel.set_max_size(800, 600);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

        let outer = state.core.window(win_id).expect("window").desired_pose.rect;
        let content = insets.content_rect(outer);
        assert!(
            (content.width - 800.0).abs() <= 1.0 && (content.height - 600.0).abs() <= 1.0,
            "fixed-size floating window content_rect must stay 800x600, got {}x{} (outer {}x{})",
            content.width,
            content.height,
            outer.width,
            outer.height
        );
        assert_eq!(
            cstate.last_configure_size,
            Some((800, 600)),
            "expanded fixed-size floating window must receive 800x600 configure"
        );
    }

    #[test]
    fn fractional_scale_resolution_picks_max_entered_output_and_ceil_buffer_scale() {
        use kylver_protocol::ipc::OutputSummary;

        assert_eq!(ceil_scale_from_120(60), 1);
        assert_eq!(ceil_scale_from_120(120), 1);
        assert_eq!(ceil_scale_from_120(150), 2);
        assert_eq!(ceil_scale_from_120(180), 2);
        assert_eq!(ceil_scale_from_120(240), 2);
        assert_eq!(ceil_scale_from_120(300), 3);
        assert_eq!(ceil_scale_from_120(480), 4);

        assert_eq!(
            wl_output_transform_from_quarter_turns(0),
            wl_output::Transform::Normal
        );
        assert_eq!(
            wl_output_transform_from_quarter_turns(1),
            wl_output::Transform::_90
        );
        assert_eq!(
            wl_output_transform_from_quarter_turns(2),
            wl_output::Transform::_180
        );
        assert_eq!(
            wl_output_transform_from_quarter_turns(3),
            wl_output::Transform::_270
        );

        let def_state = SurfaceOutputState::default();
        assert!(def_state.entered.is_empty());
        assert_eq!(def_state.last_scale_120, 0);
        assert_eq!(def_state.last_transform, u8::MAX);

        let display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-fractional-unit".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        let out1 = state.primary_output().expect("primary output").id;
        let out2 = state.add_output(OutputSummary {
            name: "DP-2".to_owned(),
            width: 3840,
            height: 2160,
            refresh_mhz: 60_000,
            scale_120: 180,
            transform: 1,
            x: 1920,
            y: 0,
            enabled: true,
            ..OutputSummary::default()
        });

        // Empty entered list falls back to focused output (out1 @ 1.0x, Normal).
        assert_eq!(state.resolve_preferred_scale_and_transform(&[]), (120, 0));
        // Entering only out2 returns 1.5x (180) and Rotate90 (1).
        assert_eq!(
            state.resolve_preferred_scale_and_transform(&[out2]),
            (180, 1)
        );
        // Straddling out1 (1.0x) and out2 (1.5x) picks max scale_120 (180) and its transform (1).
        assert_eq!(
            state.resolve_preferred_scale_and_transform(&[out1, out2]),
            (180, 1)
        );
    }

    #[test]
    fn client_state_sandboxing_is_fail_closed_and_tracks_security_context() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut dh = display.handle();

        // Regular client -> not sandboxed.
        let (srv_reg, _cli_reg) = UnixStream::pair().expect("pair");
        let reg_client = dh
            .insert_client(srv_reg, Arc::new(ClientState::default()))
            .expect("insert regular client");
        assert!(!client_is_sandboxed(&reg_client));

        // Trusted shell client -> not sandboxed.
        let (srv_shell, _cli_shell) = UnixStream::pair().expect("pair");
        let shell_client = dh
            .insert_client(srv_shell, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell client");
        assert!(!client_is_sandboxed(&shell_client));

        // Sandboxed client -> sandboxed and never trusted shell.
        let ctx = SecurityContext {
            sandbox_engine: Some("flatpak".to_owned()),
            app_id: Some("org.example.App".to_owned()),
            instance_id: Some("inst-1".to_owned()),
            creator_client_id: reg_client.id(),
        };
        let sandbox_state = ClientState::sandboxed(ctx);
        assert!(sandbox_state.is_sandboxed());
        assert!(!sandbox_state.is_trusted_shell);
        let (srv_sbx, _cli_sbx) = UnixStream::pair().expect("pair");
        let sbx_client = dh
            .insert_client(srv_sbx, Arc::new(sandbox_state))
            .expect("insert sandboxed client");
        assert!(client_is_sandboxed(&sbx_client));

        // Client without ClientState attachment (e.g. XWaylandClientData) -> fail-closed sandboxed.
        struct OtherClientData;
        impl ClientData for OtherClientData {}
        let (srv_other, _cli_other) = UnixStream::pair().expect("pair");
        let other_client = dh
            .insert_client(srv_other, Arc::new(OtherClientData))
            .expect("insert non-ClientState client");
        assert!(client_is_sandboxed(&other_client));

        let _ = display.flush_clients();
    }

    #[test]
    fn snapshot_exposes_live_urgency_and_maximized_window_state() {
        let display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-urgency-snap".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        let w1 = state.core.allocate_window_id();
        let w2 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w1 });
        state.dispatch(Action::WindowAdded { id: w2 });
        state.dispatch(Action::SetMaximized {
            id: w2,
            maximized: true,
        });
        state.dispatch(Action::SetUrgent {
            id: w1,
            urgent: true,
        });

        let snap = state.compositor_snapshot();
        let ws1 = snap
            .workspaces
            .iter()
            .find(|w| w.id == 1)
            .expect("workspace 1 present");
        assert!(ws1.urgent, "workspace 1 should report live urgency");

        let sum1 = snap
            .windows
            .iter()
            .find(|w| w.id == w1.0)
            .expect("w1 summary");
        assert!(sum1.urgent);
        assert!(!sum1.maximized);

        let sum2 = snap
            .windows
            .iter()
            .find(|w| w.id == w2.0)
            .expect("w2 summary");
        assert!(!sum2.urgent);
        assert!(sum2.maximized);

        // Focusing w1 clears urgency from both window summary and workspace snapshot.
        state.dispatch(Action::FocusWindow { id: w1 });
        let cleared = state.compositor_snapshot();
        assert!(
            !cleared
                .workspaces
                .iter()
                .find(|w| w.id == 1)
                .expect("ws1")
                .urgent
        );
        assert!(
            !cleared
                .windows
                .iter()
                .find(|w| w.id == w1.0)
                .expect("w1")
                .urgent
        );
    }

    #[test]
    fn settings_socket_path_uses_private_uid_fallback_when_runtime_dir_unset_or_blank() {
        let explicit = Path::new("/run/user/1000");
        assert_eq!(
            settings_socket_path_with_uid(Some(explicit), 1000),
            explicit.join(SETTINGS_SOCKET_NAME)
        );

        let fallback = settings_socket_path_with_uid(None, 4242);
        let expected_fallback = kylver_protocol::ipc::private_fallback_runtime_dir_with_uid(4242)
            .join(SETTINGS_SOCKET_NAME);
        assert_eq!(fallback, expected_fallback);
        assert_ne!(fallback, PathBuf::from("/tmp").join(SETTINGS_SOCKET_NAME));
        assert!(
            fallback
                .parent()
                .and_then(|p| p.file_name())
                .is_some_and(|name| name == "kylver-runtime-4242"),
            "fallback socket must live inside private kylver-runtime-<uid> directory: {}",
            fallback.display()
        );

        // Whitespace-only XDG_RUNTIME_DIR also falls back to private per-UID directory.
        assert_eq!(
            settings_socket_path_with_uid(Some(Path::new("   ")), 4242),
            expected_fallback
        );
        assert_eq!(
            settings_socket_path_with(None),
            kylver_protocol::ipc::private_fallback_runtime_dir().join(SETTINGS_SOCKET_NAME)
        );
    }

    #[test]
    fn input_serial_ring_bounds_capacity_and_spawn_mints_external_activation_token() {
        let display: Display<KylverState> = Display::new().expect("display");
        let mut dh = display.handle();
        let mut state = KylverState::new(
            dh.clone(),
            "kylver-serial-ring".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        let (srv_a, _cli_a) = UnixStream::pair().expect("pair a");
        let client_a = dh
            .insert_client(srv_a, Arc::new(ClientState::default()))
            .expect("insert client a")
            .id();
        let (srv_b, _cli_b) = UnixStream::pair().expect("pair b");
        let client_b = dh
            .insert_client(srv_b, Arc::new(ClientState::default()))
            .expect("insert client b")
            .id();

        // Pointer release and clicks on empty background (no pointer focus surface) must NOT
        // record phantom activation serials.
        state.apply_pointer_button(0x110, ButtonState::Released, 1);
        state.apply_pointer_button(0x110, ButtonState::Pressed, 2);
        assert!(
            state.recent_input_serials.is_empty(),
            "button release and empty-background clicks must not record activation serials"
        );

        // Pushing more than MAX_RECENT_INPUT_SERIALS evicts oldest entries and binds each serial
        // strictly to its owning ClientId.
        let now = Instant::now();
        let mut recorded = Vec::new();
        for _ in 0..(MAX_RECENT_INPUT_SERIALS + 8) {
            let s = SERIAL_COUNTER.next_serial();
            state.record_input_serial(s, client_a.clone(), now);
            recorded.push(s);
        }
        assert_eq!(state.recent_input_serials.len(), MAX_RECENT_INPUT_SERIALS);
        assert!(!state.is_recent_input_serial(recorded[0], &client_a, now));
        let newest = *recorded.last().expect("last");
        assert!(state.is_recent_input_serial(newest, &client_a, now));
        assert!(
            !state.is_recent_input_serial(newest, &client_b, now),
            "serial delivered to client A must never validate for client B"
        );

        // Expired serials older than MAX_ACTIVATION_TOKEN_AGE are rejected.
        let expired_serial = SERIAL_COUNTER.next_serial();
        let stale_ts = Instant::now()
            .checked_sub(MAX_ACTIVATION_TOKEN_AGE + Duration::from_secs(1))
            .expect("stale instant");
        state.recent_input_serials.clear();
        state
            .recent_input_serials
            .push_back((expired_serial, client_a.clone(), stale_ts));
        assert!(!state.is_recent_input_serial(expired_serial, &client_a, Instant::now()));

        // Effect::SpawnProcess mints an external activation token (`client_id: None`).
        assert_eq!(state.xdg_activation_state.tokens().count(), 0);
        state.dispatch(Action::Spawn {
            program: "/bin/true".to_owned(),
            args: Vec::new(),
        });
        assert_eq!(state.xdg_activation_state.tokens().count(), 1);
        let (_, token_data) = state
            .xdg_activation_state
            .tokens()
            .next()
            .expect("spawned external token");
        assert!(
            token_data.client_id.is_none(),
            "SpawnProcess activation token must be compositor-external (client_id: None)"
        );

        // Failed Effect::SpawnProcess must immediately remove its minted external token.
        state.dispatch(Action::Spawn {
            program: "/nonexistent/kylver-definitely-missing-binary".to_owned(),
            args: Vec::new(),
        });
        assert_eq!(
            state.xdg_activation_state.tokens().count(),
            1,
            "failed spawn must clean up its minted external activation token"
        );
    }

    #[test]
    fn xdg_activation_hardening_enforces_serial_focus_staleness_single_use_and_token_cap() {
        use wayland_client::{
            Connection, Dispatch, QueueHandle,
            protocol::{
                wl_compositor::{self, WlCompositor},
                wl_registry::{self, WlRegistry},
                wl_seat::{self, WlSeat},
                wl_surface::{self, WlSurface as ClientWlSurface},
            },
        };
        use wayland_protocols::xdg::{
            activation::v1::client::{
                xdg_activation_token_v1::{self, XdgActivationTokenV1},
                xdg_activation_v1::{self, XdgActivationV1},
            },
            shell::client::{
                xdg_surface::{self, XdgSurface},
                xdg_toplevel::{self, XdgToplevel},
                xdg_wm_base::{self, XdgWmBase},
            },
        };

        #[derive(Default)]
        struct ActClient {
            compositor: Option<WlCompositor>,
            wm_base: Option<XdgWmBase>,
            seat: Option<WlSeat>,
            activation: Option<XdgActivationV1>,
            tokens: Vec<String>,
        }

        impl Dispatch<WlRegistry, ()> for ActClient {
            fn event(
                state: &mut Self,
                registry: &WlRegistry,
                event: wl_registry::Event,
                _: &(),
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
                            state.compositor = Some(registry.bind::<WlCompositor, _, _>(
                                name,
                                version.min(5),
                                qh,
                                (),
                            ));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(registry.bind::<XdgWmBase, _, _>(
                                name,
                                version.min(3),
                                qh,
                                (),
                            ));
                        }
                        "wl_seat" => {
                            state.seat =
                                Some(registry.bind::<WlSeat, _, _>(name, version.min(7), qh, ()));
                        }
                        "xdg_activation_v1" => {
                            state.activation = Some(registry.bind::<XdgActivationV1, _, _>(
                                name,
                                version.min(1),
                                qh,
                                (),
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<WlCompositor, ()> for ActClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wl_compositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ClientWlSurface, ()> for ActClient {
            fn event(
                _: &mut Self,
                _: &ClientWlSurface,
                _: wl_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<XdgWmBase, ()> for ActClient {
            fn event(
                _: &mut Self,
                wm_base: &XdgWmBase,
                event: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = event {
                    wm_base.pong(serial);
                }
            }
        }
        impl Dispatch<XdgSurface, ()> for ActClient {
            fn event(
                _: &mut Self,
                xdg_surface: &XdgSurface,
                event: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    xdg_surface.ack_configure(serial);
                }
            }
        }
        impl Dispatch<XdgToplevel, ()> for ActClient {
            fn event(
                _: &mut Self,
                _: &XdgToplevel,
                _: xdg_toplevel::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSeat, ()> for ActClient {
            fn event(
                _: &mut Self,
                _: &WlSeat,
                _: wl_seat::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<XdgActivationV1, ()> for ActClient {
            fn event(
                _: &mut Self,
                _: &XdgActivationV1,
                _: xdg_activation_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<XdgActivationTokenV1, ()> for ActClient {
            fn event(
                state: &mut Self,
                _: &XdgActivationTokenV1,
                event: xdg_activation_token_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_activation_token_v1::Event::Done { token } = event {
                    state.tokens.push(token);
                }
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut dh = display.handle();
        let mut state = KylverState::new(
            dh.clone(),
            "kylver-xdg-activation-hardened".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        let connect_client = |dh: &mut DisplayHandle,
                              display: &mut Display<KylverState>,
                              state: &mut KylverState,
                              cs: ClientState| {
            let (srv, cli) = UnixStream::pair().expect("pair");
            let server_client = dh.insert_client(srv, Arc::new(cs)).expect("insert client");
            let conn = Connection::from_socket(cli).expect("client conn");
            let mut q = conn.new_event_queue::<ActClient>();
            let qh = q.handle();
            let mut c = ActClient::default();
            let _reg = conn.display().get_registry(&qh, ());
            conn.flush().expect("flush");
            for _ in 0..4 {
                display.dispatch_clients(state).expect("dispatch");
                display.flush_clients().expect("flush server");
                if let Some(guard) = q.prepare_read() {
                    let _ = guard.read();
                }
                q.dispatch_pending(&mut c).expect("dispatch client");
                let _ = conn.flush();
            }
            (server_client.id(), conn, q, c)
        };

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    clients: &mut [(
            &Connection,
            &mut wayland_client::EventQueue<ActClient>,
            &mut ActClient,
        )]| {
            for _ in 0..4 {
                for (conn, _, _) in clients.iter() {
                    let _ = conn.flush();
                }
                display.dispatch_clients(state).expect("dispatch");
                display.flush_clients().expect("flush server");
                for (conn, q, c) in clients.iter_mut() {
                    if let Some(guard) = q.prepare_read() {
                        let _ = guard.read();
                    }
                    q.dispatch_pending(*c).expect("dispatch client");
                    let _ = conn.flush();
                }
            }
        };

        // Connect Client A (regular, window 1 on ws 1), Client B (regular, window 2 on ws 2),
        // and Trusted Shell client.
        let (cid_a, conn_a, mut q_a, mut c_a) =
            connect_client(&mut dh, &mut display, &mut state, ClientState::default());
        let (_cid_b, conn_b, mut q_b, mut c_b) =
            connect_client(&mut dh, &mut display, &mut state, ClientState::default());
        let (_cid_sh, conn_sh, mut q_sh, mut c_sh) = connect_client(
            &mut dh,
            &mut display,
            &mut state,
            ClientState::trusted_shell(),
        );

        // Create window 1 on workspace 1 (Client A).
        let qh_a = q_a.handle();
        let surf_a = c_a
            .compositor
            .as_ref()
            .expect("comp A")
            .create_surface(&qh_a, ());
        let xdg_a = c_a
            .wm_base
            .as_ref()
            .expect("wm A")
            .get_xdg_surface(&surf_a, &qh_a, ());
        let _top_a = xdg_a.get_toplevel(&qh_a, ());
        surf_a.commit();
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_a, &mut q_a, &mut c_a)],
        );
        let w1 = state.core.focused_window().expect("w1 mapped & focused");
        assert_eq!(state.core.active_workspace(), 1);

        // Switch to workspace 2 and create window 2 (Client B).
        state.dispatch(Action::SwitchWorkspace(2));
        let qh_b = q_b.handle();
        let surf_b = c_b
            .compositor
            .as_ref()
            .expect("comp B")
            .create_surface(&qh_b, ());
        let xdg_b = c_b
            .wm_base
            .as_ref()
            .expect("wm B")
            .get_xdg_surface(&surf_b, &qh_b, ());
        let _top_b = xdg_b.get_toplevel(&qh_b, ());
        surf_b.commit();
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_b, &mut q_b, &mut c_b)],
        );
        let w2 = state.core.focused_window().expect("w2 mapped & focused");
        assert_ne!(w1, w2);
        assert_eq!(state.core.window(w2).expect("w2").workspace, 2);

        // Return to workspace 1 so w1 (Client A) is focused and w2 (Client B) is on hidden ws 2.
        state.dispatch(Action::SwitchWorkspace(1));
        state.dispatch(Action::FocusWindow { id: w1 });
        assert_eq!(state.core.active_workspace(), 1);
        assert_eq!(state.core.focused_window(), Some(w1));

        let qh_sh = q_sh.handle();

        // 1. REJECT (missing serial): Client B requests token without serial -> marks w2 urgent,
        //    does NOT switch workspace or steal focus.
        let tok_missing = c_b
            .activation
            .as_ref()
            .expect("act B")
            .get_activation_token(&qh_b, ());
        tok_missing.set_surface(&surf_b);
        tok_missing.commit();
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_b, &mut q_b, &mut c_b)],
        );
        let tok_str = c_b.tokens.pop().expect("token done");
        let verdict = state
            .xdg_activation_state
            .data_for_token(&XdgActivationToken::from(tok_str.clone()))
            .and_then(|d| d.user_data.get::<ActivationTokenVerdict>())
            .copied();
        assert_eq!(verdict, Some(ActivationTokenVerdict { trusted: false }));
        c_b.activation
            .as_ref()
            .expect("act B")
            .activate(tok_str.clone(), &surf_b);
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_b, &mut q_b, &mut c_b)],
        );
        assert_eq!(state.core.active_workspace(), 1);
        assert_eq!(state.core.focused_window(), Some(w1));
        assert!(state.core.window(w2).expect("w2").urgent);
        // Token must have been consumed (single-use).
        assert!(
            state
                .xdg_activation_state
                .data_for_token(&XdgActivationToken::from(tok_str))
                .is_none()
        );

        // Clear urgency for next case.
        state.dispatch(Action::SetUrgent {
            id: w2,
            urgent: false,
        });

        // 2. REJECT (bogus serial from focused Client A): marks w2 urgent, no focus steal.
        let tok_bogus = c_a
            .activation
            .as_ref()
            .expect("act A")
            .get_activation_token(&qh_a, ());
        tok_bogus.set_serial(999_999, c_a.seat.as_ref().expect("seat A"));
        tok_bogus.set_surface(&surf_a);
        tok_bogus.commit();
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_a, &mut q_a, &mut c_a)],
        );
        let bogus_str = c_a.tokens.pop().expect("bogus token");
        c_b.activation
            .as_ref()
            .expect("act B")
            .activate(bogus_str, &surf_b);
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_b, &mut q_b, &mut c_b)],
        );
        assert_eq!(state.core.active_workspace(), 1);
        assert_eq!(state.core.focused_window(), Some(w1));
        assert!(state.core.window(w2).expect("w2").urgent);
        state.dispatch(Action::SetUrgent {
            id: w2,
            urgent: false,
        });

        // 3. REJECT (unfocused Client B presenting a valid recent seat input serial owned by A):
        //    must be rejected -> urgent, no focus steal.
        let fresh_serial = SERIAL_COUNTER.next_serial();
        state.record_input_serial(fresh_serial, cid_a.clone(), Instant::now());
        let tok_unfocused = c_b
            .activation
            .as_ref()
            .expect("act B")
            .get_activation_token(&qh_b, ());
        tok_unfocused.set_serial(u32::from(fresh_serial), c_b.seat.as_ref().expect("seat B"));
        tok_unfocused.set_surface(&surf_b);
        tok_unfocused.commit();
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_b, &mut q_b, &mut c_b)],
        );
        let unfoc_str = c_b.tokens.pop().expect("unfocused token");
        c_b.activation
            .as_ref()
            .expect("act B")
            .activate(unfoc_str, &surf_b);
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_b, &mut q_b, &mut c_b)],
        );
        assert_eq!(state.core.active_workspace(), 1);
        assert_eq!(state.core.focused_window(), Some(w1));
        assert!(state.core.window(w2).expect("w2").urgent);
        state.dispatch(Action::SetUrgent {
            id: w2,
            urgent: false,
        });

        // 3b. REJECT (cross-client serial theft via pointer hover): even if pointer focus hovers
        //     over Client B's surface while Client A owns `fresh_serial`, submitting Client A's
        //     serial from Client B MUST still be rejected and marked urgent (never steal focus).
        let w2_server_surf = state
            .windows
            .get(&w2)
            .and_then(|w| match w {
                ManagedWindow::Wayland(t) => Some(t.wl_surface().clone()),
                ManagedWindow::X11(_) => None,
            })
            .expect("w2 server surface");
        let pointer_handle = state.pointer.clone();
        let hover_serial = SERIAL_COUNTER.next_serial();
        pointer_handle.motion(
            &mut state,
            Some((FocusTarget::Wayland(w2_server_surf), (0.0, 0.0).into())),
            &MotionEvent {
                location: (10.0, 10.0).into(),
                serial: hover_serial,
                time: 10,
            },
        );
        pointer_handle.frame(&mut state);
        let tok_stolen = c_b
            .activation
            .as_ref()
            .expect("act B")
            .get_activation_token(&qh_b, ());
        tok_stolen.set_serial(u32::from(fresh_serial), c_b.seat.as_ref().expect("seat B"));
        tok_stolen.set_surface(&surf_b);
        tok_stolen.commit();
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_b, &mut q_b, &mut c_b)],
        );
        let stolen_str = c_b.tokens.pop().expect("stolen-serial token");
        let stolen_verdict = state
            .xdg_activation_state
            .data_for_token(&XdgActivationToken::from(stolen_str.clone()))
            .and_then(|d| d.user_data.get::<ActivationTokenVerdict>())
            .copied();
        assert_eq!(
            stolen_verdict,
            Some(ActivationTokenVerdict { trusted: false }),
            "hovered Client B submitting Client A's serial must receive trusted=false"
        );
        c_b.activation
            .as_ref()
            .expect("act B")
            .activate(stolen_str, &surf_b);
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_b, &mut q_b, &mut c_b)],
        );
        assert_eq!(state.core.active_workspace(), 1);
        assert_eq!(state.core.focused_window(), Some(w1));
        assert!(state.core.window(w2).expect("w2").urgent);
        state.dispatch(Action::SetUrgent {
            id: w2,
            urgent: false,
        });
        // Clear pointer hover before proceeding.
        pointer_handle.motion(
            &mut state,
            None,
            &MotionEvent {
                location: (0.0, 0.0).into(),
                serial: SERIAL_COUNTER.next_serial(),
                time: 11,
            },
        );
        pointer_handle.frame(&mut state);

        // 4. ACCEPT (focused Client A presenting a valid recent seat input serial):
        //    switches to ws 2 and focuses w2!
        let tok_valid = c_a
            .activation
            .as_ref()
            .expect("act A")
            .get_activation_token(&qh_a, ());
        tok_valid.set_serial(u32::from(fresh_serial), c_a.seat.as_ref().expect("seat A"));
        tok_valid.set_surface(&surf_a);
        tok_valid.commit();
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_a, &mut q_a, &mut c_a)],
        );
        let valid_str = c_a.tokens.pop().expect("valid token");
        let valid_verdict = state
            .xdg_activation_state
            .data_for_token(&XdgActivationToken::from(valid_str.clone()))
            .and_then(|d| d.user_data.get::<ActivationTokenVerdict>())
            .copied();
        assert_eq!(
            valid_verdict,
            Some(ActivationTokenVerdict { trusted: true })
        );
        c_b.activation
            .as_ref()
            .expect("act B")
            .activate(valid_str.clone(), &surf_b);
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_b, &mut q_b, &mut c_b)],
        );
        assert_eq!(state.core.active_workspace(), 2);
        assert_eq!(state.core.focused_window(), Some(w2));

        // 5. SINGLE-USE REPLAY: switch back to ws 1 and replay `valid_str` -> ignored!
        state.dispatch(Action::SwitchWorkspace(1));
        state.dispatch(Action::FocusWindow { id: w1 });
        c_b.activation
            .as_ref()
            .expect("act B")
            .activate(valid_str, &surf_b);
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_b, &mut q_b, &mut c_b)],
        );
        assert_eq!(state.core.active_workspace(), 1);
        assert_eq!(state.core.focused_window(), Some(w1));
        assert!(!state.core.window(w2).expect("w2").urgent);

        // 6. ACCEPT (trusted shell without serial): switches to ws 2 and focuses w2!
        let tok_shell = c_sh
            .activation
            .as_ref()
            .expect("act shell")
            .get_activation_token(&qh_sh, ());
        tok_shell.commit();
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_sh, &mut q_sh, &mut c_sh)],
        );
        let shell_str = c_sh.tokens.pop().expect("shell token");
        c_b.activation
            .as_ref()
            .expect("act B")
            .activate(shell_str, &surf_b);
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_b, &mut q_b, &mut c_b)],
        );
        assert_eq!(state.core.active_workspace(), 2);
        assert_eq!(state.core.focused_window(), Some(w2));

        // 7. ACCEPT (compositor external token via `mint_external_activation_token`):
        state.dispatch(Action::SwitchWorkspace(1));
        state.dispatch(Action::FocusWindow { id: w1 });
        let ext_token = state.mint_external_activation_token(Some("org.example.App".to_owned()));
        c_b.activation
            .as_ref()
            .expect("act B")
            .activate(ext_token, &surf_b);
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_b, &mut q_b, &mut c_b)],
        );
        assert_eq!(state.core.active_workspace(), 2);
        assert_eq!(state.core.focused_window(), Some(w2));

        // 8. REJECT (stale token older than MAX_ACTIVATION_TOKEN_AGE): marks w2 urgent!
        state.dispatch(Action::SwitchWorkspace(1));
        state.dispatch(Action::FocusWindow { id: w1 });
        let stale_data = XdgActivationTokenData {
            timestamp: Instant::now()
                .checked_sub(MAX_ACTIVATION_TOKEN_AGE + Duration::from_secs(2))
                .expect("stale timestamp"),
            ..XdgActivationTokenData::default()
        };
        let stale_tok = state
            .xdg_activation_state
            .create_external_token(stale_data)
            .0
            .as_str()
            .to_owned();
        c_b.activation
            .as_ref()
            .expect("act B")
            .activate(stale_tok, &surf_b);
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_b, &mut q_b, &mut c_b)],
        );
        assert_eq!(state.core.active_workspace(), 1);
        assert_eq!(state.core.focused_window(), Some(w1));
        assert!(state.core.window(w2).expect("w2").urgent);
        state.dispatch(Action::SetUrgent {
            id: w2,
            urgent: false,
        });

        // 9. SESSION LOCK RESPECT: external token while locked must NOT switch workspace or focus.
        state.dispatch(Action::LockSession);
        assert!(state.core.is_locked());
        let lock_ext_tok = state.mint_external_activation_token(None);
        c_b.activation
            .as_ref()
            .expect("act B")
            .activate(lock_ext_tok.clone(), &surf_b);
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_b, &mut q_b, &mut c_b)],
        );
        assert_eq!(state.core.active_workspace(), 1);
        assert_eq!(state.core.focused_window(), None);
        assert!(
            state
                .xdg_activation_state
                .data_for_token(&XdgActivationToken::from(lock_ext_tok))
                .is_none(),
            "token used while locked must still be consumed"
        );
        state.dispatch(Action::SessionUnlocked);
        assert_eq!(state.core.active_workspace(), 1);
        assert_eq!(state.core.focused_window(), Some(w1));

        // 10. QUOTAS & ANTI-STARVATION:
        //     (a) Single client spamming untrusted tokens is bounded to MAX_ACTIVATION_TOKENS_PER_CLIENT.
        //     (b) Multi-client 128-token untrusted flood is bounded to MAX_UNTRUSTED_ACTIVATION_TOKENS
        //         and NEVER evicts a SpawnProcess external token or starves focused Client A.
        //     (c) Even when the full MAX_ACTIVATION_TOKENS (128) pool is saturated, focused Client A,
        //         trusted shell, and mint_external_activation_token all evict oldest untrusted
        //         tokens first while preserving the SpawnProcess external token.
        state.xdg_activation_state.retain_tokens(|_, _| false);
        let protected_ext = state.mint_external_activation_token(Some("org.kylver.App".to_owned()));

        // (a) Single spamming client (Client B) capped at MAX_ACTIVATION_TOKENS_PER_CLIENT (16).
        for _ in 0..(MAX_ACTIVATION_TOKENS_PER_CLIENT + 12) {
            let tok = c_b
                .activation
                .as_ref()
                .expect("act B")
                .get_activation_token(&qh_b, ());
            tok.commit();
        }
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_b, &mut q_b, &mut c_b)],
        );
        assert_eq!(
            state.xdg_activation_state.tokens().count(),
            1 + MAX_ACTIVATION_TOKENS_PER_CLIENT,
            "single regular client must be capped at MAX_ACTIVATION_TOKENS_PER_CLIENT plus external token"
        );
        assert!(
            state
                .xdg_activation_state
                .data_for_token(&XdgActivationToken::from(protected_ext.clone()))
                .is_some(),
            "single-client spam must never evict SpawnProcess external token"
        );

        // (b) 8 additional untrusted spamming clients x 16 = 128 more untrusted tokens ->
        //     total untrusted tokens capped at MAX_UNTRUSTED_ACTIVATION_TOKENS (64).
        let mut flood_clients = Vec::new();
        for _ in 0..8 {
            let (_, conn_f, mut q_f, mut c_f) =
                connect_client(&mut dh, &mut display, &mut state, ClientState::default());
            let qh_f = q_f.handle();
            for _ in 0..MAX_ACTIVATION_TOKENS_PER_CLIENT {
                let tok = c_f
                    .activation
                    .as_ref()
                    .expect("act flood")
                    .get_activation_token(&qh_f, ());
                tok.commit();
            }
            pump(
                &mut display,
                &mut state,
                &mut [(&conn_f, &mut q_f, &mut c_f)],
            );
            flood_clients.push((conn_f, q_f, c_f));
        }
        let untrusted_after_flood = state
            .xdg_activation_state
            .tokens()
            .filter(|(_, d)| KylverState::token_is_untrusted_client(d))
            .count();
        assert_eq!(
            untrusted_after_flood, MAX_UNTRUSTED_ACTIVATION_TOKENS,
            "coordinated untrusted flood must be capped at MAX_UNTRUSTED_ACTIVATION_TOKENS"
        );
        assert!(
            state
                .xdg_activation_state
                .data_for_token(&XdgActivationToken::from(protected_ext.clone()))
                .is_some(),
            "coordinated 128-token untrusted flood must never evict SpawnProcess external token"
        );

        // (c) Saturate the remaining slots with trusted shell tokens so the pool hits 128,
        //     then verify focused Client A with a valid serial AND trusted shell AND
        //     mint_external_activation_token all succeed by evicting untrusted tokens first.
        while state.xdg_activation_state.tokens().count() < MAX_ACTIVATION_TOKENS {
            let tok = c_sh
                .activation
                .as_ref()
                .expect("act shell")
                .get_activation_token(&qh_sh, ());
            tok.commit();
            pump(
                &mut display,
                &mut state,
                &mut [(&conn_sh, &mut q_sh, &mut c_sh)],
            );
        }
        assert_eq!(
            state.xdg_activation_state.tokens().count(),
            MAX_ACTIVATION_TOKENS
        );

        let flood_serial_a = SERIAL_COUNTER.next_serial();
        state.record_input_serial(flood_serial_a, cid_a.clone(), Instant::now());
        let tok_focused_at_cap = c_a
            .activation
            .as_ref()
            .expect("act A")
            .get_activation_token(&qh_a, ());
        tok_focused_at_cap.set_serial(
            u32::from(flood_serial_a),
            c_a.seat.as_ref().expect("seat A"),
        );
        tok_focused_at_cap.set_surface(&surf_a);
        tok_focused_at_cap.commit();
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_a, &mut q_a, &mut c_a)],
        );
        let focused_cap_str = c_a.tokens.pop().expect("focused client A token at cap");
        assert_eq!(
            state.xdg_activation_state.tokens().count(),
            MAX_ACTIVATION_TOKENS
        );
        assert_eq!(
            state
                .xdg_activation_state
                .data_for_token(&XdgActivationToken::from(focused_cap_str))
                .and_then(|d| d.user_data.get::<ActivationTokenVerdict>())
                .copied(),
            Some(ActivationTokenVerdict { trusted: true }),
            "focused regular client must not be starved by untrusted flood at global cap"
        );
        assert!(
            state
                .xdg_activation_state
                .data_for_token(&XdgActivationToken::from(protected_ext.clone()))
                .is_some(),
            "focused client eviction must evict untrusted tokens before SpawnProcess external tokens"
        );

        let second_ext = state.mint_external_activation_token(Some("org.kylver.Second".to_owned()));
        assert_eq!(
            state.xdg_activation_state.tokens().count(),
            MAX_ACTIVATION_TOKENS
        );
        assert!(
            state
                .xdg_activation_state
                .data_for_token(&XdgActivationToken::from(second_ext))
                .is_some()
        );
        assert!(
            state
                .xdg_activation_state
                .data_for_token(&XdgActivationToken::from(protected_ext.clone()))
                .is_some(),
            "mint_external_activation_token must evict untrusted tokens before existing external tokens"
        );

        let tok_shell_at_cap = c_sh
            .activation
            .as_ref()
            .expect("act shell")
            .get_activation_token(&qh_sh, ());
        tok_shell_at_cap.commit();
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_sh, &mut q_sh, &mut c_sh)],
        );
        let shell_cap_str = c_sh.tokens.pop().expect("shell token at cap");
        assert_eq!(
            state.xdg_activation_state.tokens().count(),
            MAX_ACTIVATION_TOKENS
        );
        assert!(
            state
                .xdg_activation_state
                .data_for_token(&XdgActivationToken::from(shell_cap_str))
                .is_some(),
            "trusted shell token must evict oldest untrusted token when pool is saturated"
        );
        assert!(
            state
                .xdg_activation_state
                .data_for_token(&XdgActivationToken::from(protected_ext))
                .is_some()
        );
        drop(flood_clients);
    }

    #[derive(Default)]
    struct DesktopProtoClient {
        compositor: Option<wayland_client::protocol::wl_compositor::WlCompositor>,
        wm_base: Option<wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase>,
        wm_dialog:
            Option<wayland_protocols::xdg::dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1>,
        system_bell: Option<
            wayland_protocols::xdg::system_bell::v1::client::xdg_system_bell_v1::XdgSystemBellV1,
        >,
        configure_count: usize,
        last_size: (i32, i32),
        last_states: Vec<u32>,
    }

    impl wayland_client::Dispatch<wayland_client::protocol::wl_registry::WlRegistry, ()>
        for DesktopProtoClient
    {
        fn event(
            state: &mut Self,
            registry: &wayland_client::protocol::wl_registry::WlRegistry,
            event: wayland_client::protocol::wl_registry::Event,
            (): &(),
            _: &wayland_client::Connection,
            qh: &wayland_client::QueueHandle<Self>,
        ) {
            if let wayland_client::protocol::wl_registry::Event::Global {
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
                    "xdg_wm_dialog_v1" => {
                        state.wm_dialog = Some(registry.bind(name, version.min(1), qh, ()));
                    }
                    "xdg_system_bell_v1" => {
                        state.system_bell = Some(registry.bind(name, version.min(1), qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }
    impl wayland_client::Dispatch<wayland_client::protocol::wl_compositor::WlCompositor, ()>
        for DesktopProtoClient
    {
        fn event(
            _: &mut Self,
            _: &wayland_client::protocol::wl_compositor::WlCompositor,
            _: wayland_client::protocol::wl_compositor::Event,
            (): &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }
    impl wayland_client::Dispatch<wayland_client::protocol::wl_surface::WlSurface, ()>
        for DesktopProtoClient
    {
        fn event(
            _: &mut Self,
            _: &wayland_client::protocol::wl_surface::WlSurface,
            _: wayland_client::protocol::wl_surface::Event,
            (): &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }
    impl wayland_client::Dispatch<wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase, ()>
        for DesktopProtoClient
    {
        fn event(
            _: &mut Self,
            wm_base: &wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase,
            event: wayland_protocols::xdg::shell::client::xdg_wm_base::Event,
            (): &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
            if let wayland_protocols::xdg::shell::client::xdg_wm_base::Event::Ping { serial } =
                event
            {
                wm_base.pong(serial);
            }
        }
    }
    impl
        wayland_client::Dispatch<wayland_protocols::xdg::shell::client::xdg_surface::XdgSurface, ()>
        for DesktopProtoClient
    {
        fn event(
            state: &mut Self,
            xdg_surf: &wayland_protocols::xdg::shell::client::xdg_surface::XdgSurface,
            event: wayland_protocols::xdg::shell::client::xdg_surface::Event,
            (): &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
            if let wayland_protocols::xdg::shell::client::xdg_surface::Event::Configure { serial } =
                event
            {
                xdg_surf.ack_configure(serial);
                state.configure_count += 1;
            }
        }
    }
    impl
        wayland_client::Dispatch<
            wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel,
            (),
        > for DesktopProtoClient
    {
        fn event(
            state: &mut Self,
            _: &wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel,
            event: wayland_protocols::xdg::shell::client::xdg_toplevel::Event,
            (): &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
            if let wayland_protocols::xdg::shell::client::xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } = event
            {
                state.last_size = (width, height);
                state.last_states = states
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(u32::from_ne_bytes)
                    .collect();
            }
        }
    }
    impl
        wayland_client::Dispatch<
            wayland_protocols::xdg::dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1,
            (),
        > for DesktopProtoClient
    {
        fn event(
            _: &mut Self,
            _: &wayland_protocols::xdg::dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1,
            _: wayland_protocols::xdg::dialog::v1::client::xdg_wm_dialog_v1::Event,
            (): &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }
    impl
        wayland_client::Dispatch<
            wayland_protocols::xdg::dialog::v1::client::xdg_dialog_v1::XdgDialogV1,
            (),
        > for DesktopProtoClient
    {
        fn event(
            _: &mut Self,
            _: &wayland_protocols::xdg::dialog::v1::client::xdg_dialog_v1::XdgDialogV1,
            _: wayland_protocols::xdg::dialog::v1::client::xdg_dialog_v1::Event,
            (): &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }
    impl
        wayland_client::Dispatch<
            wayland_protocols::xdg::system_bell::v1::client::xdg_system_bell_v1::XdgSystemBellV1,
            (),
        > for DesktopProtoClient
    {
        fn event(
            _: &mut Self,
            _: &wayland_protocols::xdg::system_bell::v1::client::xdg_system_bell_v1::XdgSystemBellV1,
            _: wayland_protocols::xdg::system_bell::v1::client::xdg_system_bell_v1::Event,
            (): &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }

    fn pump_desktop_proto(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        conn: &wayland_client::Connection,
        queue: &mut wayland_client::EventQueue<DesktopProtoClient>,
        client: &mut DesktopProtoClient,
    ) {
        for _ in 0..5 {
            let _ = conn.flush();
            display.dispatch_clients(state).expect("dispatch server");
            display.flush_clients().expect("flush server");
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(client).expect("dispatch client");
        }
    }

    #[test]
    fn wayland_toplevel_maximize_and_unmaximize_configure_state_and_restore_rect() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-wayland-maximize-test".to_owned(),
            Size::new(1600, 900),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        state.dispatch(Action::SetTopInset(36));

        let (srv, cli) = UnixStream::pair().expect("pair");
        let _server_client = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = wayland_client::Connection::from_socket(cli).expect("connect");
        let mut queue = conn.new_event_queue::<DesktopProtoClient>();
        let qh = queue.handle();
        let mut client = DesktopProtoClient::default();
        let _reg = conn.display().get_registry(&qh, ());
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let surf = compositor.create_surface(&qh, ());
        let xdg_surf = wm_base.get_xdg_surface(&surf, &qh, ());
        let toplevel = xdg_surf.get_toplevel(&qh, ());
        surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

        let win_id = *state.windows.keys().next().expect("toplevel registered");
        let original_rect = Rect::new(180.0, 120.0, 640.0, 420.0);
        state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: original_rect,
        });
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

        let maximized_state_code = u32::from(xdg_toplevel::State::Maximized);
        assert!(!client.last_states.contains(&maximized_state_code));

        // Client requests `xdg_toplevel::set_maximized`.
        let cfg_before = client.configure_count;
        toplevel.set_maximized();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

        let win = state.core.window(win_id).expect("win");
        assert!(win.maximized);
        assert_eq!(win.pre_maximize_floating_rect, Some(original_rect));
        assert_eq!(win.desired_pose.rect, Rect::new(0.0, 36.0, 1600.0, 864.0));
        assert!(client.configure_count > cfg_before);
        assert!(
            client.last_states.contains(&maximized_state_code),
            "xdg_toplevel::configure must advertise State::Maximized"
        );
        // Titlebar SSD insets remain reserved on maximized floating windows.
        let insets = crate::ssd_input::desired_window_content_insets(
            &state,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        assert!(
            insets.top > 0.0,
            "maximized floating window must retain titlebar inset"
        );
        assert_eq!(
            client.last_size,
            (
                (1600.0 - insets.left - insets.right).round() as i32,
                (864.0 - insets.top - insets.bottom).round() as i32,
            )
        );

        // Redundant `set_maximized` MUST still send a configure (xdg-shell contract) without
        // clobbering `pre_maximize_floating_rect`.
        let cfg_redundant = client.configure_count;
        toplevel.set_maximized();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            client.configure_count > cfg_redundant,
            "redundant maximize_request must still emit xdg_surface::configure"
        );
        assert_eq!(
            state
                .core
                .window(win_id)
                .expect("win")
                .pre_maximize_floating_rect,
            Some(original_rect)
        );

        // Client requests `xdg_toplevel::unset_maximized` -> restores original floating rect.
        let cfg_unmax = client.configure_count;
        toplevel.unset_maximized();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

        let restored = state.core.window(win_id).expect("win");
        assert!(!restored.maximized);
        assert_eq!(restored.pre_maximize_floating_rect, None);
        assert_eq!(restored.desired_pose.rect, original_rect);
        assert!(client.configure_count > cfg_unmax);
        assert!(
            !client.last_states.contains(&maximized_state_code),
            "unmaximized configure must clear State::Maximized"
        );

        // Redundant `unset_maximized` MUST still send a configure.
        let cfg_redundant_unmax = client.configure_count;
        toplevel.unset_maximized();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            client.configure_count > cfg_redundant_unmax,
            "redundant unmaximize_request must still emit xdg_surface::configure"
        );
    }

    #[test]
    fn wayland_toplevel_stash_suspend_single_resume_configure_and_wake_before_close() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-wayland-stash-suspend-test".to_owned(),
            Size::new(1600, 900),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        let (srv, cli) = UnixStream::pair().expect("pair");
        let _server_client = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = wayland_client::Connection::from_socket(cli).expect("connect");
        let mut queue = conn.new_event_queue::<DesktopProtoClient>();
        let qh = queue.handle();
        let mut client = DesktopProtoClient::default();
        let _reg = conn.display().get_registry(&qh, ());
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let surf = compositor.create_surface(&qh, ());
        let xdg_surf = wm_base.get_xdg_surface(&surf, &qh, ());
        let _toplevel = xdg_surf.get_toplevel(&qh, ());
        surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

        let win_id = *state.windows.keys().next().expect("toplevel registered");
        let suspended_code = u32::from(xdg_toplevel::State::Suspended);
        let activated_code = u32::from(xdg_toplevel::State::Activated);
        assert!(!client.last_states.contains(&suspended_code));
        assert!(client.last_states.contains(&activated_code));

        // 1. Stash sends xdg_toplevel::State::Suspended and clears Activated.
        state.dispatch(Action::StashFocused);
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(state.core.is_window_stashed(win_id));
        assert!(
            client.last_states.contains(&suspended_code),
            "stashing must advertise xdg_toplevel::State::Suspended"
        );
        assert!(
            !client.last_states.contains(&activated_code),
            "stashing must clear xdg_toplevel::State::Activated"
        );

        // 2. Unstash sends a SINGLE combined configure (clearing Suspended + restoring Activated),
        //    never a redundant intermediate configure.
        let cfg_before_unstash = client.configure_count;
        state.dispatch(Action::UnstashWindow {
            id: win_id,
            target_workspace: 1,
        });
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(
            client.configure_count,
            cfg_before_unstash + 1,
            "unstashing must coalesce ResumeStashedWindow and ConfigureWindow into one configure"
        );
        assert!(!client.last_states.contains(&suspended_code));
        assert!(client.last_states.contains(&activated_code));

        // 3. Re-stash and close_window: clears State::Suspended before sending xdg_toplevel::close!
        state.dispatch(Action::StashFocused);
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(client.last_states.contains(&suspended_code));

        let cfg_before_close = client.configure_count;
        assert!(state.close_window(win_id));
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            client.configure_count > cfg_before_close,
            "closing a stashed Wayland window must emit a wake configure clearing Suspended"
        );
        assert!(
            !client.last_states.contains(&suspended_code),
            "closing a stashed Wayland window must clear xdg_toplevel::State::Suspended first"
        );
    }

    #[test]
    fn overview_close_save_changes_modal_rescue_unstashes_parent_and_focuses_dialog_via_set_parent_and_activation()
     {
        use wayland_client::protocol::{wl_compositor, wl_registry, wl_surface};
        use wayland_protocols::xdg::{
            activation::v1::client::{
                xdg_activation_token_v1::{self, XdgActivationTokenV1},
                xdg_activation_v1::{self, XdgActivationV1},
            },
            shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
        };

        #[derive(Default)]
        struct RescueClient {
            compositor: Option<wl_compositor::WlCompositor>,
            wm_base: Option<xdg_wm_base::XdgWmBase>,
            activation: Option<XdgActivationV1>,
            tokens: Vec<String>,
        }

        impl wayland_client::Dispatch<wl_registry::WlRegistry, ()> for RescueClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                _: &(),
                _: &wayland_client::Connection,
                qh: &wayland_client::QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(registry.bind(name, version.min(5), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                        }
                        "xdg_activation_v1" => {
                            state.activation = Some(registry.bind(name, 1, qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl wayland_client::Dispatch<wl_compositor::WlCompositor, ()> for RescueClient {
            fn event(
                _: &mut Self,
                _: &wl_compositor::WlCompositor,
                _: wl_compositor::Event,
                _: &(),
                _: &wayland_client::Connection,
                _: &wayland_client::QueueHandle<Self>,
            ) {
            }
        }
        impl wayland_client::Dispatch<wl_surface::WlSurface, ()> for RescueClient {
            fn event(
                _: &mut Self,
                _: &wl_surface::WlSurface,
                _: wl_surface::Event,
                _: &(),
                _: &wayland_client::Connection,
                _: &wayland_client::QueueHandle<Self>,
            ) {
            }
        }
        impl wayland_client::Dispatch<xdg_wm_base::XdgWmBase, ()> for RescueClient {
            fn event(
                _: &mut Self,
                wm: &xdg_wm_base::XdgWmBase,
                ev: xdg_wm_base::Event,
                _: &(),
                _: &wayland_client::Connection,
                _: &wayland_client::QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = ev {
                    wm.pong(serial);
                }
            }
        }
        impl wayland_client::Dispatch<xdg_surface::XdgSurface, ()> for RescueClient {
            fn event(
                _: &mut Self,
                surf: &xdg_surface::XdgSurface,
                ev: xdg_surface::Event,
                _: &(),
                _: &wayland_client::Connection,
                _: &wayland_client::QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = ev {
                    surf.ack_configure(serial);
                }
            }
        }
        impl wayland_client::Dispatch<xdg_toplevel::XdgToplevel, ()> for RescueClient {
            fn event(
                _: &mut Self,
                _: &xdg_toplevel::XdgToplevel,
                _: xdg_toplevel::Event,
                _: &(),
                _: &wayland_client::Connection,
                _: &wayland_client::QueueHandle<Self>,
            ) {
            }
        }
        impl wayland_client::Dispatch<XdgActivationV1, ()> for RescueClient {
            fn event(
                _: &mut Self,
                _: &XdgActivationV1,
                _: xdg_activation_v1::Event,
                _: &(),
                _: &wayland_client::Connection,
                _: &wayland_client::QueueHandle<Self>,
            ) {
            }
        }
        impl wayland_client::Dispatch<XdgActivationTokenV1, ()> for RescueClient {
            fn event(
                state: &mut Self,
                _: &XdgActivationTokenV1,
                ev: xdg_activation_token_v1::Event,
                _: &(),
                _: &wayland_client::Connection,
                _: &wayland_client::QueueHandle<Self>,
            ) {
                if let xdg_activation_token_v1::Event::Done { token } = ev {
                    state.tokens.push(token);
                }
            }
        }

        let pump_rescue = |display: &mut Display<KylverState>,
                           state: &mut KylverState,
                           conn: &wayland_client::Connection,
                           queue: &mut wayland_client::EventQueue<RescueClient>,
                           client: &mut RescueClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(guard) = conn.prepare_read() {
                    let _ = guard.read();
                }
                let _ = queue.dispatch_pending(client);
            }
        };

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-close-rescue-test".to_owned(),
            Size::new(1600, 900),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (srv, cli) = std::os::unix::net::UnixStream::pair().expect("socketpair");
        display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = wayland_client::Connection::from_socket(cli).expect("connect");
        let mut queue = conn.new_event_queue::<RescueClient>();
        let qh = queue.handle();
        let mut client = RescueClient::default();
        let _reg = conn.display().get_registry(&qh, ());
        pump_rescue(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let activation = client.activation.clone().expect("xdg_activation_v1");

        // --- Scenario A: Stashed window responds to overview close with a `set_parent` modal ---
        let parent_surf = compositor.create_surface(&qh, ());
        let parent_xdg = wm_base.get_xdg_surface(&parent_surf, &qh, ());
        let parent_tl = parent_xdg.get_toplevel(&qh, ());
        parent_surf.commit();
        pump_rescue(&mut display, &mut state, &conn, &mut queue, &mut client);

        let parent_id = *state.windows.keys().next().expect("parent window");
        state.dispatch(Action::StashFocused);
        assert!(state.core.is_window_stashed(parent_id));

        state.dispatch(Action::OpenOverview);
        assert!(state.core.is_overview_active());
        assert!(state.close_window(parent_id));
        pump_rescue(&mut display, &mut state, &conn, &mut queue, &mut client);

        // Client opens a "Save changes?" transient child with `xdg_toplevel::set_parent`.
        let modal_surf = compositor.create_surface(&qh, ());
        let modal_xdg = wm_base.get_xdg_surface(&modal_surf, &qh, ());
        let modal_tl = modal_xdg.get_toplevel(&qh, ());
        modal_tl.set_parent(Some(&parent_tl));
        modal_surf.commit();
        pump_rescue(&mut display, &mut state, &conn, &mut queue, &mut client);

        let modal_id = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != parent_id)
            .expect("modal window");
        assert!(
            !state.core.is_overview_active(),
            "close-triggered Save Changes modal must exit overview automatically"
        );
        assert!(
            !state.core.is_window_stashed(parent_id),
            "parent window must be unstashed automatically when rescuing its Save Changes modal"
        );
        assert_eq!(
            state.core.focused_window(),
            Some(modal_id),
            "Save Changes modal dialog must receive focus immediately"
        );

        // --- Scenario B: Off-workspace window on WS 2 responds to overview close via xdg_activation_v1 ---
        state.dispatch(Action::SwitchWorkspace(2));
        let doc_surf = compositor.create_surface(&qh, ());
        let doc_xdg = wm_base.get_xdg_surface(&doc_surf, &qh, ());
        let _doc_tl = doc_xdg.get_toplevel(&qh, ());
        doc_surf.commit();
        pump_rescue(&mut display, &mut state, &conn, &mut queue, &mut client);

        let doc_id = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != parent_id && id != modal_id)
            .expect("doc window on WS 2");
        assert_eq!(state.core.window(doc_id).expect("doc").workspace, 2);

        // Switch back to WS 1, open overview, and close the off-workspace WS 2 window.
        state.dispatch(Action::SwitchWorkspace(1));
        state.dispatch(Action::OpenOverview);
        assert!(state.core.is_overview_active());
        assert!(state.close_window(doc_id));
        pump_rescue(&mut display, &mut state, &conn, &mut queue, &mut client);

        // Client fires an unserialed xdg_activation_v1 request on `doc_surf`.
        let tok_obj = activation.get_activation_token(&qh, ());
        tok_obj.commit();
        pump_rescue(&mut display, &mut state, &conn, &mut queue, &mut client);
        let token_str = client.tokens.pop().expect("activation token");
        activation.activate(token_str, &doc_surf);
        pump_rescue(&mut display, &mut state, &conn, &mut queue, &mut client);

        assert!(
            !state.core.is_overview_active(),
            "close-triggered xdg_activation_v1 rescue must exit overview"
        );
        assert_eq!(
            state.core.active_workspace(),
            2,
            "overview rescue must land directly on the closed window's workspace"
        );
        assert_eq!(
            state.core.focused_window(),
            Some(doc_id),
            "rescued off-workspace window must receive focus"
        );
    }

    #[test]
    fn stash_hybrid_freeze_sync_activity_snapshot_explicit_sync_and_second_window_thaw_e2e() {
        use kylver_protocol::ipc::ActivitySnapshot;
        use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
            self as ClientShellMgrMod, KylverShellManagerV1 as ClientShellMgr,
        };
        use std::os::fd::BorrowedFd;
        use std::sync::Mutex as StdMutex;
        use wayland_client::protocol::wl_registry;

        struct RecordingFreezer {
            unit_for_pid: HashMap<u32, String>,
            frozen: Arc<StdMutex<Vec<String>>>,
            thawed: Arc<StdMutex<Vec<String>>>,
        }

        impl crate::stash::UnitFreezer for RecordingFreezer {
            fn resolve_unit_for_pidfd(&self, _pidfd: BorrowedFd<'_>, pid: u32) -> Option<String> {
                self.unit_for_pid.get(&pid).cloned()
            }
            fn freeze_unit(&mut self, unit: &str) -> Result<(), String> {
                self.frozen.lock().expect("lock").push(unit.to_owned());
                Ok(())
            }
            fn thaw_unit(&mut self, unit: &str) -> Result<(), String> {
                self.thawed.lock().expect("lock").push(unit.to_owned());
                Ok(())
            }
        }

        #[derive(Default)]
        struct ShellV6Client {
            manager: Option<ClientShellMgr>,
        }

        impl wayland_client::Dispatch<wl_registry::WlRegistry, ()> for ShellV6Client {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                ev: wl_registry::Event,
                _: &(),
                _: &wayland_client::Connection,
                qh: &wayland_client::QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                    && interface == "kylver_shell_manager_v1"
                {
                    assert_eq!(version, 6, "compositor must advertise kylver_shell_v1 v6");
                    state.manager = Some(registry.bind(name, 6, qh, ()));
                }
            }
        }
        impl wayland_client::Dispatch<ClientShellMgr, ()> for ShellV6Client {
            fn event(
                _: &mut Self,
                _: &ClientShellMgr,
                _: ClientShellMgrMod::Event,
                _: &(),
                _: &wayland_client::Connection,
                _: &wayland_client::QueueHandle<Self>,
            ) {
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-stash-v6-e2e-test".to_owned(),
            Size::new(1600, 900),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let frozen_log = Arc::new(StdMutex::new(Vec::new()));
        let thawed_log = Arc::new(StdMutex::new(Vec::new()));
        let my_pid = std::process::id();
        let mut unit_for_pid = HashMap::new();
        unit_for_pid.insert(my_pid, "app-editor-1.scope".to_owned());
        state.stash.set_freezer(Box::new(RecordingFreezer {
            unit_for_pid,
            frozen: Arc::clone(&frozen_log),
            thawed: Arc::clone(&thawed_log),
        }));

        // Connect trusted shell client (v6) and regular app client.
        let (srv_sh, cli_sh) = std::os::unix::net::UnixStream::pair().expect("shell pair");
        display
            .handle()
            .insert_client(srv_sh, Arc::new(ClientState::trusted_shell()))
            .expect("insert shell");
        let conn_sh = wayland_client::Connection::from_socket(cli_sh).expect("shell conn");
        let mut q_sh = conn_sh.new_event_queue::<ShellV6Client>();
        let qh_sh = q_sh.handle();
        let mut shell_client = ShellV6Client::default();
        let _reg_sh = conn_sh.display().get_registry(&qh_sh, ());

        let (srv_app, cli_app) = std::os::unix::net::UnixStream::pair().expect("app pair");
        display
            .handle()
            .insert_client(srv_app, Arc::new(ClientState::default()))
            .expect("insert app");
        let conn_app = wayland_client::Connection::from_socket(cli_app).expect("app conn");
        let mut q_app = conn_app.new_event_queue::<DesktopProtoClient>();
        let qh_app = q_app.handle();
        let mut app_client = DesktopProtoClient::default();
        let _reg_app = conn_app.display().get_registry(&qh_app, ());

        let pump_both = |display: &mut Display<KylverState>,
                         state: &mut KylverState,
                         conn_sh: &wayland_client::Connection,
                         q_sh: &mut wayland_client::EventQueue<ShellV6Client>,
                         shell_client: &mut ShellV6Client,
                         conn_app: &wayland_client::Connection,
                         q_app: &mut wayland_client::EventQueue<DesktopProtoClient>,
                         app_client: &mut DesktopProtoClient| {
            for _ in 0..4 {
                let _ = conn_sh.flush();
                let _ = conn_app.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(g) = conn_sh.prepare_read() {
                    let _ = g.read();
                }
                let _ = q_sh.dispatch_pending(shell_client);
                if let Some(g) = conn_app.prepare_read() {
                    let _ = g.read();
                }
                let _ = q_app.dispatch_pending(app_client);
            }
        };

        pump_both(
            &mut display,
            &mut state,
            &conn_sh,
            &mut q_sh,
            &mut shell_client,
            &conn_app,
            &mut q_app,
            &mut app_client,
        );

        let shell_mgr = shell_client.manager.clone().expect("shell v6 manager");
        let compositor = app_client.compositor.clone().expect("wl_compositor");
        let wm_base = app_client.wm_base.clone().expect("xdg_wm_base");

        // Map app window 1 with non-terminal app_id.
        let s1 = compositor.create_surface(&qh_app, ());
        let x1 = wm_base.get_xdg_surface(&s1, &qh_app, ());
        let t1 = x1.get_toplevel(&qh_app, ());
        t1.set_app_id("org.example.editor".to_owned());
        s1.commit();
        pump_both(
            &mut display,
            &mut state,
            &conn_sh,
            &mut q_sh,
            &mut shell_client,
            &conn_app,
            &mut q_app,
            &mut app_client,
        );
        let w1 = *state.windows.keys().next().expect("w1");

        // 1. Before shell sends sync_activity_snapshot, fail-safe holds freeze!
        assert!(!state.stash.is_activity_snapshot_fresh());
        state.dispatch(Action::StashFocused);
        assert!(state.core.is_window_stashed(w1));
        assert!(!state.tick_stash_suspend(Instant::now() + Duration::from_secs(2)));
        assert!(frozen_log.lock().expect("lock").is_empty());

        // 2. Shell sends empty sync_activity_snapshot over kylver_shell_v1 v6, while explicit sync
        //    acquire is unsignaled -> freeze defers until explicit sync signals!
        state.test_unsignaled_sync_windows.insert(w1);
        shell_mgr.sync_activity_snapshot(
            serde_json::to_string(&ActivitySnapshot::default()).expect("json"),
        );
        pump_both(
            &mut display,
            &mut state,
            &conn_sh,
            &mut q_sh,
            &mut shell_client,
            &conn_app,
            &mut q_app,
            &mut app_client,
        );
        assert!(state.stash.is_activity_snapshot_fresh());
        let t_due = Instant::now() + Duration::from_secs(2);
        assert!(!state.tick_stash_suspend(t_due));
        assert!(frozen_log.lock().expect("lock").is_empty());
        assert!(
            state
                .next_stash_freeze_deadline(t_due)
                .is_some_and(|d| d >= Duration::from_millis(crate::stash::FREEZE_DEFER_POLL_MS)),
            "explicit-sync deferral must reschedule >= 50ms later to avoid 100% CPU spin"
        );

        // Explicit sync signals -> after 50ms defer poll window, tick freezes w1's isolated scope!
        state.test_unsignaled_sync_windows.remove(&w1);
        assert!(
            state.tick_stash_suspend(
                t_due + Duration::from_millis(crate::stash::FREEZE_DEFER_POLL_MS)
            )
        );
        assert_eq!(
            state.core.window(w1).expect("w1").stash_suspend_state,
            StashSuspendState::ProcessFrozen
        );
        assert!(!state.should_ping_window(w1));
        assert_eq!(
            frozen_log.lock().expect("lock").as_slice(),
            &["app-editor-1.scope".to_owned()]
        );

        // 3. Shell pushes active_media_pids containing client's kernel-verified PID ->
        //    immediate ThawUnit + StashedExempt + clears State::Suspended!
        shell_mgr.sync_activity_snapshot(
            serde_json::to_string(&ActivitySnapshot {
                active_media_pids: vec![my_pid],
                active_media_app_names: Vec::new(),
                dbus_service_pids: Vec::new(),
            })
            .expect("json"),
        );
        pump_both(
            &mut display,
            &mut state,
            &conn_sh,
            &mut q_sh,
            &mut shell_client,
            &conn_app,
            &mut q_app,
            &mut app_client,
        );
        assert_eq!(
            state.core.window(w1).expect("w1").stash_suspend_state,
            StashSuspendState::StashedExempt
        );
        assert_eq!(thawed_log.lock().expect("lock").len(), 1);
        assert!(state.should_ping_window(w1));

        // 4. Media stops -> re-freezes after grace; then mapping a 2nd window in the same scope
        //    immediately calls ThawUnit and downgrades w1 to WaylandSuspended!
        shell_mgr.sync_activity_snapshot(
            serde_json::to_string(&ActivitySnapshot::default()).expect("json"),
        );
        pump_both(
            &mut display,
            &mut state,
            &conn_sh,
            &mut q_sh,
            &mut shell_client,
            &conn_app,
            &mut q_app,
            &mut app_client,
        );
        assert!(state.tick_stash_suspend(Instant::now() + Duration::from_secs(2)));
        assert_eq!(
            state.core.window(w1).expect("w1").stash_suspend_state,
            StashSuspendState::ProcessFrozen
        );

        let s2 = compositor.create_surface(&qh_app, ());
        let x2 = wm_base.get_xdg_surface(&s2, &qh_app, ());
        let _t2 = x2.get_toplevel(&qh_app, ());
        s2.commit();
        pump_both(
            &mut display,
            &mut state,
            &conn_sh,
            &mut q_sh,
            &mut shell_client,
            &conn_app,
            &mut q_app,
            &mut app_client,
        );
        assert_eq!(
            state.core.window(w1).expect("w1").stash_suspend_state,
            StashSuspendState::WaylandSuspended,
            "mapping a 2nd window in a frozen scope must immediately thaw & downgrade to WaylandSuspended"
        );
        assert_eq!(thawed_log.lock().expect("lock").len(), 2);

        // 5. Shell destroys its manager -> activity snapshot immediately becomes stale (fail-safe).
        shell_mgr.destroy();
        pump_both(
            &mut display,
            &mut state,
            &conn_sh,
            &mut q_sh,
            &mut shell_client,
            &conn_app,
            &mut q_app,
            &mut app_client,
        );
        assert!(
            !state.stash.is_activity_snapshot_fresh(),
            "disconnecting kylver-shell must mark activity snapshot stale to hold new FreezeUnit calls"
        );
    }

    #[test]
    fn stash_per_client_flush_backpressure_and_exact_selection_owner_tracking_and_takeover() {
        use kylver_protocol::ipc::ActivitySnapshot;
        use std::os::fd::BorrowedFd;
        use std::sync::Mutex as StdMutex;
        use wayland_client::protocol::{
            wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source,
            wl_registry, wl_seat, wl_surface,
        };
        use wayland_protocols::wp::primary_selection::zv1::client::{
            zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1,
            zwp_primary_selection_device_v1::{self, ZwpPrimarySelectionDeviceV1},
            zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1,
            zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1,
        };
        use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

        struct RecordingFreezer {
            unit_for_pid: HashMap<u32, String>,
            frozen: Arc<StdMutex<Vec<String>>>,
            thawed: Arc<StdMutex<Vec<String>>>,
        }

        impl crate::stash::UnitFreezer for RecordingFreezer {
            fn resolve_unit_for_pidfd(&self, _pidfd: BorrowedFd<'_>, pid: u32) -> Option<String> {
                self.unit_for_pid.get(&pid).cloned()
            }
            fn resolve_unit_for_activity_pid(&self, _pid: u32) -> Option<String> {
                None
            }
            fn freeze_unit(&mut self, unit: &str) -> Result<(), String> {
                self.frozen.lock().expect("lock").push(unit.to_owned());
                Ok(())
            }
            fn thaw_unit(&mut self, unit: &str) -> Result<(), String> {
                self.thawed.lock().expect("lock").push(unit.to_owned());
                Ok(())
            }
        }

        #[derive(Default)]
        struct SelectionAppClient {
            compositor: Option<wl_compositor::WlCompositor>,
            wm_base: Option<xdg_wm_base::XdgWmBase>,
            seat: Option<wl_seat::WlSeat>,
            data_mgr: Option<wl_data_device_manager::WlDataDeviceManager>,
            primary_mgr: Option<ZwpPrimarySelectionDeviceManagerV1>,
        }

        impl wayland_client::Dispatch<wl_registry::WlRegistry, ()> for SelectionAppClient {
            fn event(
                state: &mut Self,
                reg: &wl_registry::WlRegistry,
                ev: wl_registry::Event,
                _: &(),
                _: &wayland_client::Connection,
                qh: &wayland_client::QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(reg.bind(name, version.min(5), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(reg.bind(name, version.min(6), qh, ()));
                        }
                        "wl_seat" => {
                            state.seat = Some(reg.bind(name, version.min(8), qh, ()));
                        }
                        "wl_data_device_manager" => {
                            state.data_mgr = Some(reg.bind(name, version.min(3), qh, ()));
                        }
                        "zwp_primary_selection_device_manager_v1" => {
                            state.primary_mgr = Some(reg.bind(name, 1, qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        macro_rules! noop_sel_dispatch {
            ($($ty:ty),* $(,)?) => {
                $(
                    impl wayland_client::Dispatch<$ty, ()> for SelectionAppClient {
                        fn event(
                            _: &mut Self,
                            _: &$ty,
                            _: <$ty as wayland_client::Proxy>::Event,
                            _: &(),
                            _: &wayland_client::Connection,
                            _: &wayland_client::QueueHandle<Self>,
                        ) {
                        }
                    }
                )*
            };
        }
        noop_sel_dispatch!(
            wl_compositor::WlCompositor,
            wl_surface::WlSurface,
            wl_seat::WlSeat,
            wl_data_device_manager::WlDataDeviceManager,
            wl_data_source::WlDataSource,
            wl_data_offer::WlDataOffer,
            ZwpPrimarySelectionDeviceManagerV1,
            ZwpPrimarySelectionSourceV1,
            ZwpPrimarySelectionOfferV1,
            xdg_toplevel::XdgToplevel,
        );
        impl wayland_client::Dispatch<wl_data_device::WlDataDevice, ()> for SelectionAppClient {
            fn event(
                _: &mut Self,
                _: &wl_data_device::WlDataDevice,
                _: wl_data_device::Event,
                _: &(),
                _: &wayland_client::Connection,
                _: &wayland_client::QueueHandle<Self>,
            ) {
            }
            wayland_client::event_created_child!(SelectionAppClient, wl_data_device::WlDataDevice, [
                wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
            ]);
        }
        impl wayland_client::Dispatch<ZwpPrimarySelectionDeviceV1, ()> for SelectionAppClient {
            fn event(
                _: &mut Self,
                _: &ZwpPrimarySelectionDeviceV1,
                _: zwp_primary_selection_device_v1::Event,
                _: &(),
                _: &wayland_client::Connection,
                _: &wayland_client::QueueHandle<Self>,
            ) {
            }
            wayland_client::event_created_child!(SelectionAppClient, ZwpPrimarySelectionDeviceV1, [
                zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE => (ZwpPrimarySelectionOfferV1, ()),
            ]);
        }
        impl wayland_client::Dispatch<xdg_wm_base::XdgWmBase, ()> for SelectionAppClient {
            fn event(
                _: &mut Self,
                wm: &xdg_wm_base::XdgWmBase,
                ev: xdg_wm_base::Event,
                _: &(),
                _: &wayland_client::Connection,
                _: &wayland_client::QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = ev {
                    wm.pong(serial);
                }
            }
        }
        impl wayland_client::Dispatch<xdg_surface::XdgSurface, ()> for SelectionAppClient {
            fn event(
                _: &mut Self,
                surf: &xdg_surface::XdgSurface,
                ev: xdg_surface::Event,
                _: &(),
                _: &wayland_client::Connection,
                _: &wayland_client::QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = ev {
                    surf.ack_configure(serial);
                }
            }
        }

        let pump_sel = |display: &mut Display<KylverState>,
                        state: &mut KylverState,
                        conn: &wayland_client::Connection,
                        q: &mut wayland_client::EventQueue<SelectionAppClient>,
                        c: &mut SelectionAppClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = state.flush_display_clients(display);
                if let Some(g) = conn.prepare_read() {
                    let _ = g.read();
                }
                let _ = q.dispatch_pending(c);
            }
        };

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-sel-backpressure-test".to_owned(),
            Size::new(1600, 900),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let frozen_log = Arc::new(StdMutex::new(Vec::new()));
        let thawed_log = Arc::new(StdMutex::new(Vec::new()));
        let my_pid = std::process::id();
        let mut unit_for_pid = HashMap::new();
        unit_for_pid.insert(my_pid, "app-notes-1.scope".to_owned());
        state.stash.set_freezer(Box::new(RecordingFreezer {
            unit_for_pid,
            frozen: Arc::clone(&frozen_log),
            thawed: Arc::clone(&thawed_log),
        }));
        state.on_shell_activity_snapshot(ActivitySnapshot::default());

        let (srv, cli) = std::os::unix::net::UnixStream::pair().expect("pair");
        let srv_client = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        let client_id = srv_client.id();
        let conn = wayland_client::Connection::from_socket(cli).expect("conn");
        let mut q = conn.new_event_queue::<SelectionAppClient>();
        let qh = q.handle();
        let mut client = SelectionAppClient::default();
        let _reg = conn.display().get_registry(&qh, ());
        pump_sel(&mut display, &mut state, &conn, &mut q, &mut client);

        let compositor = client.compositor.clone().expect("compositor");
        let wm_base = client.wm_base.clone().expect("wm_base");
        let seat = client.seat.clone().expect("seat");
        let data_mgr = client.data_mgr.clone().expect("data_mgr");
        let primary_mgr = client.primary_mgr.clone().expect("primary_mgr");

        let surf = compositor.create_surface(&qh, ());
        let xdg = wm_base.get_xdg_surface(&surf, &qh, ());
        let tl = xdg.get_toplevel(&qh, ());
        tl.set_app_id("org.example.notes".to_owned());
        surf.commit();
        pump_sel(&mut display, &mut state, &conn, &mut q, &mut client);
        let w1 = *state.windows.keys().next().expect("w1");

        // 1. Client sets BOTH clipboard and primary selection via native Wayland devices.
        let data_dev = data_mgr.get_data_device(&seat, &qh, ());
        let data_src = data_mgr.create_data_source(&qh, ());
        data_src.offer("text/plain;charset=utf-8".to_owned());
        data_dev.set_selection(Some(&data_src), 1);

        let prim_dev = primary_mgr.get_device(&seat, &qh, ());
        let prim_src = primary_mgr.create_source(&qh, ());
        prim_src.offer("text/plain;charset=utf-8".to_owned());
        prim_dev.set_selection(Some(&prim_src), 2);
        pump_sel(&mut display, &mut state, &conn, &mut q, &mut client);

        assert_eq!(state.clipboard_owner_client, Some(client_id.clone()));
        assert_eq!(
            state.primary_selection_owner_client,
            Some(client_id.clone())
        );

        // Stash w1: selection ownership blocks FreezeUnit.
        state.dispatch(Action::StashFocused);
        assert!(!state.tick_stash_suspend(Instant::now() + Duration::from_secs(2)));
        assert!(frozen_log.lock().expect("lock").is_empty());

        // 2. Compositor takeover (`publish_compositor_clipboard`) clears `clipboard_owner_client`!
        assert!(state.publish_compositor_clipboard(vec![(
            "text/plain".to_owned(),
            b"compositor-takeover".to_vec()
        )]));
        assert_eq!(state.clipboard_owner_client, None);
        // Primary selection is still owned by client -> still holds freeze.
        assert!(!state.tick_stash_suspend(Instant::now() + Duration::from_secs(2)));
        assert!(frozen_log.lock().expect("lock").is_empty());

        // Destroy primary selection source -> now w1 becomes freeze-eligible and freezes after grace!
        prim_src.destroy();
        pump_sel(&mut display, &mut state, &conn, &mut q, &mut client);
        assert_eq!(state.primary_selection_owner_client, None);
        assert!(state.tick_stash_suspend(Instant::now() + Duration::from_secs(2)));
        assert_eq!(
            state.core.window(w1).expect("w1").stash_suspend_state,
            StashSuspendState::ProcessFrozen
        );

        // 3. Per-client `WouldBlock` backpressure thaw: 2 ticks (< threshold) stay frozen,
        //    a clean `flush_display_clients` resets the counter, then 3 consecutive `WouldBlock`
        //    ticks proactively thaw w1 to `WaylandSuspended`!
        state.on_frozen_client_flush_would_block(&client_id);
        state.on_frozen_client_flush_would_block(&client_id);
        assert_eq!(
            state.core.window(w1).expect("w1").stash_suspend_state,
            StashSuspendState::ProcessFrozen
        );
        state
            .flush_display_clients(&mut display)
            .expect("clean flush resets per-client backpressure streak");
        state.on_frozen_client_flush_would_block(&client_id);
        state.on_frozen_client_flush_would_block(&client_id);
        assert_eq!(
            state.core.window(w1).expect("w1").stash_suspend_state,
            StashSuspendState::ProcessFrozen
        );
        state.on_frozen_client_flush_would_block(&client_id);
        assert_eq!(
            state.core.window(w1).expect("w1").stash_suspend_state,
            StashSuspendState::WaylandSuspended,
            "3 consecutive per-client WouldBlock flushes must proactively thaw frozen client"
        );
        assert_eq!(thawed_log.lock().expect("lock").len(), 1);
    }

    #[test]
    fn xdg_dialog_modal_floats_above_parent_intercepts_focus_and_restores_parent_focus() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-xdg-dialog-test".to_owned(),
            Size::new(1600, 900),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        state.dispatch(Action::SetTopInset(36));

        let (srv, cli) = UnixStream::pair().expect("pair");
        let _server_client = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = wayland_client::Connection::from_socket(cli).expect("connect");
        let mut queue = conn.new_event_queue::<DesktopProtoClient>();
        let qh = queue.handle();
        let mut client = DesktopProtoClient::default();
        let _reg = conn.display().get_registry(&qh, ());
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let wm_dialog = client.wm_dialog.clone().expect("xdg_wm_dialog_v1 bound");

        // Parent toplevel P.
        let parent_surf = compositor.create_surface(&qh, ());
        let parent_xdg = wm_base.get_xdg_surface(&parent_surf, &qh, ());
        let parent_tl = parent_xdg.get_toplevel(&qh, ());
        parent_surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let parent_id = *state.windows.keys().next().expect("parent window");
        let parent_rect = Rect::new(200.0, 100.0, 900.0, 600.0);
        state.dispatch(Action::SetFloatingRect {
            id: parent_id,
            rect: parent_rect,
        });
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }

        // Modal child M1 with parent P.
        let modal1_surf = compositor.create_surface(&qh, ());
        let modal1_xdg = wm_base.get_xdg_surface(&modal1_surf, &qh, ());
        let modal1_tl = modal1_xdg.get_toplevel(&qh, ());
        modal1_tl.set_parent(Some(&parent_tl));
        let modal1_dlg = wm_dialog.get_xdg_dialog(&modal1_tl, &qh, ());
        modal1_surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let modal1_id = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != parent_id)
            .expect("modal1 window");

        modal1_dlg.set_modal();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

        assert!(state.modal_windows.contains(&modal1_id));
        assert_eq!(state.modal_parent_window(modal1_id), Some(parent_id));
        assert!(state.has_active_modal_child(parent_id));
        assert_eq!(state.topmost_modal_descendant(parent_id), Some(modal1_id));
        assert_eq!(state.core.focused_window(), Some(modal1_id));

        // Modal child must auto-float centered over parent's rect inside usable bounds.
        let m1_win = state.core.window(modal1_id).expect("modal1");
        assert!(m1_win.floating, "modal dialog must auto-float");
        let m1_rect = m1_win.desired_pose.rect;
        let expected_cx = parent_rect.x + parent_rect.width * 0.5;
        let expected_cy = parent_rect.y + parent_rect.height * 0.5;
        let actual_cx = m1_rect.x + m1_rect.width * 0.5;
        let actual_cy = m1_rect.y + m1_rect.height * 0.5;
        assert!(
            (actual_cx - expected_cx).abs() <= 1.0 && (actual_cy - expected_cy).abs() <= 1.0,
            "modal center ({actual_cx}, {actual_cy}) should align with parent center ({expected_cx}, {expected_cy})"
        );
        assert!(m1_rect.y >= 36.0 && m1_rect.y + m1_rect.height <= 900.0);

        // Even if parent is fullscreen (z=500), modal effective z-index must strictly exceed it,
        // and redirecting focus to the modal child must keep the parent fullscreen.
        state.dispatch(Action::SetFullscreen {
            id: parent_id,
            fullscreen: true,
        });
        assert_eq!(state.core.focused_window(), Some(modal1_id));
        assert!(
            state.core.window(parent_id).expect("parent").fullscreen,
            "fullscreen parent must stay fullscreen while focus redirects to its modal child"
        );
        let parent_fs_z = state
            .visual_pose(parent_id)
            .expect("fullscreen parent pose")
            .z_index;
        assert_eq!(parent_fs_z, 500);
        let m1_z = state.visual_pose(modal1_id).expect("modal1 pose").z_index;
        assert!(
            state.effective_modal_z_index(modal1_id, m1_z)
                > state.effective_modal_z_index(parent_id, parent_fs_z),
            "modal dialog must stack strictly above fullscreen parent"
        );
        state.dispatch(Action::SetFullscreen {
            id: parent_id,
            fullscreen: false,
        });
        state.dispatch(Action::SetFloatingRect {
            id: parent_id,
            rect: parent_rect,
        });

        // Attempting to focus parent P via Action::FocusWindow redirects to modal M1 and pulses bell.
        assert!(state.last_visual_bell().is_none());
        state.dispatch(Action::FocusWindow { id: parent_id });
        assert_eq!(state.core.focused_window(), Some(modal1_id));
        assert!(state.last_visual_bell().is_some());

        // Clicking on parent P's SSD titlebar redirects focus to M1 instead of dragging/closing P.
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }
        let parent_ssd_outcome = crate::ssd_input::route_ssd_button_press(
            &state,
            parent_rect.x + 12.0,
            parent_rect.y + 12.0,
            true,
        );
        assert!(matches!(
            parent_ssd_outcome,
            crate::ssd_input::SsdPointerOutcome::HandledAction {
                window_id,
                action: Some(Action::FocusWindow { id }),
                close_window: false,
                start_move: false,
                ..
            } if window_id == modal1_id && id == modal1_id
        ));

        // Transitive modal chain: P -> M1 -> M2.
        let modal2_surf = compositor.create_surface(&qh, ());
        let modal2_xdg = wm_base.get_xdg_surface(&modal2_surf, &qh, ());
        let modal2_tl = modal2_xdg.get_toplevel(&qh, ());
        modal2_tl.set_parent(Some(&modal1_tl));
        let modal2_dlg = wm_dialog.get_xdg_dialog(&modal2_tl, &qh, ());
        modal2_surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let modal2_id = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != parent_id && id != modal1_id)
            .expect("modal2 window");
        modal2_dlg.set_modal();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

        assert_eq!(state.topmost_modal_descendant(parent_id), Some(modal2_id));
        assert_eq!(state.topmost_modal_descendant(modal1_id), Some(modal2_id));
        state.dispatch(Action::FocusWindow { id: parent_id });
        assert_eq!(state.core.focused_window(), Some(modal2_id));

        // Destroying M2 restores focus to M1; unmodalizing M1 restores focus to P.
        modal2_dlg.destroy();
        modal2_tl.destroy();
        modal2_xdg.destroy();
        modal2_surf.destroy();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(!state.modal_windows.contains(&modal2_id));
        assert_eq!(state.core.focused_window(), Some(modal1_id));

        modal1_dlg.unset_modal();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(!state.modal_windows.contains(&modal1_id));
        assert!(!state.has_active_modal_child(parent_id));
        assert_eq!(state.core.focused_window(), Some(parent_id));

        // While session-locked, modal_changed(true) must NOT steal keyboard focus.
        state.dispatch(Action::LockSession);
        assert!(state.core.is_locked());
        modal1_dlg.set_modal();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.core.focused_window(), None);
    }

    #[test]
    fn xdg_dialog_modal_destroy_preserves_fullscreen_parent_with_intervening_window() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-xdg-dialog-fs-destroy-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        let (server_sock, client_sock) = UnixStream::pair().expect("socketpair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");

        let conn = wayland_client::Connection::from_socket(client_sock).expect("client connection");
        let mut queue = conn.new_event_queue::<DesktopProtoClient>();
        let qh = queue.handle();
        let wl_display = conn.display();
        let _registry = wl_display.get_registry(&qh, ());
        let mut client = DesktopProtoClient::default();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let wm_dialog = client.wm_dialog.clone().expect("xdg_wm_dialog_v1 bound");

        // Create windows in order [P, U, M] where U is an intervening non-fullscreen window.
        let p_surf = compositor.create_surface(&qh, ());
        let p_xdg = wm_base.get_xdg_surface(&p_surf, &qh, ());
        let p_tl = p_xdg.get_toplevel(&qh, ());
        p_surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let p_id = *state.windows.keys().next().expect("parent window");

        let u_surf = compositor.create_surface(&qh, ());
        let u_xdg = wm_base.get_xdg_surface(&u_surf, &qh, ());
        let u_tl = u_xdg.get_toplevel(&qh, ());
        u_surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let u_id = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != p_id)
            .expect("unrelated window");

        let m_surf = compositor.create_surface(&qh, ());
        let m_xdg = wm_base.get_xdg_surface(&m_surf, &qh, ());
        let m_tl = m_xdg.get_toplevel(&qh, ());
        m_tl.set_parent(Some(&p_tl));
        let m_dlg = wm_dialog.get_xdg_dialog(&m_tl, &qh, ());
        m_surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let m_id = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != p_id && id != u_id)
            .expect("modal window");
        assert_eq!(state.core.window_order(), &[p_id, u_id, m_id]);

        m_dlg.set_modal();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.core.focused_window(), Some(m_id));

        // Fullscreen parent P -> focus redirects to modal M while P stays fullscreen.
        state.dispatch(Action::SetFullscreen {
            id: p_id,
            fullscreen: true,
        });
        assert_eq!(state.core.focused_window(), Some(m_id));
        assert!(state.core.window(p_id).expect("parent").fullscreen);
        assert!(!state.core.window(u_id).expect("unrelated").fullscreen);

        // Destroying focused modal M must restore focus directly to fullscreen parent P without
        // transiently focusing U and kicking P out of fullscreen.
        m_dlg.destroy();
        m_tl.destroy();
        m_xdg.destroy();
        m_surf.destroy();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

        assert!(!state.modal_windows.contains(&m_id));
        assert_eq!(state.core.focused_window(), Some(p_id));
        assert!(
            state.core.window(p_id).expect("parent").fullscreen,
            "closing modal child M must keep parent P fullscreen even when U follows P in order"
        );
        assert_eq!(state.visual_pose(p_id).expect("parent pose").z_index, 500);
        let _ = (p_tl, p_xdg, p_surf, u_tl, u_xdg, u_surf);
    }

    #[test]
    fn xdg_system_bell_rate_limits_marks_unfocused_urgent_and_respects_lock() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-system-bell-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        let (srv, cli) = UnixStream::pair().expect("pair");
        let _server_client = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = wayland_client::Connection::from_socket(cli).expect("connect");
        let mut queue = conn.new_event_queue::<DesktopProtoClient>();
        let qh = queue.handle();
        let mut client = DesktopProtoClient::default();
        let _reg = conn.display().get_registry(&qh, ());
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let bell = client
            .system_bell
            .clone()
            .expect("xdg_system_bell_v1 bound");

        let surf1 = compositor.create_surface(&qh, ());
        let xdg1 = wm_base.get_xdg_surface(&surf1, &qh, ());
        let _tl1 = xdg1.get_toplevel(&qh, ());
        surf1.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let w1 = *state.windows.keys().next().expect("w1");

        let surf2 = compositor.create_surface(&qh, ());
        let xdg2 = wm_base.get_xdg_surface(&surf2, &qh, ());
        let _tl2 = xdg2.get_toplevel(&qh, ());
        surf2.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let w2 = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != w1)
            .expect("w2");
        assert_eq!(state.core.focused_window(), Some(w2));

        // Unfocused window w1 rings over the real Wayland wire -> marks urgent + visual bell pulse.
        bell.ring(Some(&surf1));
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(state.core.window(w1).expect("w1").urgent);
        assert!(!state.core.window(w2).expect("w2").urgent);
        assert_eq!(state.system_bell_count(), 1);
        assert!(state.last_visual_bell().is_some());
        assert_eq!(state.take_pending_bell_event(), Some(Some(w1)));

        // Immediate second ring from same client within BELL_MIN_INTERVAL is rate-limited.
        bell.ring(Some(&surf2));
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.system_bell_count(), 1);
        assert_eq!(state.take_pending_bell_event(), None);

        // Deterministic timestamp tests for rate-limit expiry, focused window, and lock gating.
        let t0 = state.last_visual_bell().expect("bell timestamp");
        let wl2 = state
            .windows
            .get(&w2)
            .and_then(ManagedWindow::wl_surface)
            .expect("w2 surface");
        // Still inside 150ms window -> rejected.
        assert!(!state.ring_system_bell_at(Some(&wl2), t0 + Duration::from_millis(50)));
        // Past 150ms window -> accepted, but focused visible window w2 is NOT marked urgent.
        let t1 = t0 + BELL_MIN_INTERVAL + Duration::from_millis(10);
        assert!(state.ring_system_bell_at(Some(&wl2), t1));
        assert_eq!(state.system_bell_count(), 2);
        assert!(!state.core.window(w2).expect("w2").urgent);
        assert_eq!(state.take_pending_bell_event(), Some(Some(w2)));

        // Visual bell alpha decays cleanly to 0.0 over VISUAL_BELL_DURATION.
        assert!((state.visual_bell_alpha(t1) - 1.0).abs() < 1e-5);
        assert!(state.visual_bell_alpha(t1 + VISUAL_BELL_DURATION / 2) > 0.4);
        assert_eq!(state.visual_bell_alpha(t1 + VISUAL_BELL_DURATION), 0.0);

        // Session lock suppresses both bell acceptance and visual bell alpha.
        state.dispatch(Action::LockSession);
        let t2 = t1 + BELL_MIN_INTERVAL + Duration::from_millis(10);
        assert!(!state.ring_system_bell_at(None, t2));
        assert_eq!(state.system_bell_count(), 2);
        assert_eq!(state.visual_bell_alpha(t1), 0.0);
    }

    #[test]
    fn xdg_dialog_background_and_inactive_workspace_modal_cannot_steal_focus_and_marks_urgent() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-xdg-dialog-focus-guard-test".to_owned(),
            Size::new(1600, 900),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        let (srv, cli) = UnixStream::pair().expect("pair");
        let _server_client = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = wayland_client::Connection::from_socket(cli).expect("connect");
        let mut queue = conn.new_event_queue::<DesktopProtoClient>();
        let qh = queue.handle();
        let mut client = DesktopProtoClient::default();
        let _reg = conn.display().get_registry(&qh, ());
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let wm_dialog = client.wm_dialog.clone().expect("xdg_wm_dialog_v1");

        // Workspace 1: unfocused parent P1, modal child M1, and focused unrelated window U.
        let p1_surf = compositor.create_surface(&qh, ());
        let p1_xdg = wm_base.get_xdg_surface(&p1_surf, &qh, ());
        let p1_tl = p1_xdg.get_toplevel(&qh, ());
        p1_surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let p1_id = *state.windows.keys().next().expect("p1");

        let m1_surf = compositor.create_surface(&qh, ());
        let m1_xdg = wm_base.get_xdg_surface(&m1_surf, &qh, ());
        let m1_tl = m1_xdg.get_toplevel(&qh, ());
        m1_tl.set_parent(Some(&p1_tl));
        let m1_dlg = wm_dialog.get_xdg_dialog(&m1_tl, &qh, ());
        m1_surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let m1_id = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != p1_id)
            .expect("m1");

        let u_surf = compositor.create_surface(&qh, ());
        let u_xdg = wm_base.get_xdg_surface(&u_surf, &qh, ());
        let _u_tl = u_xdg.get_toplevel(&qh, ());
        u_surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let u_id = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != p1_id && id != m1_id)
            .expect("u");
        assert_eq!(state.core.focused_window(), Some(u_id));

        // Unfocused app's child M1 calls set_modal() while unrelated U is focused:
        // MUST NOT steal focus from U, and MUST mark M1 urgent instead.
        m1_dlg.set_modal();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.core.focused_window(), Some(u_id));
        assert!(state.core.window(m1_id).expect("m1").urgent);
        assert!(state.modal_windows.contains(&m1_id));

        // Workspace 2: background app P2 + child M2 on inactive workspace 2.
        state.dispatch(Action::SwitchWorkspace(2));
        let p2_surf = compositor.create_surface(&qh, ());
        let p2_xdg = wm_base.get_xdg_surface(&p2_surf, &qh, ());
        let p2_tl = p2_xdg.get_toplevel(&qh, ());
        p2_surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let p2_id = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != p1_id && id != m1_id && id != u_id)
            .expect("p2");

        let m2_surf = compositor.create_surface(&qh, ());
        let m2_xdg = wm_base.get_xdg_surface(&m2_surf, &qh, ());
        let m2_tl = m2_xdg.get_toplevel(&qh, ());
        m2_tl.set_parent(Some(&p2_tl));
        let m2_dlg = wm_dialog.get_xdg_dialog(&m2_tl, &qh, ());
        m2_surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let m2_id = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != p1_id && id != m1_id && id != u_id && id != p2_id)
            .expect("m2");

        // Switch back to workspace 1 with U focused.
        state.dispatch(Action::SwitchWorkspace(1));
        state.dispatch(Action::FocusWindow { id: u_id });
        assert_eq!(state.core.active_workspace(), 1);
        assert_eq!(state.core.focused_window(), Some(u_id));

        // Background client on inactive workspace 2 calls set_modal():
        // MUST NOT hijack focus or switch workspaces, and MUST mark M2 + workspace 2 urgent.
        m2_dlg.set_modal();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.core.active_workspace(), 1);
        assert_eq!(state.core.focused_window(), Some(u_id));
        assert!(state.core.window(m2_id).expect("m2").urgent);
        assert!(state.core.workspace_has_urgent(2));
    }

    #[test]
    fn xdg_dialog_cyclic_parent_pair_breaks_into_strict_dag_and_stays_closeable() {
        // 1. Direct verification of pure DAG cycle breaking on 2-cycles, 3-cycles, and tails.
        let pair_raw = |id: WindowId| match id {
            WindowId(1) => Some(WindowId(2)),
            WindowId(2) => Some(WindowId(1)),
            _ => None,
        };
        assert_eq!(resolve_acyclic_modal_parent(WindowId(1), pair_raw), None);
        assert_eq!(
            resolve_acyclic_modal_parent(WindowId(2), pair_raw),
            Some(WindowId(1))
        );

        let triple_raw = |id: WindowId| match id {
            WindowId(10) => Some(WindowId(20)),
            WindowId(20) => Some(WindowId(30)),
            WindowId(30) => Some(WindowId(10)),
            WindowId(40) => Some(WindowId(20)),
            _ => None,
        };
        assert_eq!(resolve_acyclic_modal_parent(WindowId(10), triple_raw), None);
        assert_eq!(
            resolve_acyclic_modal_parent(WindowId(20), triple_raw),
            Some(WindowId(30))
        );
        assert_eq!(
            resolve_acyclic_modal_parent(WindowId(30), triple_raw),
            Some(WindowId(10))
        );
        assert_eq!(
            resolve_acyclic_modal_parent(WindowId(40), triple_raw),
            Some(WindowId(20))
        );

        // 2. Live Wayland wire verification: both A and B modal with B parented to A, SSD close
        //    on B, FocusPrev skipping blocked parent A onto unrelated U, and Smithay rejecting
        //    wire-level cyclic `A.set_parent(B)` without deadlock.
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-xdg-dialog-cycle-test".to_owned(),
            Size::new(1600, 900),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        let (srv, cli) = UnixStream::pair().expect("pair");
        let _server_client = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = wayland_client::Connection::from_socket(cli).expect("connect");
        let mut queue = conn.new_event_queue::<DesktopProtoClient>();
        let qh = queue.handle();
        let mut client = DesktopProtoClient::default();
        let _reg = conn.display().get_registry(&qh, ());
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let wm_dialog = client.wm_dialog.clone().expect("xdg_wm_dialog_v1");

        let a_surf = compositor.create_surface(&qh, ());
        let a_xdg = wm_base.get_xdg_surface(&a_surf, &qh, ());
        let a_tl = a_xdg.get_toplevel(&qh, ());
        let a_dlg = wm_dialog.get_xdg_dialog(&a_tl, &qh, ());
        a_surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let a_id = *state.windows.keys().next().expect("a");

        let b_surf = compositor.create_surface(&qh, ());
        let b_xdg = wm_base.get_xdg_surface(&b_surf, &qh, ());
        let b_tl = b_xdg.get_toplevel(&qh, ());
        let b_dlg = wm_dialog.get_xdg_dialog(&b_tl, &qh, ());
        b_surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let b_id = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != a_id)
            .expect("b");
        assert!(a_id < b_id);

        b_tl.set_parent(Some(&a_tl));
        a_dlg.set_modal();
        b_dlg.set_modal();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

        assert_eq!(state.modal_parent_window(a_id), None);
        assert_eq!(state.modal_parent_window(b_id), Some(a_id));
        assert_eq!(state.topmost_modal_descendant(a_id), Some(b_id));
        assert_eq!(state.topmost_modal_descendant(b_id), None);
        assert!(!state.has_active_modal_child(b_id));

        // B is focusable and its SSD close button routes `close_window: true`.
        let b_rect = Rect::new(320.0, 180.0, 520.0, 340.0);
        state.dispatch(Action::SetFloatingRect {
            id: b_id,
            rect: b_rect,
        });
        state.dispatch(Action::FocusWindow { id: b_id });
        assert_eq!(state.core.focused_window(), Some(b_id));
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }
        let tokens = state.theme_store.snapshot().tokens.clone();
        let metrics = kylver_ssd::SsdMetrics::from_tokens(&tokens);
        let layout = kylver_ssd::compute_titlebar_layout(
            b_rect.width,
            kylver_ssd::SsdWindowState::Focused,
            &metrics,
        );
        let close_btn = layout.close_button.expect("close button must fit");
        assert_eq!(
            crate::ssd_input::route_ssd_button_press(
                &state,
                b_rect.x + close_btn.x + close_btn.width * 0.5,
                b_rect.y + close_btn.y + close_btn.height * 0.5,
                true,
            ),
            crate::ssd_input::SsdPointerOutcome::HandledAction {
                window_id: b_id,
                zone: kylver_ssd::SsdHitZone::ButtonClose,
                action: None,
                start_move: false,
                start_resize: None,
                close_window: true,
            }
        );

        // Verify FocusPrev cycling from modal leaf B skips blocked parent A and reaches U.
        let u_surf = compositor.create_surface(&qh, ());
        let u_xdg = wm_base.get_xdg_surface(&u_surf, &qh, ());
        let _u_tl = u_xdg.get_toplevel(&qh, ());
        u_surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let u_id = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != a_id && id != b_id)
            .expect("u");
        state.dispatch(Action::FocusWindow { id: b_id });
        assert_eq!(state.core.focused_window(), Some(b_id));
        state.dispatch(Action::FocusPrev);
        assert_eq!(
            state.core.focused_window(),
            Some(u_id),
            "FocusPrev from modal B must skip blocked parent A and reach unrelated window U"
        );

        // Attempting a cyclic `A.set_parent(B)` over the wire is rejected by Smithay with
        // `xdg_toplevel::Error::InvalidParent` (never deadlocking the compositor).
        a_tl.set_parent(Some(&b_tl));
        let _ = conn.flush();
        let _ = display.dispatch_clients(&mut state);
        let _ = display.flush_clients();
        assert_eq!(state.modal_parent_window(a_id), None);
    }

    #[test]
    fn xdg_dialog_unfocused_modal_close_and_unmodal_does_not_steal_focus_from_unrelated_window() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-xdg-dialog-restore-guard-test".to_owned(),
            Size::new(1600, 900),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        let (srv, cli) = UnixStream::pair().expect("pair");
        let _server_client = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = wayland_client::Connection::from_socket(cli).expect("connect");
        let mut queue = conn.new_event_queue::<DesktopProtoClient>();
        let qh = queue.handle();
        let mut client = DesktopProtoClient::default();
        let _reg = conn.display().get_registry(&qh, ());
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let wm_dialog = client.wm_dialog.clone().expect("xdg_wm_dialog_v1");

        // Parent P + modal M + unrelated window W.
        let p_surf = compositor.create_surface(&qh, ());
        let p_xdg = wm_base.get_xdg_surface(&p_surf, &qh, ());
        let p_tl = p_xdg.get_toplevel(&qh, ());
        p_surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let p_id = *state.windows.keys().next().expect("p");

        let m_surf = compositor.create_surface(&qh, ());
        let m_xdg = wm_base.get_xdg_surface(&m_surf, &qh, ());
        let m_tl = m_xdg.get_toplevel(&qh, ());
        m_tl.set_parent(Some(&p_tl));
        let m_dlg = wm_dialog.get_xdg_dialog(&m_tl, &qh, ());
        m_surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let m_id = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != p_id)
            .expect("m");

        m_dlg.set_modal();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.core.focused_window(), Some(m_id));

        let w_surf = compositor.create_surface(&qh, ());
        let w_xdg = wm_base.get_xdg_surface(&w_surf, &qh, ());
        let _w_tl = w_xdg.get_toplevel(&qh, ());
        w_surf.commit();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        let w_id = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != p_id && id != m_id)
            .expect("w");
        state.dispatch(Action::FocusWindow { id: w_id });
        assert_eq!(state.core.focused_window(), Some(w_id));

        // 1. Unfocused modal M calls unset_modal() -> W keeps focus, P dim clears.
        m_dlg.unset_modal();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.core.focused_window(), Some(w_id));
        assert!(!state.has_active_modal_child(p_id));

        // 2. Unfocused modal M re-modalizes (cannot steal focus from W) and then destroys itself ->
        //    W STILL keeps focus!
        m_dlg.set_modal();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.core.focused_window(), Some(w_id));
        assert!(state.has_active_modal_child(p_id));

        m_dlg.destroy();
        m_tl.destroy();
        m_xdg.destroy();
        m_surf.destroy();
        pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.core.focused_window(), Some(w_id));
        assert!(!state.has_active_modal_child(p_id));
    }

    #[test]
    fn wl_touch_hit_testing_forwarding_serial_recording_and_lock_isolation() {
        use rustix::fs::{MemfdFlags, memfd_create};
        use smithay::backend::input::{
            AbsolutePositionEvent, Device, DeviceCapability, Event as InputEventTrait,
            InputBackend, TouchDownEvent, TouchEvent, TouchFrameEvent, TouchMotionEvent, TouchSlot,
            TouchUpEvent, UnusedEvent,
        };
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;
        use wayland_client::protocol::{
            wl_buffer::WlBuffer,
            wl_compositor::WlCompositor,
            wl_registry::{self, WlRegistry},
            wl_seat::{self, WlSeat},
            wl_shm::{Format as ShmFormat, WlShm},
            wl_shm_pool::WlShmPool,
            wl_surface::WlSurface,
            wl_touch::{self, WlTouch},
        };
        use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
        use wayland_protocols::xdg::shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        };

        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        struct TouchDev(String);
        impl Device for TouchDev {
            fn id(&self) -> String {
                self.0.clone()
            }
            fn name(&self) -> String {
                "Test Touchscreen".to_owned()
            }
            fn has_capability(&self, cap: DeviceCapability) -> bool {
                cap == DeviceCapability::Touch
            }
            fn usb_id(&self) -> Option<(u32, u32)> {
                None
            }
            fn syspath(&self) -> Option<std::path::PathBuf> {
                None
            }
        }

        struct MockTouchPos {
            dev: TouchDev,
            slot: TouchSlot,
            x: f64,
            y: f64,
            time_us: u64,
        }
        impl InputEventTrait<TouchTestBackend> for MockTouchPos {
            fn time(&self) -> u64 {
                self.time_us
            }
            fn device(&self) -> TouchDev {
                self.dev.clone()
            }
        }
        impl TouchEvent<TouchTestBackend> for MockTouchPos {
            fn slot(&self) -> TouchSlot {
                self.slot
            }
        }
        impl AbsolutePositionEvent<TouchTestBackend> for MockTouchPos {
            fn x(&self) -> f64 {
                self.x
            }
            fn y(&self) -> f64 {
                self.y
            }
            fn x_transformed(&self, width: i32) -> f64 {
                self.x * f64::from(width)
            }
            fn y_transformed(&self, height: i32) -> f64 {
                self.y * f64::from(height)
            }
        }
        impl TouchDownEvent<TouchTestBackend> for MockTouchPos {}
        impl TouchMotionEvent<TouchTestBackend> for MockTouchPos {}

        struct MockTouchUp {
            dev: TouchDev,
            slot: TouchSlot,
            time_us: u64,
        }
        impl InputEventTrait<TouchTestBackend> for MockTouchUp {
            fn time(&self) -> u64 {
                self.time_us
            }
            fn device(&self) -> TouchDev {
                self.dev.clone()
            }
        }
        impl TouchEvent<TouchTestBackend> for MockTouchUp {
            fn slot(&self) -> TouchSlot {
                self.slot
            }
        }
        impl TouchUpEvent<TouchTestBackend> for MockTouchUp {}

        struct MockTouchFrame {
            dev: TouchDev,
            time_us: u64,
        }
        impl InputEventTrait<TouchTestBackend> for MockTouchFrame {
            fn time(&self) -> u64 {
                self.time_us
            }
            fn device(&self) -> TouchDev {
                self.dev.clone()
            }
        }
        impl TouchFrameEvent<TouchTestBackend> for MockTouchFrame {}

        struct TouchTestBackend;
        impl InputBackend for TouchTestBackend {
            type Device = TouchDev;
            type KeyboardKeyEvent = UnusedEvent;
            type PointerAxisEvent = UnusedEvent;
            type PointerButtonEvent = UnusedEvent;
            type PointerMotionEvent = UnusedEvent;
            type PointerMotionAbsoluteEvent = UnusedEvent;
            type GestureSwipeBeginEvent = UnusedEvent;
            type GestureSwipeUpdateEvent = UnusedEvent;
            type GestureSwipeEndEvent = UnusedEvent;
            type GesturePinchBeginEvent = UnusedEvent;
            type GesturePinchUpdateEvent = UnusedEvent;
            type GesturePinchEndEvent = UnusedEvent;
            type GestureHoldBeginEvent = UnusedEvent;
            type GestureHoldEndEvent = UnusedEvent;
            type TouchDownEvent = MockTouchPos;
            type TouchUpEvent = MockTouchUp;
            type TouchMotionEvent = MockTouchPos;
            type TouchCancelEvent = UnusedEvent;
            type TouchFrameEvent = MockTouchFrame;
            type TabletToolAxisEvent = UnusedEvent;
            type TabletToolProximityEvent = UnusedEvent;
            type TabletToolTipEvent = UnusedEvent;
            type TabletToolButtonEvent = UnusedEvent;
            type SwitchToggleEvent = UnusedEvent;
            type SpecialEvent = UnusedEvent;
        }

        #[derive(Default)]
        struct TouchClient {
            compositor: Option<WlCompositor>,
            shm: Option<WlShm>,
            wm_base: Option<XdgWmBase>,
            seat: Option<WlSeat>,
            touch: Option<WlTouch>,
            downs: Vec<(u32, i32, f64, f64)>,
            motions: Vec<(i32, f64, f64)>,
            ups: Vec<i32>,
            frames: usize,
            cancels: usize,
        }

        impl Dispatch<WlRegistry, ()> for TouchClient {
            fn event(
                state: &mut Self,
                reg: &WlRegistry,
                ev: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor =
                                Some(reg.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                        }
                        "wl_shm" => {
                            state.shm = Some(reg.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base =
                                Some(reg.bind::<XdgWmBase, _, _>(name, version.min(3), qh, ()));
                        }
                        "wl_seat" => {
                            state.seat =
                                Some(reg.bind::<WlSeat, _, _>(name, version.min(9), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<WlCompositor, ()> for TouchClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wayland_client::protocol::wl_compositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSurface, ()> for TouchClient {
            fn event(
                _: &mut Self,
                _: &WlSurface,
                _: wayland_client::protocol::wl_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShm, ()> for TouchClient {
            fn event(
                _: &mut Self,
                _: &WlShm,
                _: wayland_client::protocol::wl_shm::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShmPool, ()> for TouchClient {
            fn event(
                _: &mut Self,
                _: &WlShmPool,
                _: wayland_client::protocol::wl_shm_pool::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlBuffer, ()> for TouchClient {
            fn event(
                _: &mut Self,
                _: &WlBuffer,
                _: wayland_client::protocol::wl_buffer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<XdgWmBase, ()> for TouchClient {
            fn event(
                _: &mut Self,
                wm: &XdgWmBase,
                ev: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = ev {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<XdgSurface, ()> for TouchClient {
            fn event(
                _: &mut Self,
                xdg: &XdgSurface,
                ev: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = ev {
                    xdg.ack_configure(serial);
                }
            }
        }
        impl Dispatch<XdgToplevel, ()> for TouchClient {
            fn event(
                _: &mut Self,
                _: &XdgToplevel,
                _: xdg_toplevel::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSeat, ()> for TouchClient {
            fn event(
                state: &mut Self,
                seat: &WlSeat,
                ev: wl_seat::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_seat::Event::Capabilities {
                    capabilities: WEnum::Value(caps),
                } = ev
                    && caps.contains(wl_seat::Capability::Touch)
                    && state.touch.is_none()
                {
                    state.touch = Some(seat.get_touch(qh, ()));
                }
            }
        }
        impl Dispatch<WlTouch, ()> for TouchClient {
            fn event(
                state: &mut Self,
                _: &WlTouch,
                ev: wl_touch::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match ev {
                    wl_touch::Event::Down {
                        serial, id, x, y, ..
                    } => {
                        state.downs.push((serial, id, x, y));
                    }
                    wl_touch::Event::Motion { id, x, y, .. } => {
                        state.motions.push((id, x, y));
                    }
                    wl_touch::Event::Up { id, .. } => {
                        state.ups.push(id);
                    }
                    wl_touch::Event::Frame => {
                        state.frames += 1;
                    }
                    wl_touch::Event::Cancel => {
                        state.cancels += 1;
                    }
                    _ => {}
                }
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-touch-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        state.headless_mode = true;

        let pump_two = |display: &mut Display<KylverState>,
                        state: &mut KylverState,
                        conn_a: &Connection,
                        eq_a: &mut wayland_client::EventQueue<TouchClient>,
                        cli_a: &mut TouchClient,
                        conn_b: &Connection,
                        eq_b: &mut wayland_client::EventQueue<TouchClient>,
                        cli_b: &mut TouchClient| {
            for _ in 0..4 {
                let _ = conn_a.flush();
                let _ = conn_b.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(g) = eq_a.prepare_read() {
                    let _ = g.read();
                }
                let _ = eq_a.dispatch_pending(cli_a);
                if let Some(g) = eq_b.prepare_read() {
                    let _ = g.read();
                }
                let _ = eq_b.dispatch_pending(cli_b);
            }
        };

        let (srv_a, cli_sock_a) = UnixStream::pair().expect("pair A");
        let server_client_a = display
            .handle()
            .insert_client(srv_a, Arc::new(ClientState::default()))
            .expect("insert A");
        let conn_a = Connection::from_socket(cli_sock_a).expect("conn A");
        let mut eq_a = conn_a.new_event_queue::<TouchClient>();
        let qh_a = eq_a.handle();
        let mut cli_a = TouchClient::default();
        let _reg_a = conn_a.display().get_registry(&qh_a, ());

        let (srv_b, cli_sock_b) = UnixStream::pair().expect("pair B");
        let server_client_b = display
            .handle()
            .insert_client(srv_b, Arc::new(ClientState::default()))
            .expect("insert B");
        let conn_b = Connection::from_socket(cli_sock_b).expect("conn B");
        let mut eq_b = conn_b.new_event_queue::<TouchClient>();
        let qh_b = eq_b.handle();
        let mut cli_b = TouchClient::default();
        let _reg_b = conn_b.display().get_registry(&qh_b, ());

        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );
        assert!(cli_a.touch.is_some(), "wl_seat must advertise Touch");
        assert!(cli_b.touch.is_some());

        // Map Client A's window at (100, 100, 400, 300) and Client B's at (700, 100, 400, 300).
        let make_window =
            |cli: &TouchClient, qh: &QueueHandle<TouchClient>, name: &std::ffi::CStr| {
                let memfd = memfd_create(name, MemfdFlags::CLOEXEC).expect("memfd");
                let file = std::fs::File::from(memfd);
                file.set_len(400 * 300 * 4).expect("set_len");
                let pool =
                    cli.shm
                        .as_ref()
                        .expect("shm")
                        .create_pool(file.as_fd(), 400 * 300 * 4, qh, ());
                let buf = pool.create_buffer(0, 400, 300, 400 * 4, ShmFormat::Argb8888, qh, ());
                let surf = cli
                    .compositor
                    .as_ref()
                    .expect("comp")
                    .create_surface(qh, ());
                let xdg = cli
                    .wm_base
                    .as_ref()
                    .expect("wm")
                    .get_xdg_surface(&surf, qh, ());
                let tl = xdg.get_toplevel(qh, ());
                surf.attach(Some(&buf), 0, 0);
                surf.commit();
                (file, pool, buf, surf, xdg, tl)
            };
        let _win_a_objs = make_window(&cli_a, &qh_a, c"touch-a");
        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );
        let win_a = *state.windows.keys().next().expect("win_a");

        let _win_b_objs = make_window(&cli_b, &qh_b, c"touch-b");
        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );
        let win_b = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != win_a)
            .expect("win_b");

        state.dispatch(Action::SetFloatingRect {
            id: win_a,
            rect: Rect::new(100.0, 100.0, 400.0, 300.0),
        });
        state.dispatch(Action::SetFloatingRect {
            id: win_b,
            rect: Rect::new(700.0, 100.0, 400.0, 300.0),
        });
        state.dispatch(Action::FocusWindow { id: win_b });
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }
        assert_eq!(state.core.focused_window(), Some(win_b));

        // Map touch device explicitly to kylver-0.
        let mut mapped_outputs = HashMap::new();
        mapped_outputs.insert("touch0".to_owned(), "kylver-0".to_owned());
        state.sync_device_registry_state(Vec::new(), HashMap::new(), mapped_outputs);

        let dev = TouchDev("touch0".to_owned());
        let slot = TouchSlot::from(Some(0));
        // Normalized (250/1280, 250/720) lands inside Client A's window (100..500, 100..400).
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchDown {
            event: MockTouchPos {
                dev: dev.clone(),
                slot,
                x: 250.0 / 1280.0,
                y: 250.0 / 720.0,
                time_us: 10_000,
            },
        });
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchFrame {
            event: MockTouchFrame {
                dev: dev.clone(),
                time_us: 10_000,
            },
        });
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchMotion {
            event: MockTouchPos {
                dev: dev.clone(),
                slot,
                x: 270.0 / 1280.0,
                y: 260.0 / 720.0,
                time_us: 20_000,
            },
        });
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchUp {
            event: MockTouchUp {
                dev: dev.clone(),
                slot,
                time_us: 30_000,
            },
        });
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchFrame {
            event: MockTouchFrame {
                dev: dev.clone(),
                time_us: 30_000,
            },
        });
        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );

        assert_eq!(cli_a.downs.len(), 1, "Client A must receive wl_touch::down");
        assert_eq!(
            cli_a.motions.len(),
            1,
            "Client A must receive wl_touch::motion"
        );
        assert_eq!(cli_a.ups.len(), 1, "Client A must receive wl_touch::up");
        assert!(cli_a.frames >= 2);
        assert!(
            cli_b.downs.is_empty(),
            "Client B must not receive Client A touch"
        );
        assert_eq!(
            state.core.focused_window(),
            Some(win_a),
            "TouchDown must focus tapped window"
        );

        // Verify xdg_activation_v1 serial was recorded ONLY for Client A (not Client B).
        let touch_serial = Serial::from(cli_a.downs[0].0);
        assert!(
            state.is_recent_input_serial(touch_serial, &server_client_a.id(), Instant::now()),
            "TouchDown serial must validate for receiving Client A"
        );
        assert!(
            !state.is_recent_input_serial(touch_serial, &server_client_b.id(), Instant::now()),
            "TouchDown serial must NOT validate for non-receiving Client B"
        );

        // Regression 1a: tapping empty desktop (10, 10) must NOT install an un-releasable
        // Smithay TouchDownGrab that bricks subsequent window touches.
        cli_a.downs.clear();
        cli_a.motions.clear();
        cli_a.ups.clear();
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchDown {
            event: MockTouchPos {
                dev: dev.clone(),
                slot,
                x: 10.0 / 1280.0,
                y: 10.0 / 720.0,
                time_us: 32_000,
            },
        });
        assert!(
            !state.touch.is_grabbed(),
            "empty-desktop touch must NOT install a Smithay TouchDownGrab"
        );
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchUp {
            event: MockTouchUp {
                dev: dev.clone(),
                slot,
                time_us: 33_000,
            },
        });
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchFrame {
            event: MockTouchFrame {
                dev: dev.clone(),
                time_us: 33_000,
            },
        });
        // Subsequent tap on Client A must succeed cleanly!
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchDown {
            event: MockTouchPos {
                dev: dev.clone(),
                slot,
                x: 250.0 / 1280.0,
                y: 250.0 / 720.0,
                time_us: 34_000,
            },
        });
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchFrame {
            event: MockTouchFrame {
                dev: dev.clone(),
                time_us: 34_000,
            },
        });
        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );
        assert_eq!(
            cli_a.downs.len(),
            1,
            "Client A must receive touch after an empty-desktop tap"
        );

        // Regression 2a: secondary finger landing over Client B while finger 0 holds Client A
        // must stay bound to Client A (no focus steal, no serial for Client B, serial for Client A).
        let slot1 = TouchSlot::from(Some(1));
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchDown {
            event: MockTouchPos {
                dev: dev.clone(),
                slot: slot1,
                x: 800.0 / 1280.0,
                y: 250.0 / 720.0,
                time_us: 35_000,
            },
        });
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchFrame {
            event: MockTouchFrame {
                dev: dev.clone(),
                time_us: 35_000,
            },
        });
        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );
        assert_eq!(
            state.core.focused_window(),
            Some(win_a),
            "secondary finger over Client B must not steal focus mid-touch"
        );
        assert_eq!(
            cli_a.downs.len(),
            2,
            "Client A must receive secondary finger"
        );
        assert!(
            cli_b.downs.is_empty(),
            "Client B must receive zero touch events"
        );
        let second_serial = Serial::from(cli_a.downs[1].0);
        assert!(
            state.is_recent_input_serial(second_serial, &server_client_a.id(), Instant::now()),
            "secondary finger serial must validate for actual receiving Client A"
        );
        assert!(
            !state.is_recent_input_serial(second_serial, &server_client_b.id(), Instant::now()),
            "secondary finger serial must NOT validate for Client B"
        );

        // Release both fingers with TouchUp right before lock (WITHOUT sending TouchFrame yet).
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchUp {
            event: MockTouchUp {
                dev: dev.clone(),
                slot: slot1,
                time_us: 36_000,
            },
        });
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchUp {
            event: MockTouchUp {
                dev: dev.clone(),
                slot,
                time_us: 36_500,
            },
        });
        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );

        // Regression 1b & Lock-screen isolation: engage session lock immediately after TouchUp,
        // then deliver TouchFrame + TouchDown/Motion/Up/Frame while locked -> ZERO frames or
        // touch events may leak to background Client A.
        cli_a.downs.clear();
        cli_a.motions.clear();
        cli_a.ups.clear();
        cli_a.frames = 0;
        state.dispatch(Action::LockSession);
        assert!(state.core.is_locked());
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchFrame {
            event: MockTouchFrame {
                dev: dev.clone(),
                time_us: 37_000,
            },
        });
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchDown {
            event: MockTouchPos {
                dev: dev.clone(),
                slot,
                x: 250.0 / 1280.0,
                y: 250.0 / 720.0,
                time_us: 40_000,
            },
        });
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchMotion {
            event: MockTouchPos {
                dev: dev.clone(),
                slot,
                x: 260.0 / 1280.0,
                y: 260.0 / 720.0,
                time_us: 50_000,
            },
        });
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchUp {
            event: MockTouchUp {
                dev: dev.clone(),
                slot,
                time_us: 60_000,
            },
        });
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchFrame {
            event: MockTouchFrame {
                dev: dev.clone(),
                time_us: 60_000,
            },
        });
        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );
        assert!(
            cli_a.downs.is_empty()
                && cli_a.motions.is_empty()
                && cli_a.ups.is_empty()
                && cli_a.frames == 0,
            "ZERO touch or frame events may leak to background clients while locked (frames={})",
            cli_a.frames
        );

        // Regression 3: overview isolation — touch in overview closes/selects overview and NEVER
        // forwards wl_touch::down to background windows.
        state.dispatch(Action::SessionUnlocked);
        assert!(!state.core.is_locked());
        state.dispatch(Action::OpenOverview);
        assert!(state.core.is_overview_active());
        cli_a.downs.clear();
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchDown {
            event: MockTouchPos {
                dev: dev.clone(),
                slot,
                x: 250.0 / 1280.0,
                y: 250.0 / 720.0,
                time_us: 70_000,
            },
        });
        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );
        assert!(
            !state.core.is_overview_active(),
            "tap in overview must exit/select overview"
        );
        assert!(
            cli_a.downs.is_empty(),
            "tap in overview must NOT forward wl_touch::down to background window"
        );

        // Regression 2b: destroying a touched toplevel mid-touch prunes active_touch_points and
        // unsets Smithay's touch grab so subsequent touches work cleanly.
        state.handle_input_event::<TouchTestBackend>(InputEvent::TouchDown {
            event: MockTouchPos {
                dev,
                slot,
                x: 250.0 / 1280.0,
                y: 250.0 / 720.0,
                time_us: 80_000,
            },
        });
        assert!(!state.active_touch_points.is_empty());
        assert!(state.touch.is_grabbed());
        _win_a_objs.5.destroy();
        _win_a_objs.4.destroy();
        _win_a_objs.3.destroy();
        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );
        assert!(
            state.active_touch_points.is_empty(),
            "destroying touched toplevel must prune active_touch_points"
        );
        assert!(
            !state.touch.is_grabbed(),
            "destroying touched toplevel must unset Smithay touch grab"
        );
    }

    #[test]
    fn overview_visual_pose_fallback_and_pose_ref_apply_scroll_offsets() {
        let display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-ov-visual-pose-fallback".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let w1 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w1 });
        state.dispatch(Action::SwitchWorkspace(2));
        let w2 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w2 });

        // Open overview on WS 2 (non-zero `camera_y` / `overview_scroll_offset().1`), then add
        // `w3` directly into `state.core` without reconciling so `reconciler.visual_pose(w3)` is
        // `None` and exercises the `KylverState::visual_pose` and `active_window_visual_pose_ref`
        // fallback paths!
        state.dispatch(Action::OpenOverview);
        let (sx, sy) = state.reconciler.overview_scroll_offset();
        assert!(sy.abs() > 10.0);

        let w3 = state.core.allocate_window_id();
        let _ = kylver_core::reduce(&mut state.core, Action::WindowAdded { id: w3 });
        assert!(state.reconciler.visual_pose(w3).is_none());

        let w3_desired = state.core.window(w3).expect("w3").desired_pose.clone();
        let w3_vis = state.visual_pose(w3).expect("fallback visual_pose");
        assert!((w3_vis.rect.x - (w3_desired.rect.x - sx)).abs() < 1e-4);
        assert!((w3_vis.rect.y - (w3_desired.rect.y - sy)).abs() < 1e-4);

        let w3_state = state.core.window(w3).expect("w3 state");
        let (pose_ref, ox, oy) = state
            .active_window_visual_pose_ref(w3_state, false)
            .expect("fallback pose ref");
        assert_eq!((ox, oy), (-sx, -sy));
        assert!((pose_ref.rect.x + ox - w3_vis.rect.x).abs() < 1e-4);
        assert!((pose_ref.rect.y + oy - w3_vis.rect.y).abs() < 1e-4);
    }

    #[test]
    fn pointer_gestures_v1_swipe_arbitration_pinch_hold_and_lock_isolation() {
        use rustix::fs::{MemfdFlags, memfd_create};
        use smithay::backend::input::{
            Device, DeviceCapability, Event as InputEventTrait, GestureBeginEvent, GestureEndEvent,
            GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
            GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent,
            GestureSwipeEndEvent, GestureSwipeUpdateEvent, InputBackend, UnusedEvent,
        };
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;
        use wayland_client::protocol::{
            wl_buffer::WlBuffer,
            wl_compositor::WlCompositor,
            wl_pointer::{self, WlPointer},
            wl_registry::{self, WlRegistry},
            wl_seat::{self, WlSeat},
            wl_shm::{Format as ShmFormat, WlShm},
            wl_shm_pool::WlShmPool,
            wl_surface::WlSurface,
        };
        use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
        use wayland_protocols::wp::pointer_gestures::zv1::client::{
            zwp_pointer_gesture_hold_v1::{self, ZwpPointerGestureHoldV1},
            zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1},
            zwp_pointer_gesture_swipe_v1::{self, ZwpPointerGestureSwipeV1},
            zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
        };
        use wayland_protocols::xdg::shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        };

        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        struct GestDev;
        impl Device for GestDev {
            fn id(&self) -> String {
                "touchpad0".to_owned()
            }
            fn name(&self) -> String {
                "Test Touchpad".to_owned()
            }
            fn has_capability(&self, cap: DeviceCapability) -> bool {
                cap == DeviceCapability::Gesture
            }
            fn usb_id(&self) -> Option<(u32, u32)> {
                None
            }
            fn syspath(&self) -> Option<std::path::PathBuf> {
                None
            }
        }

        struct MockBegin {
            fingers: u32,
            time_us: u64,
        }
        impl InputEventTrait<GestBackend> for MockBegin {
            fn time(&self) -> u64 {
                self.time_us
            }
            fn device(&self) -> GestDev {
                GestDev
            }
        }
        impl GestureBeginEvent<GestBackend> for MockBegin {
            fn fingers(&self) -> u32 {
                self.fingers
            }
        }
        impl GestureSwipeBeginEvent<GestBackend> for MockBegin {}
        impl GesturePinchBeginEvent<GestBackend> for MockBegin {}
        impl GestureHoldBeginEvent<GestBackend> for MockBegin {}

        struct MockSwipeUpdate {
            dx: f64,
            dy: f64,
            time_us: u64,
        }
        impl InputEventTrait<GestBackend> for MockSwipeUpdate {
            fn time(&self) -> u64 {
                self.time_us
            }
            fn device(&self) -> GestDev {
                GestDev
            }
        }
        impl GestureSwipeUpdateEvent<GestBackend> for MockSwipeUpdate {
            fn delta_x(&self) -> f64 {
                self.dx
            }
            fn delta_y(&self) -> f64 {
                self.dy
            }
        }

        struct MockPinchUpdate {
            dx: f64,
            dy: f64,
            scale: f64,
            rot: f64,
            time_us: u64,
        }
        impl InputEventTrait<GestBackend> for MockPinchUpdate {
            fn time(&self) -> u64 {
                self.time_us
            }
            fn device(&self) -> GestDev {
                GestDev
            }
        }
        impl GesturePinchUpdateEvent<GestBackend> for MockPinchUpdate {
            fn delta_x(&self) -> f64 {
                self.dx
            }
            fn delta_y(&self) -> f64 {
                self.dy
            }
            fn scale(&self) -> f64 {
                self.scale
            }
            fn rotation(&self) -> f64 {
                self.rot
            }
        }

        struct MockEnd {
            cancelled: bool,
            time_us: u64,
        }
        impl InputEventTrait<GestBackend> for MockEnd {
            fn time(&self) -> u64 {
                self.time_us
            }
            fn device(&self) -> GestDev {
                GestDev
            }
        }
        impl GestureEndEvent<GestBackend> for MockEnd {
            fn cancelled(&self) -> bool {
                self.cancelled
            }
        }
        impl GestureSwipeEndEvent<GestBackend> for MockEnd {}
        impl GesturePinchEndEvent<GestBackend> for MockEnd {}
        impl GestureHoldEndEvent<GestBackend> for MockEnd {}

        struct GestBackend;
        impl InputBackend for GestBackend {
            type Device = GestDev;
            type KeyboardKeyEvent = UnusedEvent;
            type PointerAxisEvent = UnusedEvent;
            type PointerButtonEvent = UnusedEvent;
            type PointerMotionEvent = UnusedEvent;
            type PointerMotionAbsoluteEvent = UnusedEvent;
            type GestureSwipeBeginEvent = MockBegin;
            type GestureSwipeUpdateEvent = MockSwipeUpdate;
            type GestureSwipeEndEvent = MockEnd;
            type GesturePinchBeginEvent = MockBegin;
            type GesturePinchUpdateEvent = MockPinchUpdate;
            type GesturePinchEndEvent = MockEnd;
            type GestureHoldBeginEvent = MockBegin;
            type GestureHoldEndEvent = MockEnd;
            type TouchDownEvent = UnusedEvent;
            type TouchUpEvent = UnusedEvent;
            type TouchMotionEvent = UnusedEvent;
            type TouchCancelEvent = UnusedEvent;
            type TouchFrameEvent = UnusedEvent;
            type TabletToolAxisEvent = UnusedEvent;
            type TabletToolProximityEvent = UnusedEvent;
            type TabletToolTipEvent = UnusedEvent;
            type TabletToolButtonEvent = UnusedEvent;
            type SwitchToggleEvent = UnusedEvent;
            type SpecialEvent = UnusedEvent;
        }

        #[derive(Default)]
        struct GestClient {
            compositor: Option<WlCompositor>,
            shm: Option<WlShm>,
            wm_base: Option<XdgWmBase>,
            seat: Option<WlSeat>,
            pointer: Option<WlPointer>,
            gestures: Option<ZwpPointerGesturesV1>,
            swipe: Option<ZwpPointerGestureSwipeV1>,
            pinch: Option<ZwpPointerGesturePinchV1>,
            hold: Option<ZwpPointerGestureHoldV1>,
            swipe_begins: Vec<u32>,
            swipe_updates: Vec<(f64, f64)>,
            swipe_ends: Vec<i32>,
            pinch_begins: Vec<u32>,
            pinch_updates: Vec<(f64, f64)>,
            pinch_ends: Vec<i32>,
            hold_begins: Vec<u32>,
            hold_ends: Vec<i32>,
        }

        impl Dispatch<WlRegistry, ()> for GestClient {
            fn event(
                state: &mut Self,
                reg: &WlRegistry,
                ev: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor =
                                Some(reg.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                        }
                        "wl_shm" => {
                            state.shm = Some(reg.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base =
                                Some(reg.bind::<XdgWmBase, _, _>(name, version.min(3), qh, ()));
                        }
                        "wl_seat" => {
                            state.seat =
                                Some(reg.bind::<WlSeat, _, _>(name, version.min(9), qh, ()));
                        }
                        "zwp_pointer_gestures_v1" => {
                            state.gestures = Some(reg.bind::<ZwpPointerGesturesV1, _, _>(
                                name,
                                version.min(3),
                                qh,
                                (),
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<WlCompositor, ()> for GestClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wayland_client::protocol::wl_compositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSurface, ()> for GestClient {
            fn event(
                _: &mut Self,
                _: &WlSurface,
                _: wayland_client::protocol::wl_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShm, ()> for GestClient {
            fn event(
                _: &mut Self,
                _: &WlShm,
                _: wayland_client::protocol::wl_shm::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShmPool, ()> for GestClient {
            fn event(
                _: &mut Self,
                _: &WlShmPool,
                _: wayland_client::protocol::wl_shm_pool::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlBuffer, ()> for GestClient {
            fn event(
                _: &mut Self,
                _: &WlBuffer,
                _: wayland_client::protocol::wl_buffer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<XdgWmBase, ()> for GestClient {
            fn event(
                _: &mut Self,
                wm: &XdgWmBase,
                ev: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = ev {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<XdgSurface, ()> for GestClient {
            fn event(
                _: &mut Self,
                xdg: &XdgSurface,
                ev: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = ev {
                    xdg.ack_configure(serial);
                }
            }
        }
        impl Dispatch<XdgToplevel, ()> for GestClient {
            fn event(
                _: &mut Self,
                _: &XdgToplevel,
                _: xdg_toplevel::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSeat, ()> for GestClient {
            fn event(
                state: &mut Self,
                seat: &WlSeat,
                ev: wl_seat::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_seat::Event::Capabilities {
                    capabilities: WEnum::Value(caps),
                } = ev
                    && caps.contains(wl_seat::Capability::Pointer)
                    && state.pointer.is_none()
                {
                    state.pointer = Some(seat.get_pointer(qh, ()));
                }
            }
        }
        impl Dispatch<WlPointer, ()> for GestClient {
            fn event(
                _: &mut Self,
                _: &WlPointer,
                _: wl_pointer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ZwpPointerGesturesV1, ()> for GestClient {
            fn event(
                _: &mut Self,
                _: &ZwpPointerGesturesV1,
                _: wayland_protocols::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ZwpPointerGestureSwipeV1, ()> for GestClient {
            fn event(
                state: &mut Self,
                _: &ZwpPointerGestureSwipeV1,
                ev: zwp_pointer_gesture_swipe_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match ev {
                    zwp_pointer_gesture_swipe_v1::Event::Begin { fingers, .. } => {
                        state.swipe_begins.push(fingers);
                    }
                    zwp_pointer_gesture_swipe_v1::Event::Update { dx, dy, .. } => {
                        state.swipe_updates.push((dx, dy));
                    }
                    zwp_pointer_gesture_swipe_v1::Event::End { cancelled, .. } => {
                        state.swipe_ends.push(cancelled);
                    }
                    _ => {}
                }
            }
        }
        impl Dispatch<ZwpPointerGesturePinchV1, ()> for GestClient {
            fn event(
                state: &mut Self,
                _: &ZwpPointerGesturePinchV1,
                ev: zwp_pointer_gesture_pinch_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match ev {
                    zwp_pointer_gesture_pinch_v1::Event::Begin { fingers, .. } => {
                        state.pinch_begins.push(fingers);
                    }
                    zwp_pointer_gesture_pinch_v1::Event::Update {
                        scale, rotation, ..
                    } => {
                        state.pinch_updates.push((scale, rotation));
                    }
                    zwp_pointer_gesture_pinch_v1::Event::End { cancelled, .. } => {
                        state.pinch_ends.push(cancelled);
                    }
                    _ => {}
                }
            }
        }
        impl Dispatch<ZwpPointerGestureHoldV1, ()> for GestClient {
            fn event(
                state: &mut Self,
                _: &ZwpPointerGestureHoldV1,
                ev: zwp_pointer_gesture_hold_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match ev {
                    zwp_pointer_gesture_hold_v1::Event::Begin { fingers, .. } => {
                        state.hold_begins.push(fingers);
                    }
                    zwp_pointer_gesture_hold_v1::Event::End { cancelled, .. } => {
                        state.hold_ends.push(cancelled);
                    }
                    _ => {}
                }
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-gestures-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        state.headless_mode = true;

        let (srv, cli_sock) = UnixStream::pair().expect("pair");
        let _server_client = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(cli_sock).expect("conn");
        let mut eq = conn.new_event_queue::<GestClient>();
        let qh = eq.handle();
        let mut cli = GestClient::default();
        let _reg = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    eq: &mut wayland_client::EventQueue<GestClient>,
                    cli: &mut GestClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(g) = eq.prepare_read() {
                    let _ = g.read();
                }
                let _ = eq.dispatch_pending(cli);
            }
        };

        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        let ptr = cli.pointer.clone().expect("wl_pointer");
        let gest = cli.gestures.clone().expect("zwp_pointer_gestures_v1");
        cli.swipe = Some(gest.get_swipe_gesture(&ptr, &qh, ()));
        cli.pinch = Some(gest.get_pinch_gesture(&ptr, &qh, ()));
        cli.hold = Some(gest.get_hold_gesture(&ptr, &qh, ()));

        let memfd = memfd_create(c"gest-win", MemfdFlags::CLOEXEC).expect("memfd");
        let file = std::fs::File::from(memfd);
        file.set_len(640 * 480 * 4).expect("set_len");
        let pool = cli
            .shm
            .as_ref()
            .expect("shm")
            .create_pool(file.as_fd(), 640 * 480 * 4, &qh, ());
        let buf = pool.create_buffer(0, 640, 480, 640 * 4, ShmFormat::Argb8888, &qh, ());
        let surf = cli
            .compositor
            .as_ref()
            .expect("comp")
            .create_surface(&qh, ());
        let xdg = cli
            .wm_base
            .as_ref()
            .expect("wm")
            .get_xdg_surface(&surf, &qh, ());
        let _tl = xdg.get_toplevel(&qh, ());
        surf.attach(Some(&buf), 0, 0);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

        state.apply_pointer_motion((200.0, 200.0).into(), 10);
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

        // 1. Default 3-finger swipe is compositor-owned (NOT forwarded to client).
        state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeBegin {
            event: MockBegin {
                fingers: 3,
                time_us: 10_000,
            },
        });
        assert_eq!(
            state.active_gesture_owner,
            Some(ActiveGestureOwner::CompositorWorkspace)
        );
        state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeUpdate {
            event: MockSwipeUpdate {
                dx: 12.0,
                dy: 0.0,
                time_us: 20_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeEnd {
            event: MockEnd {
                cancelled: false,
                time_us: 30_000,
            },
        });
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert!(
            cli.swipe_begins.is_empty(),
            "3-finger compositor swipe must not leak to client"
        );

        // 2. Default 4-finger swipe up opens overview (compositor-owned), swipe down closes it.
        state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeBegin {
            event: MockBegin {
                fingers: 4,
                time_us: 40_000,
            },
        });
        assert_eq!(
            state.active_gesture_owner,
            Some(ActiveGestureOwner::CompositorOverview)
        );
        state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeUpdate {
            event: MockSwipeUpdate {
                dx: 0.0,
                dy: -60.0,
                time_us: 50_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeEnd {
            event: MockEnd {
                cancelled: false,
                time_us: 60_000,
            },
        });
        assert!(
            state.core.is_overview_active(),
            "4-finger swipe up must open overview"
        );
        state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeBegin {
            event: MockBegin {
                fingers: 4,
                time_us: 70_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeUpdate {
            event: MockSwipeUpdate {
                dx: 0.0,
                dy: 60.0,
                time_us: 80_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeEnd {
            event: MockEnd {
                cancelled: false,
                time_us: 90_000,
            },
        });
        assert!(
            !state.core.is_overview_active(),
            "4-finger swipe down must close overview"
        );
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert!(cli.swipe_begins.is_empty());

        // 3. Disabling workspace_swipe_fingers (0) forwards 3-finger swipes to the client.
        state
            .update_input_override(|cfg| {
                cfg.gestures
                    .get_or_insert_with(Default::default)
                    .workspace_swipe_fingers = Some(0);
            })
            .expect("update gestures");
        state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeBegin {
            event: MockBegin {
                fingers: 3,
                time_us: 100_000,
            },
        });
        assert_eq!(
            state.active_gesture_owner,
            Some(ActiveGestureOwner::ClientSwipe)
        );
        state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeUpdate {
            event: MockSwipeUpdate {
                dx: 5.5,
                dy: -2.0,
                time_us: 110_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeEnd {
            event: MockEnd {
                cancelled: false,
                time_us: 120_000,
            },
        });
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert_eq!(cli.swipe_begins, vec![3]);
        assert_eq!(cli.swipe_updates.len(), 1);
        assert_eq!(cli.swipe_ends, vec![0]);

        // 4. Pinch & hold forward to client when pinch_to_client = true.
        state.handle_input_event::<GestBackend>(InputEvent::GesturePinchBegin {
            event: MockBegin {
                fingers: 2,
                time_us: 130_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GesturePinchUpdate {
            event: MockPinchUpdate {
                dx: 1.0,
                dy: 2.0,
                scale: 1.5,
                rot: 15.0,
                time_us: 140_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GesturePinchEnd {
            event: MockEnd {
                cancelled: false,
                time_us: 150_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GestureHoldBegin {
            event: MockBegin {
                fingers: 3,
                time_us: 160_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GestureHoldEnd {
            event: MockEnd {
                cancelled: false,
                time_us: 170_000,
            },
        });
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert_eq!(cli.pinch_begins, vec![2]);
        assert_eq!(cli.pinch_updates.len(), 1);
        assert_eq!(cli.pinch_ends, vec![0]);
        assert_eq!(cli.hold_begins, vec![3]);
        assert_eq!(cli.hold_ends, vec![0]);

        // 5. Disabling pinch_to_client suppresses pinch & hold delivery.
        cli.pinch_begins.clear();
        cli.hold_begins.clear();
        state
            .update_input_override(|cfg| {
                cfg.gestures
                    .get_or_insert_with(Default::default)
                    .pinch_to_client = Some(false);
            })
            .expect("disable pinch");
        state.handle_input_event::<GestBackend>(InputEvent::GesturePinchBegin {
            event: MockBegin {
                fingers: 2,
                time_us: 180_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GesturePinchEnd {
            event: MockEnd {
                cancelled: false,
                time_us: 190_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GestureHoldBegin {
            event: MockBegin {
                fingers: 2,
                time_us: 200_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GestureHoldEnd {
            event: MockEnd {
                cancelled: false,
                time_us: 210_000,
            },
        });
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert!(cli.pinch_begins.is_empty());
        assert!(cli.hold_begins.is_empty());

        // 6. Lock-screen isolation: re-enable pinch_to_client and lock; ZERO gestures may fire.
        state
            .update_input_override(|cfg| {
                cfg.gestures
                    .get_or_insert_with(Default::default)
                    .pinch_to_client = Some(true);
            })
            .expect("enable pinch");
        cli.swipe_begins.clear();
        cli.pinch_begins.clear();
        cli.hold_begins.clear();
        state.dispatch(Action::LockSession);
        state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeBegin {
            event: MockBegin {
                fingers: 4,
                time_us: 220_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeUpdate {
            event: MockSwipeUpdate {
                dx: 0.0,
                dy: -80.0,
                time_us: 230_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeEnd {
            event: MockEnd {
                cancelled: false,
                time_us: 240_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeBegin {
            event: MockBegin {
                fingers: 3,
                time_us: 250_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeEnd {
            event: MockEnd {
                cancelled: false,
                time_us: 260_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GesturePinchBegin {
            event: MockBegin {
                fingers: 2,
                time_us: 270_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GesturePinchEnd {
            event: MockEnd {
                cancelled: false,
                time_us: 280_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GestureHoldBegin {
            event: MockBegin {
                fingers: 2,
                time_us: 290_000,
            },
        });
        state.handle_input_event::<GestBackend>(InputEvent::GestureHoldEnd {
            event: MockEnd {
                cancelled: false,
                time_us: 300_000,
            },
        });
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert!(
            !state.core.is_overview_active(),
            "4-finger swipe must not open overview while locked"
        );
        assert!(cli.swipe_begins.is_empty());
        assert!(cli.pinch_begins.is_empty());
        assert!(cli.hold_begins.is_empty());
    }

    #[test]
    fn tablet_v2_stylus_delivery_and_fallback_pointer_synthesis() {
        use rustix::fs::{MemfdFlags, memfd_create};
        use smithay::backend::input::{
            AbsolutePositionEvent, ButtonState, Device, DeviceCapability, Event as InputEventTrait,
            InputBackend, ProximityState, TabletToolAxisEvent, TabletToolButtonEvent,
            TabletToolCapabilities, TabletToolDescriptor, TabletToolEvent,
            TabletToolProximityEvent, TabletToolTipEvent, TabletToolTipState, TabletToolType,
            UnusedEvent,
        };
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;
        use wayland_client::protocol::{
            wl_buffer::WlBuffer,
            wl_compositor::WlCompositor,
            wl_pointer::{self, WlPointer},
            wl_registry::{self, WlRegistry},
            wl_seat::{self, WlSeat},
            wl_shm::{Format as ShmFormat, WlShm},
            wl_shm_pool::WlShmPool,
            wl_surface::WlSurface,
        };
        use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
        use wayland_protocols::wp::tablet::zv2::client::{
            zwp_tablet_manager_v2::ZwpTabletManagerV2,
            zwp_tablet_pad_v2::ZwpTabletPadV2,
            zwp_tablet_seat_v2::{self, ZwpTabletSeatV2},
            zwp_tablet_tool_v2::{self, ZwpTabletToolV2},
            zwp_tablet_v2::ZwpTabletV2,
        };
        use wayland_protocols::xdg::shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        };

        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        struct StylusDev;
        impl Device for StylusDev {
            fn id(&self) -> String {
                "wacom0".to_owned()
            }
            fn name(&self) -> String {
                "Test Wacom Pen".to_owned()
            }
            fn has_capability(&self, cap: DeviceCapability) -> bool {
                cap == DeviceCapability::TabletTool
            }
            fn usb_id(&self) -> Option<(u32, u32)> {
                Some((0x056a, 0x0374))
            }
            fn syspath(&self) -> Option<std::path::PathBuf> {
                None
            }
        }

        fn mock_tool_desc() -> TabletToolDescriptor {
            TabletToolDescriptor {
                tool_type: TabletToolType::Pen,
                hardware_serial: 42,
                hardware_id_wacom: 7,
                capabilities: TabletToolCapabilities::PRESSURE | TabletToolCapabilities::TILT,
            }
        }

        struct MockTabletEvent {
            x: f64,
            y: f64,
            pressure: f64,
            tilt_x: f64,
            tilt_y: f64,
            proximity: ProximityState,
            tip: TabletToolTipState,
            button: u32,
            button_state: ButtonState,
            time_us: u64,
        }
        impl InputEventTrait<TabletTestBackend> for MockTabletEvent {
            fn time(&self) -> u64 {
                self.time_us
            }
            fn device(&self) -> StylusDev {
                StylusDev
            }
        }
        impl TabletToolEvent<TabletTestBackend> for MockTabletEvent {
            fn delta_x(&self) -> f64 {
                0.0
            }
            fn delta_y(&self) -> f64 {
                0.0
            }
            fn distance(&self) -> f64 {
                0.0
            }
            fn distance_has_changed(&self) -> bool {
                false
            }
            fn pressure(&self) -> f64 {
                self.pressure
            }
            fn pressure_has_changed(&self) -> bool {
                true
            }
            fn slider_position(&self) -> f64 {
                0.0
            }
            fn slider_has_changed(&self) -> bool {
                false
            }
            fn tilt_x(&self) -> f64 {
                self.tilt_x
            }
            fn tilt_x_has_changed(&self) -> bool {
                true
            }
            fn tilt_y(&self) -> f64 {
                self.tilt_y
            }
            fn tilt_y_has_changed(&self) -> bool {
                true
            }
            fn rotation(&self) -> f64 {
                0.0
            }
            fn rotation_has_changed(&self) -> bool {
                false
            }
            fn wheel_delta(&self) -> f64 {
                0.0
            }
            fn wheel_delta_discrete(&self) -> i32 {
                0
            }
            fn wheel_has_changed(&self) -> bool {
                false
            }
            fn tool(&self) -> TabletToolDescriptor {
                mock_tool_desc()
            }
        }
        impl AbsolutePositionEvent<TabletTestBackend> for MockTabletEvent {
            fn x(&self) -> f64 {
                self.x
            }
            fn y(&self) -> f64 {
                self.y
            }
            fn x_transformed(&self, width: i32) -> f64 {
                self.x * f64::from(width)
            }
            fn y_transformed(&self, height: i32) -> f64 {
                self.y * f64::from(height)
            }
        }
        impl TabletToolAxisEvent<TabletTestBackend> for MockTabletEvent {}
        impl TabletToolProximityEvent<TabletTestBackend> for MockTabletEvent {
            fn state(&self) -> ProximityState {
                self.proximity
            }
        }
        impl TabletToolTipEvent<TabletTestBackend> for MockTabletEvent {
            fn tip_state(&self) -> TabletToolTipState {
                self.tip
            }
        }
        impl TabletToolButtonEvent<TabletTestBackend> for MockTabletEvent {
            fn button(&self) -> u32 {
                self.button
            }
            fn seat_button_count(&self) -> u32 {
                1
            }
            fn button_state(&self) -> ButtonState {
                self.button_state
            }
        }

        struct TabletTestBackend;
        impl InputBackend for TabletTestBackend {
            type Device = StylusDev;
            type KeyboardKeyEvent = UnusedEvent;
            type PointerAxisEvent = UnusedEvent;
            type PointerButtonEvent = UnusedEvent;
            type PointerMotionEvent = UnusedEvent;
            type PointerMotionAbsoluteEvent = UnusedEvent;
            type GestureSwipeBeginEvent = UnusedEvent;
            type GestureSwipeUpdateEvent = UnusedEvent;
            type GestureSwipeEndEvent = UnusedEvent;
            type GesturePinchBeginEvent = UnusedEvent;
            type GesturePinchUpdateEvent = UnusedEvent;
            type GesturePinchEndEvent = UnusedEvent;
            type GestureHoldBeginEvent = UnusedEvent;
            type GestureHoldEndEvent = UnusedEvent;
            type TouchDownEvent = UnusedEvent;
            type TouchUpEvent = UnusedEvent;
            type TouchMotionEvent = UnusedEvent;
            type TouchCancelEvent = UnusedEvent;
            type TouchFrameEvent = UnusedEvent;
            type TabletToolAxisEvent = MockTabletEvent;
            type TabletToolProximityEvent = MockTabletEvent;
            type TabletToolTipEvent = MockTabletEvent;
            type TabletToolButtonEvent = MockTabletEvent;
            type SwitchToggleEvent = UnusedEvent;
            type SpecialEvent = UnusedEvent;
        }

        #[derive(Default)]
        struct TabletClient {
            bind_tablet: bool,
            compositor: Option<WlCompositor>,
            shm: Option<WlShm>,
            wm_base: Option<XdgWmBase>,
            seat: Option<WlSeat>,
            pointer: Option<WlPointer>,
            tablet_manager: Option<ZwpTabletManagerV2>,
            tablet_seat: Option<ZwpTabletSeatV2>,
            tablets: Vec<ZwpTabletV2>,
            tools: Vec<ZwpTabletToolV2>,
            proximity_ins: usize,
            proximity_outs: usize,
            tool_motions: Vec<(f64, f64)>,
            tool_pressures: Vec<u32>,
            tool_tilts: Vec<(f64, f64)>,
            tool_downs: Vec<u32>,
            tool_ups: usize,
            tool_buttons: Vec<(u32, u32)>,
            pointer_motions: Vec<(f64, f64)>,
            pointer_buttons: Vec<(u32, wl_pointer::ButtonState)>,
        }

        impl Dispatch<WlRegistry, ()> for TabletClient {
            fn event(
                state: &mut Self,
                reg: &WlRegistry,
                ev: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor =
                                Some(reg.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                        }
                        "wl_shm" => {
                            state.shm = Some(reg.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base =
                                Some(reg.bind::<XdgWmBase, _, _>(name, version.min(3), qh, ()));
                        }
                        "wl_seat" => {
                            state.seat =
                                Some(reg.bind::<WlSeat, _, _>(name, version.min(9), qh, ()));
                        }
                        "zwp_tablet_manager_v2" if state.bind_tablet => {
                            state.tablet_manager = Some(reg.bind::<ZwpTabletManagerV2, _, _>(
                                name,
                                version.min(1),
                                qh,
                                (),
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<WlCompositor, ()> for TabletClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wayland_client::protocol::wl_compositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSurface, ()> for TabletClient {
            fn event(
                _: &mut Self,
                _: &WlSurface,
                _: wayland_client::protocol::wl_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShm, ()> for TabletClient {
            fn event(
                _: &mut Self,
                _: &WlShm,
                _: wayland_client::protocol::wl_shm::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShmPool, ()> for TabletClient {
            fn event(
                _: &mut Self,
                _: &WlShmPool,
                _: wayland_client::protocol::wl_shm_pool::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlBuffer, ()> for TabletClient {
            fn event(
                _: &mut Self,
                _: &WlBuffer,
                _: wayland_client::protocol::wl_buffer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<XdgWmBase, ()> for TabletClient {
            fn event(
                _: &mut Self,
                wm: &XdgWmBase,
                ev: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = ev {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<XdgSurface, ()> for TabletClient {
            fn event(
                _: &mut Self,
                xdg: &XdgSurface,
                ev: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = ev {
                    xdg.ack_configure(serial);
                }
            }
        }
        impl Dispatch<XdgToplevel, ()> for TabletClient {
            fn event(
                _: &mut Self,
                _: &XdgToplevel,
                _: xdg_toplevel::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSeat, ()> for TabletClient {
            fn event(
                state: &mut Self,
                seat: &WlSeat,
                ev: wl_seat::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_seat::Event::Capabilities {
                    capabilities: WEnum::Value(caps),
                } = ev
                    && caps.contains(wl_seat::Capability::Pointer)
                    && state.pointer.is_none()
                {
                    state.pointer = Some(seat.get_pointer(qh, ()));
                }
            }
        }
        impl Dispatch<WlPointer, ()> for TabletClient {
            fn event(
                state: &mut Self,
                _: &WlPointer,
                ev: wl_pointer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match ev {
                    wl_pointer::Event::Motion {
                        surface_x,
                        surface_y,
                        ..
                    } => state.pointer_motions.push((surface_x, surface_y)),
                    wl_pointer::Event::Button {
                        button,
                        state: WEnum::Value(st),
                        ..
                    } => state.pointer_buttons.push((button, st)),
                    _ => {}
                }
            }
        }
        impl Dispatch<ZwpTabletManagerV2, ()> for TabletClient {
            fn event(
                _: &mut Self,
                _: &ZwpTabletManagerV2,
                _: wayland_protocols::wp::tablet::zv2::client::zwp_tablet_manager_v2::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ZwpTabletSeatV2, ()> for TabletClient {
            fn event(
                state: &mut Self,
                _: &ZwpTabletSeatV2,
                ev: zwp_tablet_seat_v2::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match ev {
                    zwp_tablet_seat_v2::Event::TabletAdded { id } => state.tablets.push(id),
                    zwp_tablet_seat_v2::Event::ToolAdded { id } => state.tools.push(id),
                    _ => {}
                }
            }
            wayland_client::event_created_child!(TabletClient, ZwpTabletSeatV2, [
                zwp_tablet_seat_v2::EVT_TABLET_ADDED_OPCODE => (ZwpTabletV2, ()),
                zwp_tablet_seat_v2::EVT_TOOL_ADDED_OPCODE => (ZwpTabletToolV2, ()),
                zwp_tablet_seat_v2::EVT_PAD_ADDED_OPCODE => (ZwpTabletPadV2, ()),
            ]);
        }
        impl Dispatch<ZwpTabletV2, ()> for TabletClient {
            fn event(
                _: &mut Self,
                _: &ZwpTabletV2,
                _: wayland_protocols::wp::tablet::zv2::client::zwp_tablet_v2::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ZwpTabletPadV2, ()> for TabletClient {
            fn event(
                _: &mut Self,
                _: &ZwpTabletPadV2,
                _: wayland_protocols::wp::tablet::zv2::client::zwp_tablet_pad_v2::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ZwpTabletToolV2, ()> for TabletClient {
            fn event(
                state: &mut Self,
                _: &ZwpTabletToolV2,
                ev: zwp_tablet_tool_v2::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match ev {
                    zwp_tablet_tool_v2::Event::ProximityIn { .. } => state.proximity_ins += 1,
                    zwp_tablet_tool_v2::Event::ProximityOut => state.proximity_outs += 1,
                    zwp_tablet_tool_v2::Event::Motion { x, y } => state.tool_motions.push((x, y)),
                    zwp_tablet_tool_v2::Event::Pressure { pressure } => {
                        state.tool_pressures.push(pressure);
                    }
                    zwp_tablet_tool_v2::Event::Tilt { tilt_x, tilt_y } => {
                        state.tool_tilts.push((tilt_x, tilt_y));
                    }
                    zwp_tablet_tool_v2::Event::Down { serial } => state.tool_downs.push(serial),
                    zwp_tablet_tool_v2::Event::Up => state.tool_ups += 1,
                    zwp_tablet_tool_v2::Event::Button {
                        button,
                        state: WEnum::Value(st),
                        ..
                    } => state.tool_buttons.push((button, st as u32)),
                    _ => {}
                }
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-tablet-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        state.headless_mode = true;

        let pump_two = |display: &mut Display<KylverState>,
                        state: &mut KylverState,
                        conn_a: &Connection,
                        eq_a: &mut wayland_client::EventQueue<TabletClient>,
                        cli_a: &mut TabletClient,
                        conn_b: &Connection,
                        eq_b: &mut wayland_client::EventQueue<TabletClient>,
                        cli_b: &mut TabletClient| {
            for _ in 0..4 {
                let _ = conn_a.flush();
                let _ = conn_b.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(g) = eq_a.prepare_read() {
                    let _ = g.read();
                }
                let _ = eq_a.dispatch_pending(cli_a);
                if let Some(g) = eq_b.prepare_read() {
                    let _ = g.read();
                }
                let _ = eq_b.dispatch_pending(cli_b);
            }
        };

        let (srv_a, sock_a) = UnixStream::pair().expect("pair A");
        let server_client_a = display
            .handle()
            .insert_client(srv_a, Arc::new(ClientState::default()))
            .expect("insert A");
        let conn_a = Connection::from_socket(sock_a).expect("conn A");
        let mut eq_a = conn_a.new_event_queue::<TabletClient>();
        let qh_a = eq_a.handle();
        let mut cli_a = TabletClient {
            bind_tablet: true,
            ..TabletClient::default()
        };
        let _reg_a = conn_a.display().get_registry(&qh_a, ());

        let (srv_b, sock_b) = UnixStream::pair().expect("pair B");
        let _server_client_b = display
            .handle()
            .insert_client(srv_b, Arc::new(ClientState::default()))
            .expect("insert B");
        let conn_b = Connection::from_socket(sock_b).expect("conn B");
        let mut eq_b = conn_b.new_event_queue::<TabletClient>();
        let qh_b = eq_b.handle();
        let mut cli_b = TabletClient {
            bind_tablet: false,
            ..TabletClient::default()
        };
        let _reg_b = conn_b.display().get_registry(&qh_b, ());

        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );
        let mgr = cli_a.tablet_manager.clone().expect("zwp_tablet_manager_v2");
        let seat_a = cli_a.seat.clone().expect("seat A");
        cli_a.tablet_seat = Some(mgr.get_tablet_seat(&seat_a, &qh_a, ()));
        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );

        let make_window =
            |cli: &TabletClient, qh: &QueueHandle<TabletClient>, name: &std::ffi::CStr| {
                let memfd = memfd_create(name, MemfdFlags::CLOEXEC).expect("memfd");
                let file = std::fs::File::from(memfd);
                file.set_len(500 * 400 * 4).expect("set_len");
                let pool =
                    cli.shm
                        .as_ref()
                        .expect("shm")
                        .create_pool(file.as_fd(), 500 * 400 * 4, qh, ());
                let buf = pool.create_buffer(0, 500, 400, 500 * 4, ShmFormat::Argb8888, qh, ());
                let surf = cli
                    .compositor
                    .as_ref()
                    .expect("comp")
                    .create_surface(qh, ());
                let xdg = cli
                    .wm_base
                    .as_ref()
                    .expect("wm")
                    .get_xdg_surface(&surf, qh, ());
                let tl = xdg.get_toplevel(qh, ());
                surf.attach(Some(&buf), 0, 0);
                surf.commit();
                (file, pool, buf, surf, xdg, tl)
            };
        let _objs_a = make_window(&cli_a, &qh_a, c"tablet-a");
        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );
        let win_a = *state.windows.keys().next().expect("win_a");

        let _objs_b = make_window(&cli_b, &qh_b, c"tablet-b");
        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );
        let win_b = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != win_a)
            .expect("win_b");

        state.dispatch(Action::SetFloatingRect {
            id: win_a,
            rect: Rect::new(50.0, 50.0, 500.0, 400.0),
        });
        state.dispatch(Action::SetFloatingRect {
            id: win_b,
            rect: Rect::new(650.0, 50.0, 500.0, 400.0),
        });
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }

        // 1. Stylus over Client A (tablet-aware): delivers zwp_tablet_tool_v2 events.
        let mk_ev = |px: f64,
                     py: f64,
                     prox: ProximityState,
                     tip: TabletToolTipState,
                     btn: u32,
                     btn_st: ButtonState,
                     t: u64| MockTabletEvent {
            x: px / 1280.0,
            y: py / 720.0,
            pressure: 0.5,
            tilt_x: 12.0,
            tilt_y: -8.0,
            proximity: prox,
            tip,
            button: btn,
            button_state: btn_st,
            time_us: t,
        };
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolProximity {
            event: mk_ev(
                200.0,
                200.0,
                ProximityState::In,
                TabletToolTipState::Up,
                0,
                ButtonState::Released,
                10_000,
            ),
        });
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolAxis {
            event: mk_ev(
                220.0,
                210.0,
                ProximityState::In,
                TabletToolTipState::Up,
                0,
                ButtonState::Released,
                20_000,
            ),
        });
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
            event: mk_ev(
                220.0,
                210.0,
                ProximityState::In,
                TabletToolTipState::Down,
                0,
                ButtonState::Released,
                30_000,
            ),
        });
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolButton {
            event: mk_ev(
                220.0,
                210.0,
                ProximityState::In,
                TabletToolTipState::Down,
                0x14b,
                ButtonState::Pressed,
                35_000,
            ),
        });
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
            event: mk_ev(
                220.0,
                210.0,
                ProximityState::In,
                TabletToolTipState::Up,
                0,
                ButtonState::Released,
                40_000,
            ),
        });
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolProximity {
            event: mk_ev(
                220.0,
                210.0,
                ProximityState::Out,
                TabletToolTipState::Up,
                0,
                ButtonState::Released,
                50_000,
            ),
        });
        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );

        assert!(
            !cli_a.tablets.is_empty(),
            "Client A must receive tablet_added"
        );
        assert!(!cli_a.tools.is_empty(), "Client A must receive tool_added");
        assert!(cli_a.proximity_ins >= 1);
        assert!(cli_a.proximity_outs >= 1);
        assert!(!cli_a.tool_motions.is_empty());
        assert!(!cli_a.tool_pressures.is_empty());
        assert!(!cli_a.tool_tilts.is_empty());
        assert_eq!(cli_a.tool_downs.len(), 1);
        assert_eq!(cli_a.tool_ups, 1);
        assert!(!cli_a.tool_buttons.is_empty());
        assert!((state.pointer_location.x - 220.0).abs() < 1.0);
        assert!(
            state.is_recent_input_serial(
                Serial::from(cli_a.tool_downs[0]),
                &server_client_a.id(),
                Instant::now()
            ),
            "Tablet tip down serial must validate for receiving Client A"
        );

        // 2. Stylus over Client B (no zwp_tablet_v2): synthesizes wl_pointer motion + BTN_LEFT.
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolProximity {
            event: mk_ev(
                800.0,
                200.0,
                ProximityState::In,
                TabletToolTipState::Up,
                0,
                ButtonState::Released,
                60_000,
            ),
        });
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolAxis {
            event: mk_ev(
                820.0,
                220.0,
                ProximityState::In,
                TabletToolTipState::Up,
                0,
                ButtonState::Released,
                70_000,
            ),
        });
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
            event: mk_ev(
                820.0,
                220.0,
                ProximityState::In,
                TabletToolTipState::Down,
                0,
                ButtonState::Released,
                80_000,
            ),
        });
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
            event: mk_ev(
                820.0,
                220.0,
                ProximityState::In,
                TabletToolTipState::Up,
                0,
                ButtonState::Released,
                90_000,
            ),
        });
        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );
        assert!(
            !cli_b.pointer_motions.is_empty(),
            "Client B must receive fallback pointer motion"
        );
        assert!(
            cli_b
                .pointer_buttons
                .contains(&(0x110, wl_pointer::ButtonState::Pressed))
                && cli_b
                    .pointer_buttons
                    .contains(&(0x110, wl_pointer::ButtonState::Released)),
            "Client B must receive fallback BTN_LEFT press & release: {:?}",
            cli_b.pointer_buttons
        );

        // Regression 4a & 4b: fallback tip-down drag & side button press started over Client B,
        // dragged onto tablet-aware Client A, and released over Client A must pair cleanly on the
        // fallback pointer path without sticking BTN_LEFT/BTN_RIGHT or leaking tablet events to A.
        cli_a.proximity_ins = 0;
        cli_a.tool_motions.clear();
        cli_a.tool_downs.clear();
        cli_a.tool_ups = 0;
        cli_b.pointer_buttons.clear();
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
            event: mk_ev(
                820.0,
                220.0,
                ProximityState::In,
                TabletToolTipState::Down,
                0,
                ButtonState::Released,
                91_000,
            ),
        });
        assert!(state.tablet_fallback_tip_down);
        // Drag across onto Client A (200, 200) while tip is down.
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolAxis {
            event: mk_ev(
                200.0,
                200.0,
                ProximityState::In,
                TabletToolTipState::Down,
                0,
                ButtonState::Released,
                92_000,
            ),
        });
        // Release tip over Client A.
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
            event: mk_ev(
                200.0,
                200.0,
                ProximityState::In,
                TabletToolTipState::Up,
                0,
                ButtonState::Released,
                93_000,
            ),
        });
        // Press side button (BTN_STYLUS -> BTN_RIGHT=0x111) over Client B, move onto Client A, release.
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolAxis {
            event: mk_ev(
                820.0,
                220.0,
                ProximityState::In,
                TabletToolTipState::Up,
                0,
                ButtonState::Released,
                94_000,
            ),
        });
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolButton {
            event: mk_ev(
                820.0,
                220.0,
                ProximityState::In,
                TabletToolTipState::Up,
                0x14b,
                ButtonState::Pressed,
                95_000,
            ),
        });
        assert!(state.tablet_fallback_buttons.contains(&0x111));
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolAxis {
            event: mk_ev(
                200.0,
                200.0,
                ProximityState::In,
                TabletToolTipState::Up,
                0,
                ButtonState::Released,
                96_000,
            ),
        });
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolButton {
            event: mk_ev(
                200.0,
                200.0,
                ProximityState::In,
                TabletToolTipState::Up,
                0x14b,
                ButtonState::Released,
                97_000,
            ),
        });
        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );
        assert!(
            !state.tablet_fallback_tip_down,
            "fallback tip-down must clear after cross-surface tip-up"
        );
        assert!(
            state.tablet_fallback_buttons.is_empty(),
            "fallback buttons must clear after cross-surface button release"
        );
        assert_eq!(
            cli_a.tool_ups, 0,
            "Client A must not receive stray tablet tip_up from Client B's fallback drag"
        );
        assert!(
            cli_b
                .pointer_buttons
                .contains(&(0x110, wl_pointer::ButtonState::Pressed))
                && cli_b
                    .pointer_buttons
                    .contains(&(0x110, wl_pointer::ButtonState::Released)),
            "Client B must receive matched BTN_LEFT press & release across surface transition"
        );
        assert!(
            cli_b
                .pointer_buttons
                .contains(&(0x111, wl_pointer::ButtonState::Pressed))
                && cli_b
                    .pointer_buttons
                    .contains(&(0x111, wl_pointer::ButtonState::Released)),
            "Client B must receive matched BTN_RIGHT press & release across surface transition"
        );

        // Regression 3: overview isolation — tablet events over Client A while overview is active
        // must NEVER deliver zwp_tablet_tool_v2 events to Client A.
        state.dispatch(Action::OpenOverview);
        assert!(state.core.is_overview_active());
        cli_a.proximity_ins = 0;
        cli_a.tool_motions.clear();
        cli_a.tool_downs.clear();
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolProximity {
            event: mk_ev(
                200.0,
                200.0,
                ProximityState::In,
                TabletToolTipState::Up,
                0,
                ButtonState::Released,
                98_000,
            ),
        });
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolAxis {
            event: mk_ev(
                210.0,
                210.0,
                ProximityState::In,
                TabletToolTipState::Up,
                0,
                ButtonState::Released,
                98_500,
            ),
        });
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
            event: mk_ev(
                210.0,
                210.0,
                ProximityState::In,
                TabletToolTipState::Down,
                0,
                ButtonState::Released,
                99_000,
            ),
        });
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
            event: mk_ev(
                210.0,
                210.0,
                ProximityState::In,
                TabletToolTipState::Up,
                0,
                ButtonState::Released,
                99_500,
            ),
        });
        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );
        assert_eq!(
            cli_a.proximity_ins, 0,
            "overview must block tablet proximity_in to background Client A"
        );
        assert!(
            cli_a.tool_motions.is_empty() && cli_a.tool_downs.is_empty(),
            "overview must block tablet motion/down to background Client A"
        );

        // 3. Lock-screen isolation: ZERO tablet or fallback pointer events may leak while locked.
        cli_a.proximity_ins = 0;
        cli_a.tool_motions.clear();
        cli_a.tool_downs.clear();
        cli_b.pointer_motions.clear();
        cli_b.pointer_buttons.clear();
        state.dispatch(Action::LockSession);
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolProximity {
            event: mk_ev(
                200.0,
                200.0,
                ProximityState::In,
                TabletToolTipState::Up,
                0,
                ButtonState::Released,
                100_000,
            ),
        });
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
            event: mk_ev(
                200.0,
                200.0,
                ProximityState::In,
                TabletToolTipState::Down,
                0,
                ButtonState::Released,
                110_000,
            ),
        });
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
            event: mk_ev(
                820.0,
                220.0,
                ProximityState::In,
                TabletToolTipState::Down,
                0,
                ButtonState::Released,
                120_000,
            ),
        });
        pump_two(
            &mut display,
            &mut state,
            &conn_a,
            &mut eq_a,
            &mut cli_a,
            &conn_b,
            &mut eq_b,
            &mut cli_b,
        );
        assert_eq!(cli_a.proximity_ins, 0);
        assert!(cli_a.tool_motions.is_empty());
        assert!(cli_a.tool_downs.is_empty());
        assert!(cli_b.pointer_motions.is_empty());
        assert!(cli_b.pointer_buttons.is_empty());
    }

    #[test]
    fn pointer_axis_applies_per_device_scroll_factor() {
        use rustix::fs::{MemfdFlags, memfd_create};
        use smithay::backend::input::{
            Axis, AxisRelativeDirection, AxisSource, Device, DeviceCapability,
            Event as InputEventTrait, InputBackend, PointerAxisEvent, UnusedEvent,
        };
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;
        use wayland_client::protocol::{
            wl_buffer::WlBuffer,
            wl_compositor::WlCompositor,
            wl_pointer::{self, WlPointer},
            wl_registry::{self, WlRegistry},
            wl_seat::{self, WlSeat},
            wl_shm::{Format as ShmFormat, WlShm},
            wl_shm_pool::WlShmPool,
            wl_surface::WlSurface,
        };
        use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
        use wayland_protocols::xdg::shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        };

        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        struct ScaledDev;
        impl Device for ScaledDev {
            fn id(&self) -> String {
                "mouse-scaled".to_owned()
            }
            fn name(&self) -> String {
                "Scaled Mouse".to_owned()
            }
            fn has_capability(&self, cap: DeviceCapability) -> bool {
                cap == DeviceCapability::Pointer
            }
            fn usb_id(&self) -> Option<(u32, u32)> {
                None
            }
            fn syspath(&self) -> Option<std::path::PathBuf> {
                None
            }
        }

        struct ScaledAxisEvent;
        impl InputEventTrait<ScaledBackend> for ScaledAxisEvent {
            fn time(&self) -> u64 {
                20_000
            }
            fn device(&self) -> ScaledDev {
                ScaledDev
            }
        }
        impl PointerAxisEvent<ScaledBackend> for ScaledAxisEvent {
            fn amount(&self, axis: Axis) -> Option<f64> {
                match axis {
                    Axis::Vertical => Some(15.0),
                    Axis::Horizontal => None,
                }
            }
            fn amount_v120(&self, axis: Axis) -> Option<f64> {
                match axis {
                    Axis::Vertical => Some(120.0),
                    Axis::Horizontal => None,
                }
            }
            fn source(&self) -> AxisSource {
                AxisSource::Wheel
            }
            fn relative_direction(&self, _: Axis) -> AxisRelativeDirection {
                AxisRelativeDirection::Identical
            }
        }

        struct ScaledBackend;
        impl InputBackend for ScaledBackend {
            type Device = ScaledDev;
            type KeyboardKeyEvent = UnusedEvent;
            type PointerAxisEvent = ScaledAxisEvent;
            type PointerButtonEvent = UnusedEvent;
            type PointerMotionEvent = UnusedEvent;
            type PointerMotionAbsoluteEvent = UnusedEvent;
            type GestureSwipeBeginEvent = UnusedEvent;
            type GestureSwipeUpdateEvent = UnusedEvent;
            type GestureSwipeEndEvent = UnusedEvent;
            type GesturePinchBeginEvent = UnusedEvent;
            type GesturePinchUpdateEvent = UnusedEvent;
            type GesturePinchEndEvent = UnusedEvent;
            type GestureHoldBeginEvent = UnusedEvent;
            type GestureHoldEndEvent = UnusedEvent;
            type TouchDownEvent = UnusedEvent;
            type TouchUpEvent = UnusedEvent;
            type TouchMotionEvent = UnusedEvent;
            type TouchCancelEvent = UnusedEvent;
            type TouchFrameEvent = UnusedEvent;
            type TabletToolAxisEvent = UnusedEvent;
            type TabletToolProximityEvent = UnusedEvent;
            type TabletToolTipEvent = UnusedEvent;
            type TabletToolButtonEvent = UnusedEvent;
            type SwitchToggleEvent = UnusedEvent;
            type SpecialEvent = UnusedEvent;
        }

        #[derive(Default)]
        struct ScaledClient {
            compositor: Option<WlCompositor>,
            shm: Option<WlShm>,
            wm_base: Option<XdgWmBase>,
            seat: Option<WlSeat>,
            pointer: Option<WlPointer>,
            axis_values: Vec<(wl_pointer::Axis, f64)>,
            axis_v120s: Vec<(wl_pointer::Axis, i32)>,
        }
        impl Dispatch<WlRegistry, ()> for ScaledClient {
            fn event(
                state: &mut Self,
                reg: &WlRegistry,
                ev: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor =
                                Some(reg.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()))
                        }
                        "wl_shm" => {
                            state.shm = Some(reg.bind::<WlShm, _, _>(name, version.min(1), qh, ()))
                        }
                        "xdg_wm_base" => {
                            state.wm_base =
                                Some(reg.bind::<XdgWmBase, _, _>(name, version.min(3), qh, ()))
                        }
                        "wl_seat" => {
                            state.seat =
                                Some(reg.bind::<WlSeat, _, _>(name, version.min(9), qh, ()))
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<WlCompositor, ()> for ScaledClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wayland_client::protocol::wl_compositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSurface, ()> for ScaledClient {
            fn event(
                _: &mut Self,
                _: &WlSurface,
                _: wayland_client::protocol::wl_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShm, ()> for ScaledClient {
            fn event(
                _: &mut Self,
                _: &WlShm,
                _: wayland_client::protocol::wl_shm::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShmPool, ()> for ScaledClient {
            fn event(
                _: &mut Self,
                _: &WlShmPool,
                _: wayland_client::protocol::wl_shm_pool::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlBuffer, ()> for ScaledClient {
            fn event(
                _: &mut Self,
                _: &WlBuffer,
                _: wayland_client::protocol::wl_buffer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<XdgWmBase, ()> for ScaledClient {
            fn event(
                _: &mut Self,
                wm: &XdgWmBase,
                ev: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = ev {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<XdgSurface, ()> for ScaledClient {
            fn event(
                _: &mut Self,
                xdg: &XdgSurface,
                ev: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = ev {
                    xdg.ack_configure(serial);
                }
            }
        }
        impl Dispatch<XdgToplevel, ()> for ScaledClient {
            fn event(
                _: &mut Self,
                _: &XdgToplevel,
                _: xdg_toplevel::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSeat, ()> for ScaledClient {
            fn event(
                state: &mut Self,
                seat: &WlSeat,
                ev: wl_seat::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_seat::Event::Capabilities {
                    capabilities: WEnum::Value(caps),
                } = ev
                    && caps.contains(wl_seat::Capability::Pointer)
                    && state.pointer.is_none()
                {
                    state.pointer = Some(seat.get_pointer(qh, ()));
                }
            }
        }
        impl Dispatch<WlPointer, ()> for ScaledClient {
            fn event(
                state: &mut Self,
                _: &WlPointer,
                ev: wl_pointer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match ev {
                    wl_pointer::Event::Axis {
                        axis: WEnum::Value(ax),
                        value,
                        ..
                    } => {
                        state.axis_values.push((ax, value));
                    }
                    wl_pointer::Event::AxisValue120 {
                        axis: WEnum::Value(ax),
                        value120,
                    } => {
                        state.axis_v120s.push((ax, value120));
                    }
                    _ => {}
                }
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-scroll-factor-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        state.headless_mode = true;

        let (srv, sock) = UnixStream::pair().expect("pair");
        let _sc = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert");
        let conn = Connection::from_socket(sock).expect("conn");
        let mut eq = conn.new_event_queue::<ScaledClient>();
        let qh = eq.handle();
        let mut cli = ScaledClient::default();
        let _reg = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    eq: &mut wayland_client::EventQueue<ScaledClient>,
                    cli: &mut ScaledClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(g) = eq.prepare_read() {
                    let _ = g.read();
                }
                let _ = eq.dispatch_pending(cli);
            }
        };

        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        let memfd = memfd_create(c"scaled-win", MemfdFlags::CLOEXEC).expect("memfd");
        let file = std::fs::File::from(memfd);
        file.set_len(640 * 480 * 4).expect("set_len");
        let pool = cli
            .shm
            .as_ref()
            .expect("shm")
            .create_pool(file.as_fd(), 640 * 480 * 4, &qh, ());
        let buf = pool.create_buffer(0, 640, 480, 640 * 4, ShmFormat::Argb8888, &qh, ());
        let surf = cli
            .compositor
            .as_ref()
            .expect("comp")
            .create_surface(&qh, ());
        let xdg = cli
            .wm_base
            .as_ref()
            .expect("wm")
            .get_xdg_surface(&surf, &qh, ());
        let _tl = xdg.get_toplevel(&qh, ());
        surf.attach(Some(&buf), 0, 0);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

        state.apply_pointer_motion((200.0, 200.0).into(), 10);
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

        let mut factors = HashMap::new();
        factors.insert("mouse-scaled".to_owned(), 2.0);
        state.sync_device_registry_state(Vec::new(), factors, HashMap::new());

        state.handle_input_event::<ScaledBackend>(InputEvent::PointerAxis {
            event: ScaledAxisEvent,
        });
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

        assert!(
            cli.axis_values
                .iter()
                .any(|&(ax, v)| ax == wl_pointer::Axis::VerticalScroll && (v - 30.0).abs() < 0.01),
            "expected scaled axis value 30.0, got {:?}",
            cli.axis_values
        );
        assert!(
            cli.axis_v120s
                .contains(&(wl_pointer::Axis::VerticalScroll, 240)),
            "expected scaled v120=240, got {:?}",
            cli.axis_v120s
        );
    }

    #[test]
    fn reset_input_state_for_session_pause_clears_modifiers_touches_and_gestures() {
        use rustix::fs::{MemfdFlags, memfd_create};
        use smithay::backend::input::{KeyState, Keycode, TouchSlot};
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;
        use wayland_client::protocol::{
            wl_buffer::WlBuffer,
            wl_compositor::WlCompositor,
            wl_pointer::{self, WlPointer},
            wl_registry::{self, WlRegistry},
            wl_seat::{self, WlSeat},
            wl_shm::{Format as ShmFormat, WlShm},
            wl_shm_pool::WlShmPool,
            wl_surface::WlSurface,
            wl_touch::{self, WlTouch},
        };
        use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
        use wayland_protocols::wp::pointer_gestures::zv1::client::{
            zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1},
            zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
        };
        use wayland_protocols::xdg::shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        };

        #[derive(Default)]
        struct PauseClient {
            compositor: Option<WlCompositor>,
            shm: Option<WlShm>,
            wm_base: Option<XdgWmBase>,
            seat: Option<WlSeat>,
            pointer: Option<WlPointer>,
            touch: Option<WlTouch>,
            gestures: Option<ZwpPointerGesturesV1>,
            pinch: Option<ZwpPointerGesturePinchV1>,
            touch_cancels: usize,
            pinch_ends: Vec<i32>,
        }
        impl Dispatch<WlRegistry, ()> for PauseClient {
            fn event(
                state: &mut Self,
                reg: &WlRegistry,
                ev: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor =
                                Some(reg.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()))
                        }
                        "wl_shm" => {
                            state.shm = Some(reg.bind::<WlShm, _, _>(name, version.min(1), qh, ()))
                        }
                        "xdg_wm_base" => {
                            state.wm_base =
                                Some(reg.bind::<XdgWmBase, _, _>(name, version.min(3), qh, ()))
                        }
                        "wl_seat" => {
                            state.seat =
                                Some(reg.bind::<WlSeat, _, _>(name, version.min(9), qh, ()))
                        }
                        "zwp_pointer_gestures_v1" => {
                            state.gestures = Some(reg.bind::<ZwpPointerGesturesV1, _, _>(
                                name,
                                version.min(3),
                                qh,
                                (),
                            ))
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<WlCompositor, ()> for PauseClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wayland_client::protocol::wl_compositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSurface, ()> for PauseClient {
            fn event(
                _: &mut Self,
                _: &WlSurface,
                _: wayland_client::protocol::wl_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShm, ()> for PauseClient {
            fn event(
                _: &mut Self,
                _: &WlShm,
                _: wayland_client::protocol::wl_shm::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShmPool, ()> for PauseClient {
            fn event(
                _: &mut Self,
                _: &WlShmPool,
                _: wayland_client::protocol::wl_shm_pool::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlBuffer, ()> for PauseClient {
            fn event(
                _: &mut Self,
                _: &WlBuffer,
                _: wayland_client::protocol::wl_buffer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<XdgWmBase, ()> for PauseClient {
            fn event(
                _: &mut Self,
                wm: &XdgWmBase,
                ev: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = ev {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<XdgSurface, ()> for PauseClient {
            fn event(
                _: &mut Self,
                xdg: &XdgSurface,
                ev: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = ev {
                    xdg.ack_configure(serial);
                }
            }
        }
        impl Dispatch<XdgToplevel, ()> for PauseClient {
            fn event(
                _: &mut Self,
                _: &XdgToplevel,
                _: xdg_toplevel::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSeat, ()> for PauseClient {
            fn event(
                state: &mut Self,
                seat: &WlSeat,
                ev: wl_seat::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_seat::Event::Capabilities {
                    capabilities: WEnum::Value(caps),
                } = ev
                {
                    if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                        state.pointer = Some(seat.get_pointer(qh, ()));
                    }
                    if caps.contains(wl_seat::Capability::Touch) && state.touch.is_none() {
                        state.touch = Some(seat.get_touch(qh, ()));
                    }
                }
            }
        }
        impl Dispatch<WlPointer, ()> for PauseClient {
            fn event(
                _: &mut Self,
                _: &WlPointer,
                _: wl_pointer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlTouch, ()> for PauseClient {
            fn event(
                state: &mut Self,
                _: &WlTouch,
                ev: wl_touch::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if matches!(ev, wl_touch::Event::Cancel) {
                    state.touch_cancels += 1;
                }
            }
        }
        impl Dispatch<ZwpPointerGesturesV1, ()> for PauseClient {
            fn event(
                _: &mut Self,
                _: &ZwpPointerGesturesV1,
                _: wayland_protocols::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ZwpPointerGesturePinchV1, ()> for PauseClient {
            fn event(
                state: &mut Self,
                _: &ZwpPointerGesturePinchV1,
                ev: zwp_pointer_gesture_pinch_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let zwp_pointer_gesture_pinch_v1::Event::End { cancelled, .. } = ev {
                    state.pinch_ends.push(cancelled);
                }
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-pause-reset-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        state.headless_mode = true;

        // Configure two keyboard layouts and activate group 1 ("de").
        state
            .update_input_override(|cfg| {
                cfg.keyboard.get_or_insert_with(Default::default).layout = Some("us,de".to_owned());
            })
            .expect("set layouts");
        let switched = state
            .set_keyboard_layout_index(1)
            .expect("switch to group 1");
        assert_eq!(switched.active_index, 1);

        let (srv, sock) = UnixStream::pair().expect("pair");
        let _sc = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert");
        let conn = Connection::from_socket(sock).expect("conn");
        let mut eq = conn.new_event_queue::<PauseClient>();
        let qh = eq.handle();
        let mut cli = PauseClient::default();
        let _reg = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    eq: &mut wayland_client::EventQueue<PauseClient>,
                    cli: &mut PauseClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(g) = eq.prepare_read() {
                    let _ = g.read();
                }
                let _ = eq.dispatch_pending(cli);
            }
        };

        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        let ptr = cli.pointer.clone().expect("pointer");
        let gest = cli.gestures.clone().expect("gestures");
        cli.pinch = Some(gest.get_pinch_gesture(&ptr, &qh, ()));

        let memfd = memfd_create(c"pause-win", MemfdFlags::CLOEXEC).expect("memfd");
        let file = std::fs::File::from(memfd);
        file.set_len(640 * 480 * 4).expect("set_len");
        let pool = cli
            .shm
            .as_ref()
            .expect("shm")
            .create_pool(file.as_fd(), 640 * 480 * 4, &qh, ());
        let buf = pool.create_buffer(0, 640, 480, 640 * 4, ShmFormat::Argb8888, &qh, ());
        let surf = cli
            .compositor
            .as_ref()
            .expect("comp")
            .create_surface(&qh, ());
        let xdg = cli
            .wm_base
            .as_ref()
            .expect("wm")
            .get_xdg_surface(&surf, &qh, ());
        let _tl = xdg.get_toplevel(&qh, ());
        surf.attach(Some(&buf), 0, 0);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

        state.apply_pointer_motion((200.0, 200.0).into(), 10);
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

        // Toggle CapsLock (evdev 58 -> XKB 66) so locked modifier is active.
        state.handle_key_event(Keycode::new(66), KeyState::Pressed, 20);
        state.handle_key_event(Keycode::new(66), KeyState::Released, 25);
        assert!(state.keyboard.modifier_state().caps_lock);

        // Hold Ctrl (evdev 29 -> XKB 37) + Alt (evdev 56 -> XKB 64) + 'a' (evdev 30 -> XKB 38).
        state.handle_key_event(Keycode::new(37), KeyState::Pressed, 30);
        state.handle_key_event(Keycode::new(64), KeyState::Pressed, 31);
        state.handle_key_event(Keycode::new(38), KeyState::Pressed, 32);
        assert!(state.keyboard.modifier_state().ctrl);
        assert!(state.keyboard.modifier_state().alt);

        // Start active touch contact and active client pinch gesture.
        state.handle_touch_down(TouchSlot::from(Some(0)), (200.0, 200.0).into(), 40);
        state.handle_touch_frame();
        assert!(!state.active_touch_points.is_empty());

        state.handle_pinch_begin(2, 50);
        assert_eq!(
            state.active_gesture_owner,
            Some(ActiveGestureOwner::ClientPinch)
        );
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

        // Execute VT session-pause reset!
        state.reset_input_state_for_session_pause();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

        // 1. Pressed keys and depressed/latched modifiers must be clean; CapsLock & layout 1 preserved.
        assert!(
            state.xkb_runtime.pressed_keycodes().is_empty(),
            "pressed keys must be cleared after session pause"
        );
        let mods = state.keyboard.modifier_state();
        assert!(!mods.ctrl && !mods.alt, "Ctrl/Alt must be cleared");
        assert!(mods.caps_lock, "CapsLock locked state must be preserved");
        assert_eq!(
            state.xkb_runtime.snapshot().active_index,
            1,
            "active XKB layout group must be preserved across session pause"
        );

        // 2. Active touch slots cancelled and client notified.
        assert!(state.active_touch_points.is_empty());
        assert!(cli.touch_cancels >= 1, "wl_touch::cancel must be delivered");

        // 3. Active pinch gesture cancelled and client notified with cancelled=1.
        assert_eq!(state.active_gesture_owner, None);
        assert_eq!(
            cli.pinch_ends,
            vec![1],
            "pinch gesture must end with cancelled=1 on session pause"
        );
    }

    #[test]
    fn apply_monitor_set_rejects_dimensions_and_refresh_overflowing_wayland_i32() {
        use smithay::reexports::wayland_server::Display;
        use tempfile::TempDir;

        let tmp = TempDir::new().expect("tempdir");
        let monitors_path = tmp.path().join("monitors.toml");
        let display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-monitor-bounds-test".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        state.monitor_store = MonitorConfigStore::load_from_path(&monitors_path);

        let initial_info = state.primary_output().expect("primary").info.clone();
        let initial_mode = state
            .primary_output()
            .expect("primary")
            .wl_output
            .current_mode()
            .expect("initial mode");
        let initial_core_size = state.core.output_size();
        let initial_refresh = state.last_output_refresh_mhz;
        let overflow_min = u32::try_from(i32::MAX).expect("i32::MAX fits u32") + 1;

        for (width, height, refresh, expected_field) in [
            (Some(0), None, None, "width"),
            (Some(overflow_min), None, None, "width"),
            (Some(u32::MAX), None, None, "width"),
            (None, Some(0), None, "height"),
            (None, Some(overflow_min), None, "height"),
            (None, Some(u32::MAX), None, "height"),
            (None, None, Some(999), "refresh_mhz"),
            (None, None, Some(overflow_min), "refresh_mhz"),
            (None, None, Some(u32::MAX), "refresh_mhz"),
        ] {
            let err = state
                .apply_monitor_set(
                    &initial_info.name,
                    width,
                    height,
                    refresh,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                )
                .expect_err("out-of-range monitor mode must be rejected");
            assert!(
                err.contains(expected_field),
                "expected error mentioning `{expected_field}`, got `{err}`"
            );
            assert_eq!(state.primary_output().expect("primary").info, initial_info);
            assert_eq!(
                state
                    .primary_output()
                    .expect("primary")
                    .wl_output
                    .current_mode(),
                Some(initial_mode)
            );
            assert_eq!(state.core.output_size(), initial_core_size);
            assert_eq!(state.last_output_refresh_mhz, initial_refresh);
            assert!(state.take_pending_output_change().is_none());
            assert!(
                !monitors_path.exists(),
                "rejected monitor update must not persist monitors.toml"
            );
        }

        // Valid update succeeds and updates both output_info and Wayland OutputMode.
        let updated = state
            .apply_monitor_set(
                &initial_info.name,
                Some(2560),
                Some(1440),
                Some(120_000),
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .expect("valid monitor update should succeed");
        assert_eq!(updated.width, 2560);
        assert_eq!(updated.height, 1440);
        assert_eq!(updated.refresh_mhz, 120_000);
        let current_mode = state
            .primary_output()
            .expect("primary")
            .wl_output
            .current_mode()
            .expect("updated mode");
        assert_eq!(current_mode.size, (2560, 1440).into());
        assert_eq!(current_mode.refresh, 120_000);
        assert!(monitors_path.exists());
    }

    #[test]
    fn apply_monitor_set_rejects_self_mirroring_and_allows_other_connector() {
        use smithay::reexports::wayland_server::Display;
        use tempfile::TempDir;

        let tmp = TempDir::new().expect("tempdir");
        let monitors_path = tmp.path().join("monitors.toml");
        let display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-monitor-mirror-test".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        state.monitor_store = MonitorConfigStore::load_from_path(&monitors_path);

        let initial_info = state.primary_output().expect("primary").info.clone();
        let name = initial_info.name.clone();

        for self_target in [
            name.clone(),
            format!("  {name}  "),
            name.to_ascii_lowercase(),
        ] {
            let err = state
                .apply_monitor_set(
                    &name,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(self_target.clone()),
                    None,
                )
                .expect_err("self-mirroring must be rejected");
            assert!(
                err.contains("cannot mirror itself"),
                "unexpected error for `{self_target}`: {err}"
            );
            assert_eq!(state.primary_output().expect("primary").info, initial_info);
            assert!(state.take_pending_output_change().is_none());
            assert!(
                !monitors_path.exists(),
                "rejected self-mirror must not persist monitors.toml"
            );
        }

        // Register a second connected monitor so mirroring a different connector is valid.
        state.outputs.register_output(
            &display.handle(),
            kylver_protocol::ipc::OutputSummary {
                name: "HDMI-A-1".to_owned(),
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
                scale_120: 120,
                x: 1920,
                y: 0,
                ..kylver_protocol::ipc::OutputSummary::default()
            },
        );

        // Mirroring another connector name succeeds and trims surrounding whitespace.
        let mirrored = state
            .apply_monitor_set(
                &name,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some("  HDMI-A-1  ".to_owned()),
                None,
            )
            .expect("mirroring a different connector should succeed");
        assert_eq!(mirrored.mirror_of.as_deref(), Some("HDMI-A-1"));
        assert_eq!(
            state
                .outputs
                .output_by_name(&name)
                .expect("target output")
                .info
                .mirror_of
                .as_deref(),
            Some("HDMI-A-1")
        );

        // Blank mirror_of clears mirroring.
        let cleared = state
            .apply_monitor_set(
                &name,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some("   ".to_owned()),
                None,
            )
            .expect("clearing mirror_of should succeed");
        assert_eq!(cleared.mirror_of, None);
        assert_eq!(
            state
                .outputs
                .output_by_name(&name)
                .expect("target output")
                .info
                .mirror_of,
            None
        );
    }

    #[test]
    fn non_latin_layout_ru_us_triggers_keybinds_and_overview_toggle() {
        const EV_LEFTMETA: u32 = 125;
        const EV_LEFTSHIFT: u32 = 42;
        const EV_O: u32 = 24;
        const EV_F: u32 = 33;
        const EV_2: u32 = 3;

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-non-latin-keybind-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let w1 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w1 });
        assert_eq!(state.core.focused_window(), Some(w1));

        let keyboard = state.keyboard.clone();
        keyboard
            .set_xkb_config(
                &mut state,
                XkbConfig {
                    layout: "ru,us",
                    ..XkbConfig::default()
                },
            )
            .expect("compile ru,us XKB keymap");

        // Mod+O must open overview even while Russian (group 0) is active.
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 10);
        state.handle_key_event(Keycode::new(EV_O + 8), KeyState::Pressed, 11);
        state.handle_key_event(Keycode::new(EV_O + 8), KeyState::Released, 12);
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 13);
        assert!(
            state.core.is_overview_active(),
            "Mod+O must open overview when ru,us (Russian) layout is active"
        );

        // Mod+O must also close overview while Russian layout is active.
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 20);
        state.handle_key_event(Keycode::new(EV_O + 8), KeyState::Pressed, 21);
        state.handle_key_event(Keycode::new(EV_O + 8), KeyState::Released, 22);
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 23);
        assert!(
            !state.core.is_overview_active(),
            "Mod+O must close overview when ru,us (Russian) layout is active"
        );

        // Mod+Shift+F must toggle fullscreen on Russian layout (falls back to Latin `f`).
        assert!(!state.core.window(w1).expect("w1 exists").fullscreen);
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 30);
        state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Pressed, 31);
        state.handle_key_event(Keycode::new(EV_F + 8), KeyState::Pressed, 32);
        state.handle_key_event(Keycode::new(EV_F + 8), KeyState::Released, 33);
        state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Released, 34);
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 35);
        assert!(
            state.core.window(w1).expect("w1 exists").fullscreen,
            "Mod+Shift+F must toggle fullscreen while Russian layout is active"
        );

        // Mod+Shift+2 must move the focused window to workspace 2 on Russian layout.
        assert_eq!(state.core.window(w1).expect("w1 exists").workspace, 1);
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 40);
        state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Pressed, 41);
        state.handle_key_event(Keycode::new(EV_2 + 8), KeyState::Pressed, 42);
        state.handle_key_event(Keycode::new(EV_2 + 8), KeyState::Released, 43);
        state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Released, 44);
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 45);
        assert_eq!(
            state.core.window(w1).expect("w1 exists").workspace,
            2,
            "Mod+Shift+2 must move focused window to workspace 2 while Russian layout is active"
        );
    }

    #[test]
    fn neo_layer4_modified_sym_triggers_mod_left_bind() {
        const EV_LEFTMETA: u32 = 125;
        const EV_RIGHTALT: u32 = 100;
        const EV_S: u32 = 31;
        const EV_LEFT: u32 = 105;

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-neo-layer4-keybind-test".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let _ = state.set_layout("master").expect("switch to master layout");
        let w1 = state.core.allocate_window_id();
        let w2 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w1 });
        state.dispatch(Action::WindowAdded { id: w2 });
        let start_ratio = state.core.master_ratio();
        let start_workspace = state.core.active_workspace();

        let keyboard = state.keyboard.clone();
        keyboard
            .set_xkb_config(
                &mut state,
                XkbConfig {
                    layout: "de",
                    variant: "neo",
                    ..XkbConfig::default()
                },
            )
            .expect("compile de(neo) XKB keymap");

        // In de(neo), physical S is `i` on layer 1 and `Left` on layer 4 (Right Alt / Mod4).
        // Super + Right Alt + S must match `Mod+Left` (resize) via modified_sym(), NOT raw `Mod+I`
        // (workspace switch).
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 10);
        state.handle_key_event(Keycode::new(EV_RIGHTALT + 8), KeyState::Pressed, 11);
        state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Pressed, 12);
        state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Released, 13);
        state.handle_key_event(Keycode::new(EV_RIGHTALT + 8), KeyState::Released, 14);
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 15);

        let ratio_after_neo = state.core.master_ratio();
        assert_eq!(
            state.core.active_workspace(),
            start_workspace,
            "Neo layer-4 S (modified `Left`) must not fire raw `Mod+I` workspace switch"
        );
        assert!(
            ratio_after_neo < start_ratio,
            "Neo layer-4 Super+RightAlt+S must trigger Mod+Left resize (start={start_ratio}, after={ratio_after_neo})"
        );

        // Control check: real Mod+Left produces the same resize step direction.
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 20);
        state.handle_key_event(Keycode::new(EV_LEFT + 8), KeyState::Pressed, 21);
        state.handle_key_event(Keycode::new(EV_LEFT + 8), KeyState::Released, 22);
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 23);
        let ratio_after_arrow = state.core.master_ratio();
        assert!(
            ratio_after_arrow < ratio_after_neo,
            "real Mod+Left arrow should continue decreasing master_ratio"
        );

        // Also verify Neo layer-4 RightAlt+S (`Left`) navigates selection in overview.
        state.dispatch(Action::OpenOverview);
        let before_sel = state.core.overview().selected;
        state.handle_key_event(Keycode::new(EV_RIGHTALT + 8), KeyState::Pressed, 30);
        state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Pressed, 31);
        state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Released, 32);
        state.handle_key_event(Keycode::new(EV_RIGHTALT + 8), KeyState::Released, 33);
        assert_ne!(
            state.core.overview().selected,
            before_sel,
            "Neo layer-4 RightAlt+S (`Left`) must navigate overview selection"
        );
    }

    #[test]
    fn shift_chords_and_fullscreen_alt_policy_preserved() {
        const EV_LEFTMETA: u32 = 125;
        const EV_LEFTALT: u32 = 56;
        const EV_LEFTSHIFT: u32 = 42;
        const EV_1: u32 = 2;
        const EV_2: u32 = 3;
        const EV_O: u32 = 24;
        const EV_F: u32 = 33;

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-shift-fullscreen-keybind-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let w1 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w1 });
        assert_eq!(state.core.window(w1).expect("w1 exists").workspace, 1);

        // Mod+Shift+2 (modified `at`, raw `2`) must match `Mod+Shift+2`.
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 10);
        state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Pressed, 11);
        state.handle_key_event(Keycode::new(EV_2 + 8), KeyState::Pressed, 12);
        state.handle_key_event(Keycode::new(EV_2 + 8), KeyState::Released, 13);
        state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Released, 14);
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 15);
        assert_eq!(state.core.window(w1).expect("w1 exists").workspace, 2);

        // Switch to workspace 2 and move back via Mod+Shift+1 (modified `exclam`, raw `1`).
        state.dispatch(Action::SwitchWorkspace(2));
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 20);
        state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Pressed, 21);
        state.handle_key_event(Keycode::new(EV_1 + 8), KeyState::Pressed, 22);
        state.handle_key_event(Keycode::new(EV_1 + 8), KeyState::Released, 23);
        state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Released, 24);
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 25);
        assert_eq!(state.core.window(w1).expect("w1 exists").workspace, 1);

        // Make w1 fullscreen on workspace 1 via Mod+Shift+F.
        state.dispatch(Action::SwitchWorkspace(1));
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 30);
        state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Pressed, 31);
        state.handle_key_event(Keycode::new(EV_F + 8), KeyState::Pressed, 32);
        state.handle_key_event(Keycode::new(EV_F + 8), KeyState::Released, 33);
        state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Released, 34);
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 35);
        assert!(state.core.has_active_fullscreen());

        // While fullscreen is active, Alt+O must NOT be stolen as Mod+O (`allow_alt_mod = false`).
        state.handle_key_event(Keycode::new(EV_LEFTALT + 8), KeyState::Pressed, 40);
        state.handle_key_event(Keycode::new(EV_O + 8), KeyState::Pressed, 41);
        state.handle_key_event(Keycode::new(EV_O + 8), KeyState::Released, 42);
        state.handle_key_event(Keycode::new(EV_LEFTALT + 8), KeyState::Released, 43);
        assert!(
            !state.core.is_overview_active(),
            "Alt+O must not steal Alt while a fullscreen window is active"
        );

        // Super+O must still work while fullscreen is active.
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 50);
        state.handle_key_event(Keycode::new(EV_O + 8), KeyState::Pressed, 51);
        state.handle_key_event(Keycode::new(EV_O + 8), KeyState::Released, 52);
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 53);
        assert!(
            state.core.is_overview_active(),
            "Super+O must still open overview while a fullscreen window is active"
        );
    }

    #[test]
    fn suppressed_keys_track_all_intercept_paths_and_clear_on_session_pause() {
        const EV_LEFTCTRL: u32 = 29;
        const EV_LEFTALT: u32 = 56;
        const EV_LEFTMETA: u32 = 125;
        const EV_RIGHT: u32 = 106;
        const EV_F2: u32 = 60;
        const EV_ESC: u32 = 1;
        const EV_VOL_UP: u32 = 115;

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-suppressed-keys-unit-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let w1 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w1 });

        // 1. Bound key press inserts into `suppressed_keys`, forwarded modifier does NOT.
        let mod_code = Keycode::new(EV_LEFTMETA + 8);
        let right_code = Keycode::new(EV_RIGHT + 8);
        state.handle_key_event(mod_code, KeyState::Pressed, 10);
        assert!(
            !state.is_key_suppressed(mod_code),
            "forwarded modifier must not be marked suppressed"
        );
        state.handle_key_event(right_code, KeyState::Pressed, 11);
        assert!(
            state.is_key_suppressed(right_code),
            "intercepted Mod+Right must mark Right as suppressed"
        );

        // Releasing Mod while holding Right, followed by a repeat Press of Right, keeps Right suppressed.
        state.handle_key_event(mod_code, KeyState::Released, 12);
        state.handle_key_event(right_code, KeyState::Pressed, 13);
        assert!(
            state.is_key_suppressed(right_code),
            "repeat press of an already-suppressed key must remain suppressed"
        );
        state.handle_key_event(right_code, KeyState::Released, 14);
        assert!(
            !state.is_key_suppressed(right_code),
            "releasing Right must consume and clear its suppressed entry"
        );

        // 2. DnD Escape intercept marks Esc suppressed until released.
        let esc_code = Keycode::new(EV_ESC + 8);
        state.dnd_active = true;
        state.handle_key_event(esc_code, KeyState::Pressed, 20);
        assert!(
            state.is_key_suppressed(esc_code),
            "DnD Escape intercept must mark Esc suppressed"
        );
        state.handle_key_event(esc_code, KeyState::Released, 21);
        assert!(!state.is_key_suppressed(esc_code));

        // 3. Mod+Escape locks the session; releasing Escape AFTER entering lock state must
        //    still consume `suppressed_keys` (so no stray Escape release leaks to lock surface).
        state.handle_key_event(mod_code, KeyState::Pressed, 30);
        state.handle_key_event(esc_code, KeyState::Pressed, 31);
        assert!(state.core.is_locked(), "Mod+Escape must lock the session");
        assert!(
            state.is_key_suppressed(esc_code),
            "Mod+Escape must remain suppressed across lock transition"
        );
        state.handle_key_event(esc_code, KeyState::Released, 32);
        assert!(
            !state.is_key_suppressed(esc_code),
            "releasing Escape while locked must consume its pre-lock suppressed entry"
        );
        state.handle_key_event(mod_code, KeyState::Released, 33);

        // 4. Locked-session allowlisted media key marks key suppressed until released.
        let vol_up_code = Keycode::new(EV_VOL_UP + 8);
        state.handle_key_event(vol_up_code, KeyState::Pressed, 40);
        assert!(
            state.is_key_suppressed(vol_up_code),
            "locked-session media key must be marked suppressed"
        );
        state.handle_key_event(vol_up_code, KeyState::Released, 41);
        assert!(!state.is_key_suppressed(vol_up_code));

        // 5. VT switch (Ctrl+Alt+F2) marks F2 suppressed while Ctrl/Alt stay unsuppressed;
        //    session pause clears `suppressed_keys`.
        let ctrl_code = Keycode::new(EV_LEFTCTRL + 8);
        let alt_code = Keycode::new(EV_LEFTALT + 8);
        let f2_code = Keycode::new(EV_F2 + 8);
        state.handle_key_event(ctrl_code, KeyState::Pressed, 50);
        state.handle_key_event(alt_code, KeyState::Pressed, 51);
        state.handle_key_event(f2_code, KeyState::Pressed, 52);
        assert_eq!(state.take_pending_vt_switch(), Some(2));
        assert!(!state.is_key_suppressed(ctrl_code));
        assert!(!state.is_key_suppressed(alt_code));
        assert!(state.is_key_suppressed(f2_code));

        state.reset_input_state_for_session_pause();
        assert!(
            !state.is_key_suppressed(f2_code),
            "reset_input_state_for_session_pause must clear suppressed_keys"
        );
    }

    #[test]
    fn active_pointer_lock_blocks_ssd_stealing_refresh_focus_and_clamps_out_of_bounds_hint() {
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;

        use wayland_client::{
            Connection, Dispatch, QueueHandle,
            protocol::{wl_compositor, wl_pointer, wl_registry, wl_seat, wl_surface},
        };
        use wayland_protocols::{
            wp::pointer_constraints::zv1::client::{
                zwp_locked_pointer_v1, zwp_pointer_constraints_v1,
            },
            xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
        };

        #[derive(Default)]
        struct LockTestClient {
            compositor: Option<wl_compositor::WlCompositor>,
            wm_base: Option<xdg_wm_base::XdgWmBase>,
            seat: Option<wl_seat::WlSeat>,
            constraints: Option<zwp_pointer_constraints_v1::ZwpPointerConstraintsV1>,
            pointer: Option<wl_pointer::WlPointer>,
            locked: bool,
            unlocks: usize,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for LockTestClient {
            fn event(
                state: &mut Self,
                reg: &wl_registry::WlRegistry,
                ev: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(reg.bind(name, version.min(5), qh, ()));
                        }
                        "wl_seat" => {
                            state.seat = Some(reg.bind(name, version.min(7), qh, ()));
                        }
                        "zwp_pointer_constraints_v1" => {
                            state.constraints = Some(reg.bind(name, version.min(1), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<xdg_surface::XdgSurface, ()> for LockTestClient {
            fn event(
                _: &mut Self,
                surf: &xdg_surface::XdgSurface,
                ev: xdg_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = ev {
                    surf.ack_configure(serial);
                }
            }
        }
        impl Dispatch<zwp_locked_pointer_v1::ZwpLockedPointerV1, ()> for LockTestClient {
            fn event(
                state: &mut Self,
                _: &zwp_locked_pointer_v1::ZwpLockedPointerV1,
                ev: zwp_locked_pointer_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match ev {
                    zwp_locked_pointer_v1::Event::Locked => state.locked = true,
                    zwp_locked_pointer_v1::Event::Unlocked => {
                        state.locked = false;
                        state.unlocks += 1;
                    }
                    _ => {}
                }
            }
        }
        wayland_client::delegate_noop!(LockTestClient: ignore wl_compositor::WlCompositor);
        wayland_client::delegate_noop!(LockTestClient: ignore wl_surface::WlSurface);
        wayland_client::delegate_noop!(LockTestClient: ignore xdg_wm_base::XdgWmBase);
        wayland_client::delegate_noop!(LockTestClient: ignore xdg_toplevel::XdgToplevel);
        wayland_client::delegate_noop!(LockTestClient: ignore wl_seat::WlSeat);
        wayland_client::delegate_noop!(LockTestClient: ignore wl_pointer::WlPointer);
        wayland_client::delegate_noop!(
            LockTestClient: ignore zwp_pointer_constraints_v1::ZwpPointerConstraintsV1
        );

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    eq: &mut wayland_client::EventQueue<LockTestClient>,
                    cli: &mut LockTestClient| {
            for _ in 0..8 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(guard) = conn.prepare_read() {
                    let _ = guard.read();
                }
                let _ = eq.dispatch_pending(cli);
            }
        };

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-pointer-lock-ssd-unit-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (s_sock, c_sock) = UnixStream::pair().expect("unix pair");
        let _ = s_sock.set_nonblocking(true);
        let _ = c_sock.set_nonblocking(true);
        display
            .handle()
            .insert_client(s_sock, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(c_sock).expect("client connection");
        let mut eq = conn.new_event_queue::<LockTestClient>();
        let qh = eq.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut cli = LockTestClient::default();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

        cli.pointer = Some(cli.seat.as_ref().expect("wl_seat").get_pointer(&qh, ()));
        let surf_a = cli
            .compositor
            .as_ref()
            .expect("wl_compositor")
            .create_surface(&qh, ());
        let xdg_a = cli
            .wm_base
            .as_ref()
            .expect("xdg_wm_base")
            .get_xdg_surface(&surf_a, &qh, ());
        let _top_a = xdg_a.get_toplevel(&qh, ());
        surf_a.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        surf_a.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

        let win_a = *state.core.window_order().first().expect("window A mapped");
        // Add floating window B overlapping A with a standard floating SSD titlebar.
        let win_b = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: win_b });
        state.dispatch(Action::SetFloatingRect {
            id: win_b,
            rect: kylver_core::Rect::new(400.0, 150.0, 400.0, 300.0),
        });
        state.dispatch(Action::FocusWindow { id: win_a });
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }

        // Move pointer into uncovered A and lock pointer on A.
        state.apply_pointer_motion((50.0, 50.0).into(), 10);
        let locked_ptr = cli
            .constraints
            .as_ref()
            .expect("pointer constraints")
            .lock_pointer(
                &surf_a,
                cli.pointer.as_ref().expect("wl_pointer"),
                None,
                zwp_pointer_constraints_v1::Lifetime::Persistent,
                &qh,
                (),
            );
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert!(cli.locked && state.is_pointer_locked());

        // Hint directly onto floating B's SSD titlebar region (y = 150 + 14 = 164).
        let a_bounds = state.visual_pose(win_a).expect("pose A").rect;
        let titlebar_x = 600.0_f64;
        let titlebar_y = 164.0_f64;
        locked_ptr.set_cursor_position_hint(
            titlebar_x - f64::from(a_bounds.x),
            titlebar_y - f64::from(a_bounds.y),
        );
        surf_a.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

        // SSD hit-testing, routing, and hover fast-path updates must all yield None / Miss while
        // pointer lock is active (both over B's titlebar and inside A's client area).
        let mut ssd_hover = crate::ssd_input::SsdHoverState::new();
        assert_eq!(
            crate::ssd_input::hit_test_windows_ssd(&state, titlebar_x as f32, titlebar_y as f32),
            None,
            "SSD hit-test must return None while a pointer lock is active"
        );
        assert_eq!(
            crate::ssd_input::route_ssd_button_press(
                &state,
                titlebar_x as f32,
                titlebar_y as f32,
                true
            ),
            crate::ssd_input::SsdPointerOutcome::Miss,
            "SSD button routing must NOT steal clicks while a pointer lock is active"
        );
        // Pre-seed hover state on A's client area so `update_from_pointer` enters the fast path;
        // while locked, it must clear back to `(None, None)` instead of returning `ClientArea`.
        ssd_hover.update(Some((win_a, kylver_ssd::SsdHitZone::ClientArea)));
        assert!(
            ssd_hover.update_from_pointer(&state, 50.0, 50.0),
            "SsdHoverState::update_from_pointer must clear pre-existing client-area hover while locked"
        );
        assert_eq!(
            ssd_hover.hovered(),
            (None, None),
            "SsdHoverState must remain cleared on fast-path coordinates while pointer lock is active"
        );
        assert!(
            !ssd_hover.update_from_pointer(&state, titlebar_x as f32, titlebar_y as f32),
            "SsdHoverState must stay cleared over B's titlebar while locked"
        );
        assert_eq!(ssd_hover.hovered(), (None, None));

        // Unrelated `refresh_pointer_focus` must NOT break the lock or change focus to B.
        state.refresh_pointer_focus(20);
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert!(
            state.is_pointer_locked() && cli.locked && cli.unlocks == 0,
            "refresh_pointer_focus must preserve active pointer lock"
        );

        // Out-of-bounds cursor_position_hint must be clamped within A's surface bounds.
        locked_ptr.set_cursor_position_hint(99_999.0, -500.0);
        surf_a.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert!(
            state.pointer_location.x <= f64::from(a_bounds.x + a_bounds.width)
                && state.pointer_location.y >= f64::from(a_bounds.y),
            "out-of-bounds cursor_position_hint must clamp to locking surface bounds: {:?} vs {:?}",
            state.pointer_location,
            a_bounds
        );

        // After destroying the lock, SSD hit-testing and hover on B's titlebar work normally again.
        locked_ptr.destroy();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert!(!state.has_active_pointer_constraint());
        assert!(
            ssd_hover.update_from_pointer(&state, titlebar_x as f32, titlebar_y as f32),
            "SsdHoverState must resume tracking B's titlebar once unlocked"
        );
        assert_eq!(ssd_hover.window_id(), Some(win_b));
        assert!(
            matches!(
                crate::ssd_input::route_ssd_button_press(
                    &state,
                    titlebar_x as f32,
                    titlebar_y as f32,
                    true
                ),
                crate::ssd_input::SsdPointerOutcome::HandledAction { window_id, .. }
                    if window_id == win_b
            ),
            "SSD titlebar click on floating B must work normally once pointer lock is released"
        );
    }

    #[test]
    fn continuous_pointer_focus_sync_resets_cursor_respects_guards_and_avoids_hover_steal() {
        use std::os::unix::net::UnixStream;
        use wayland_client::{
            Connection, Dispatch, Proxy, QueueHandle,
            protocol::{wl_compositor, wl_pointer, wl_registry, wl_seat, wl_surface},
        };
        use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

        #[derive(Default)]
        struct SyncTestClient {
            compositor: Option<wl_compositor::WlCompositor>,
            wm_base: Option<xdg_wm_base::XdgWmBase>,
            seat: Option<wl_seat::WlSeat>,
            pointer: Option<wl_pointer::WlPointer>,
            entered_surface: Option<wayland_client::backend::ObjectId>,
            enters: usize,
            leaves: usize,
            motions: usize,
            last_local: Option<(f64, f64)>,
        }
        impl Dispatch<wl_registry::WlRegistry, ()> for SyncTestClient {
            fn event(
                state: &mut Self,
                reg: &wl_registry::WlRegistry,
                ev: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(reg.bind(name, version.min(5), qh, ()));
                        }
                        "wl_seat" => {
                            state.seat = Some(reg.bind(name, version.min(7), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<xdg_surface::XdgSurface, ()> for SyncTestClient {
            fn event(
                _: &mut Self,
                surf: &xdg_surface::XdgSurface,
                ev: xdg_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = ev {
                    surf.ack_configure(serial);
                }
            }
        }
        impl Dispatch<wl_pointer::WlPointer, ()> for SyncTestClient {
            fn event(
                state: &mut Self,
                _: &wl_pointer::WlPointer,
                ev: wl_pointer::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match ev {
                    wl_pointer::Event::Enter {
                        surface,
                        surface_x,
                        surface_y,
                        ..
                    } => {
                        state.entered_surface = Some(surface.id());
                        state.enters += 1;
                        state.last_local = Some((surface_x, surface_y));
                    }
                    wl_pointer::Event::Leave { .. } => {
                        state.entered_surface = None;
                        state.leaves += 1;
                    }
                    wl_pointer::Event::Motion {
                        surface_x,
                        surface_y,
                        ..
                    } => {
                        state.motions += 1;
                        state.last_local = Some((surface_x, surface_y));
                    }
                    _ => {}
                }
            }
        }
        wayland_client::delegate_noop!(SyncTestClient: ignore wl_compositor::WlCompositor);
        wayland_client::delegate_noop!(SyncTestClient: ignore wl_surface::WlSurface);
        wayland_client::delegate_noop!(SyncTestClient: ignore xdg_wm_base::XdgWmBase);
        wayland_client::delegate_noop!(SyncTestClient: ignore xdg_toplevel::XdgToplevel);
        wayland_client::delegate_noop!(SyncTestClient: ignore wl_seat::WlSeat);

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    eq: &mut wayland_client::EventQueue<SyncTestClient>,
                    cli: &mut SyncTestClient| {
            for _ in 0..8 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(guard) = conn.prepare_read() {
                    let _ = guard.read();
                }
                let _ = eq.dispatch_pending(cli);
            }
        };

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let theme_path = tmp.path().join("theme.toml");
        std::fs::write(&theme_path, "[motion]\nanimations_enabled = false\n")
            .expect("write reduced-motion theme.toml");
        let theme_store = ThemeStore::load_from_paths(None, Some(theme_path));

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-pointer-sync-unit-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
            theme_store,
        )
        .expect("init KylverState");

        let (s_sock, c_sock) = UnixStream::pair().expect("unix pair");
        let _ = s_sock.set_nonblocking(true);
        let _ = c_sock.set_nonblocking(true);
        display
            .handle()
            .insert_client(s_sock, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(c_sock).expect("client connection");
        let mut eq = conn.new_event_queue::<SyncTestClient>();
        let qh = eq.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut cli = SyncTestClient::default();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

        let comp = cli.compositor.as_ref().expect("wl_compositor").clone();
        let wm = cli.wm_base.as_ref().expect("xdg_wm_base").clone();
        let seat = cli.seat.as_ref().expect("wl_seat").clone();
        cli.pointer = Some(seat.get_pointer(&qh, ()));

        let surf_a = comp.create_surface(&qh, ());
        let xdg_a = wm.get_xdg_surface(&surf_a, &qh, ());
        let _top_a = xdg_a.get_toplevel(&qh, ());
        surf_a.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

        let win_a = *state.core.window_order().first().expect("win_a registered");
        let a_rect = state.core.window(win_a).expect("win_a").desired_pose.rect;
        let cx = f64::from(a_rect.x + a_rect.width * 0.5);
        let cy = f64::from(a_rect.y + a_rect.height * 0.5);

        state.apply_pointer_motion((cx, cy).into(), 1);
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert_eq!(cli.entered_surface, Some(surf_a.id()));

        // 1. Repeated idle sync_pointer_focus_if_changed emits ZERO redundant wl_pointer.motion.
        let motions_before_idle = cli.motions;
        state.sync_pointer_focus_if_changed(2);
        state.sync_pointer_focus_if_changed(3);
        let _ = state.tick_animations();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert_eq!(
            cli.motions, motions_before_idle,
            "unchanged surface and surface-local coords must not emit redundant wl_pointer.motion"
        );

        // 2. Switching to empty workspace 2 leaves surf_a AND resets custom CursorImageStatus.
        state.cursor_status = CursorImageStatus::Named(smithay::input::pointer::CursorIcon::Text);
        state.dispatch(Action::SwitchWorkspace(2));
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert_eq!(state.pointer.current_focus(), None);
        assert_eq!(cli.entered_surface, None);
        assert_eq!(
            state.cursor_status,
            CursorImageStatus::default_named(),
            "leaving a client surface on workspace switch must reset CursorImageStatus to default"
        );

        // 3. Switching back to workspace 1 re-enters surf_a without motion; opening overview leaves
        //    surf_a and resets a Hidden cursor back to default; closing overview re-enters surf_a.
        state.dispatch(Action::SwitchWorkspace(1));
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert_eq!(cli.entered_surface, Some(surf_a.id()));

        state.cursor_status = CursorImageStatus::Hidden;
        state.dispatch(Action::OpenOverview);
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert_eq!(state.pointer.current_focus(), None);
        assert_eq!(cli.entered_surface, None);
        assert_eq!(
            state.cursor_status,
            CursorImageStatus::default_named(),
            "opening overview must clear client pointer focus and reset hidden cursor"
        );

        state.dispatch(Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        });
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert_eq!(cli.entered_surface, Some(surf_a.id()));

        // 4. Moving a floating window under a still cursor updates surface-local coordinates.
        state.dispatch(Action::ToggleFloating { id: win_a });
        state.dispatch(Action::SetFloatingRect {
            id: win_a,
            rect: Rect::new(cx as f32 - 200.0, cy as f32 - 150.0, 400.0, 300.0),
        });
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        let local_before_move = cli.last_local.expect("local coords before move");
        let motions_before_move = cli.motions;
        state.dispatch(Action::SetFloatingRect {
            id: win_a,
            rect: Rect::new(cx as f32 - 100.0, cy as f32 - 150.0, 400.0, 300.0),
        });
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert!(
            cli.motions > motions_before_move,
            "moving a window under a still cursor must emit wl_pointer.motion"
        );
        let local_after_move = cli.last_local.expect("local coords after move");
        assert!(
            (local_after_move.0 - local_before_move.0).abs() > 50.0,
            "surface-local x must shift when window moves under still cursor: {local_before_move:?} -> {local_after_move:?}"
        );

        // 5. Guards: dnd_active and compositor active_grab suppress sync_pointer_focus_if_changed.
        state.dnd_active = true;
        let motions_before_guard = cli.motions;
        state.dispatch(Action::SwitchWorkspace(2));
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert_eq!(
            cli.entered_surface,
            Some(surf_a.id()),
            "sync_pointer_focus_if_changed must no-op while dnd_active is true"
        );
        assert_eq!(cli.motions, motions_before_guard);
        state.dnd_active = false;
        state.sync_pointer_focus_if_changed(10);
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert_eq!(cli.entered_surface, None);

        // Restore workspace 1 and verify no focus-follows-mouse stealing when a new window
        // moves under a still cursor while another window owns keyboard focus.
        state.dispatch(Action::SwitchWorkspace(1));
        let surf_b = comp.create_surface(&qh, ());
        let xdg_b = wm.get_xdg_surface(&surf_b, &qh, ());
        let _top_b = xdg_b.get_toplevel(&qh, ());
        surf_b.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        let win_b = *state
            .core
            .window_order()
            .iter()
            .find(|&&id| id != win_a)
            .expect("win_b registered");
        assert_eq!(state.core.focused_window(), Some(win_b));
        // Move win_a directly under the still cursor while win_b remains keyboard-focused.
        state.dispatch(Action::SetFloatingRect {
            id: win_a,
            rect: Rect::new(cx as f32 - 100.0, cy as f32 - 100.0, 200.0, 200.0),
        });
        pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
        assert_eq!(
            state.core.focused_window(),
            Some(win_b),
            "sync_pointer_focus_if_changed must NOT steal keyboard focus via focus-follows-mouse"
        );
    }

    #[test]
    fn seat_handler_led_state_changed_tracks_caps_num_scroll_lock_and_keymap_reload() {
        // XKB keycodes = Linux evdev code + 8.
        const KEY_CAPSLOCK: u32 = 58 + 8;
        const KEY_NUMLOCK: u32 = 69 + 8;
        const KEY_SCROLLLOCK: u32 = 70 + 8;

        let display: smithay::reexports::wayland_server::Display<KylverState> =
            smithay::reexports::wayland_server::Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-led-state-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("state");

        // Startup state has no active lock LEDs and no pending update yet.
        assert_eq!(state.take_pending_led_state(), None);
        assert!(!state.current_led_state().caps.unwrap_or(false));
        assert!(!state.current_led_state().num.unwrap_or(false));
        assert!(!state.current_led_state().scroll.unwrap_or(false));

        // 1. Toggle Caps Lock ON through handle_key_event -> SeatHandler::led_state_changed fires.
        state.handle_key_event(Keycode::new(KEY_CAPSLOCK), KeyState::Pressed, 10);
        state.handle_key_event(Keycode::new(KEY_CAPSLOCK), KeyState::Released, 11);
        let pending_caps = state
            .take_pending_led_state()
            .expect("pressing Caps Lock must queue a pending LedState update");
        assert_eq!(pending_caps.caps, Some(true));
        assert!(!pending_caps.num.unwrap_or(false));
        assert!(!pending_caps.scroll.unwrap_or(false));
        assert_eq!(state.current_led_state(), pending_caps);
        assert_eq!(
            state.take_pending_led_state(),
            None,
            "pending LedState must drain to None once consumed"
        );

        // 2. Toggle Num Lock ON -> both Caps and Num active.
        state.handle_key_event(Keycode::new(KEY_NUMLOCK), KeyState::Pressed, 20);
        state.handle_key_event(Keycode::new(KEY_NUMLOCK), KeyState::Released, 21);
        let pending_num = state
            .take_pending_led_state()
            .expect("pressing Num Lock must queue a pending LedState update");
        assert_eq!(pending_num.caps, Some(true));
        assert_eq!(pending_num.num, Some(true));
        assert_eq!(state.current_led_state(), pending_num);

        // 3. Toggle Scroll Lock ON (if mapped in the system XKB keymap) and also verify direct
        //    SeatHandler::led_state_changed delivery for Scroll Lock.
        state.handle_key_event(Keycode::new(KEY_SCROLLLOCK), KeyState::Pressed, 30);
        state.handle_key_event(Keycode::new(KEY_SCROLLLOCK), KeyState::Released, 31);
        if let Some(pending_scroll) = state.take_pending_led_state() {
            assert_eq!(pending_scroll.scroll, Some(true));
            assert_eq!(state.current_led_state(), pending_scroll);
        } else {
            let seat = state.seat.clone();
            let scroll_on = LedState {
                num: Some(true),
                caps: Some(true),
                scroll: Some(true),
            };
            SeatHandler::led_state_changed(&mut state, &seat, scroll_on);
            assert_eq!(state.current_led_state(), scroll_on);
            assert_eq!(state.take_pending_led_state(), Some(scroll_on));
            assert_eq!(state.take_pending_led_state(), None);
        }

        // 4. Toggle Caps Lock OFF -> Caps becomes false while Num remains true.
        state.handle_key_event(Keycode::new(KEY_CAPSLOCK), KeyState::Pressed, 40);
        state.handle_key_event(Keycode::new(KEY_CAPSLOCK), KeyState::Released, 41);
        let pending_caps_off = state
            .take_pending_led_state()
            .expect("toggling Caps Lock off must queue a pending LedState update");
        assert_eq!(pending_caps_off.caps, Some(false));
        assert_eq!(pending_caps_off.num, Some(true));

        // 5. Keymap reload resets XKB state and queues updated LedState via Smithay's
        //    update_xkb_state -> SeatHandler::led_state_changed.
        let reloaded_cfg = KeyboardConfig {
            layout: "us,de".to_owned(),
            ..KeyboardConfig::default()
        };
        state
            .apply_keyboard_config_live(&reloaded_cfg)
            .expect("valid keymap reload must succeed");
        let pending_reload = state
            .take_pending_led_state()
            .expect("keymap reload resetting active Num Lock must queue a pending LedState update");
        assert!(!pending_reload.caps.unwrap_or(false));
        assert!(!pending_reload.num.unwrap_or(false));
        assert!(!pending_reload.scroll.unwrap_or(false));
        assert!(!state.keyboard_locks.caps_lock && !state.keyboard_locks.num_lock);

        // 6. Direct KeyboardHandle::set_modifier_state (which does not invoke SeatHandler) is
        //    reconciled by sync_led_state_from_keyboard.
        let _ = state.keyboard.set_modifier_state(ModifiersState {
            caps_lock: true,
            num_lock: true,
            ..ModifiersState::default()
        });
        assert_eq!(state.take_pending_led_state(), None);
        assert!(state.sync_led_state_from_keyboard());
        let pending_synced = state
            .take_pending_led_state()
            .expect("sync_led_state_from_keyboard must queue changed LED state");
        assert_eq!(pending_synced.caps, Some(true));
        assert_eq!(pending_synced.num, Some(true));
        assert!(!state.sync_led_state_from_keyboard());
    }
}
