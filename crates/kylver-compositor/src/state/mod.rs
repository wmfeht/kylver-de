//! Shared Smithay Wayland protocol state wired to [`kylver_core`].

use std::{
    collections::{HashMap, HashSet, VecDeque},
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
    WindowSizeHints, hit_test_card_or_label_scrolled,
};
use kylver_gpu::{CaptureDmabufFormat, ClientBufferId, PanelId};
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
        allocator::dmabuf::Dmabuf,
        input::{
            AbsolutePositionEvent, Axis, AxisSource, ButtonState, Device, Event, GestureBeginEvent,
            GestureEndEvent, GesturePinchUpdateEvent, GestureSwipeUpdateEvent, InputBackend,
            InputEvent, KeyState, KeyboardKeyEvent, Keycode, PointerAxisEvent, PointerButtonEvent,
            PointerMotionEvent, ProximityState, Switch, SwitchState, SwitchToggleEvent,
            TabletToolButtonEvent, TabletToolCapabilities, TabletToolDescriptor, TabletToolEvent,
            TabletToolProximityEvent, TabletToolTipEvent, TabletToolTipState, TouchEvent,
            TouchSlot,
        },
        renderer::{
            sync::Fence,
            utils::{
                RendererSurfaceStateUserData, on_commit_buffer_handler, with_renderer_surface_state,
            },
        },
    },
    delegate_content_type, delegate_cursor_shape, delegate_dmabuf, delegate_drm_syncobj,
    delegate_foreign_toplevel_list, delegate_fractional_scale, delegate_idle_inhibit,
    delegate_pointer_constraints, delegate_pointer_gestures, delegate_presentation,
    delegate_relative_pointer, delegate_seat, delegate_shm, delegate_single_pixel_buffer,
    delegate_viewporter, delegate_xdg_activation, delegate_xdg_decoration, delegate_xdg_dialog,
    delegate_xdg_shell, delegate_xdg_system_bell, delegate_xwayland_keyboard_grab,
    delegate_xwayland_shell,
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
            wp::tablet::zv2::server::{
                zwp_tablet_manager_v2::{self, ZwpTabletManagerV2},
                zwp_tablet_seat_v2::{self, ZwpTabletSeatV2},
                zwp_tablet_tool_v2::ZwpTabletToolV2,
                zwp_tablet_v2::ZwpTabletV2,
            },
            xdg::{
                decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
                shell::server::xdg_toplevel,
                xdg_output::zv1::server::{
                    zxdg_output_manager_v1::{self, ZxdgOutputManagerV1},
                    zxdg_output_v1::{self, ZxdgOutputV1},
                },
            },
        },
        wayland_protocols_wlr::{
            gamma_control::v1::server::zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1,
            output_management::v1::server::zwlr_output_manager_v1::ZwlrOutputManagerV1,
            screencopy::v1::server::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            backend::{ClientData, ClientId, ObjectId},
            delegate_dispatch, delegate_global_dispatch,
            protocol::{
                wl_buffer,
                wl_callback::WlCallback,
                wl_compositor::WlCompositor,
                wl_data_device_manager::DndAction,
                wl_data_source::WlDataSource,
                wl_output::{self, WlOutput},
                wl_region::{self, WlRegion},
                wl_seat,
                wl_subcompositor::WlSubcompositor,
                wl_subsurface::WlSubsurface,
                wl_surface::WlSurface,
            },
        },
    },
    utils::{
        IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER, Serial, Size as SmithaySize, Transform,
    },
    wayland::{
        buffer::BufferHandler,
        compositor::{
            BufferAssignment, CompositorClientState, CompositorHandler, CompositorState,
            RegionUserData, SubsurfaceCachedState, SubsurfaceUserData, SurfaceAttributes,
            SurfaceData, SurfaceUserData, TraversalAction, add_blocker, add_pre_commit_hook,
            get_parent, get_role, with_states, with_surface_tree_downward,
        },
        content_type::{ContentTypeState, ContentTypeSurfaceCachedState},
        cursor_shape::CursorShapeManagerState,
        dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        drm_syncobj::{
            DrmSyncPointSource, DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState,
        },
        foreign_toplevel_list::{ForeignToplevelListHandler, ForeignToplevelListState},
        fractional_scale::{
            FractionalScaleHandler, FractionalScaleManagerState, with_fractional_scale,
        },
        idle_inhibit::IdleInhibitManagerState,
        output::{OutputHandler, OutputManagerState, OutputUserData, WlOutputData},
        pointer_constraints::{
            PointerConstraint, PointerConstraintsHandler, PointerConstraintsState,
            with_pointer_constraint,
        },
        pointer_gestures::PointerGesturesState,
        presentation::{PresentationFeedbackCachedState, PresentationState},
        relative_pointer::RelativePointerManagerState,
        seat::WaylandFocus,
        security_context::{SecurityContext, SecurityContextState},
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
        xdg_activation::{XdgActivationState, XdgActivationToken, XdgActivationTokenData},
        xdg_system_bell::{XdgSystemBellHandler, XdgSystemBellState},
        xwayland_keyboard_grab::XWaylandKeyboardGrabState,
        xwayland_shell::XWaylandShellState,
    },
    xwayland::{X11Surface, X11Wm, XWaylandClientData},
};
use tracing::{debug, info, warn};

use crate::{
    capture::{CaptureActionOutcome, CaptureManager},
    data_control::ClipboardPersistenceStore,
    focus::FocusTarget,
    foreign_toplevel::ForeignToplevelRegistry,
    frame_scheduling::FrameSchedulingConfig,
    gamma_control::{ColorControlArbiter, GammaControlState, OutputColorPlan, PendingGammaUpdate},
    idle::IdleTracker,
    image_capture::ImageCopyCaptureManager,
    ime::{ImeKeyRouting, ImeState},
    monitors::{MonitorConfigStore, PendingOutputChange, SavedMonitorConfig, TearingPolicy},
    night_light::NightLightManager,
    output_management::{self, OutputManagementState},
    output_registry::{ManagedOutput, OutputRegistry},
    perf::PerfMonitor,
    presentation::{CLOCK_MONOTONIC_ID, LastVBlankSample, TearingControlState},
    rune_surface::{RuneSurfaceRecord, RuneSurfaceState},
    security_context::{
        GuardedSecurityContextSource, SecurityContextRegistry, can_view_privileged_desktop,
    },
    session_lock::SessionLockRuntime,
    shell_protocol::{ShellPanelRecord, ShellProtocolState, panel_layer_rank},
    shell_supervisor::{ShellOwnershipMode, SupervisorStatus},
    stash::{
        OverviewConfig, StashConfig, StashEvalDecision, StashSuspendManager, StashWindowContext,
        WorkspaceConfig, open_pidfd,
    },
    syncobj::{
        clear_surface_sync_points, snapshot_surface_sync_points,
        surface_has_unsignaled_acquire_point,
    },
    theme_watch::ThemeWatcher,
    virtual_keyboard::VirtualKeyboardRegistry,
    xkb_state::XkbRuntimeState,
    xwayland::{ManagedWindow, XWaylandOutputSpace, XWaylandScaleMode, XWaylandSelectionBridge},
};

mod activation;
mod gpu_resources;
mod types;

pub use crate::syncobj::{SurfaceSyncPoints, vulkan_dmabuf_formats};
#[cfg(test)]
use types::SETTINGS_SOCKET_NAME;
pub use types::{
    ActivationTokenVerdict, ActiveGestureOwner, BELL_MIN_INTERVAL, CachedGhostAppMeta, ClientState,
    ContentResizeAnchor, DndIcon, INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL, InputDeviceContext,
    KylverXdgOutputUserData, MAX_ACTIVATION_TOKEN_AGE, MAX_ACTIVATION_TOKENS,
    MAX_ACTIVATION_TOKENS_PER_CLIENT, SETTINGS_APP_ID, SETTINGS_BIN_NAME, SelectionOrigin,
    SettingsLaunchOutcome, SurfaceOutputState, VISUAL_BELL_DURATION, XdgOutputManager,
    client_is_sandboxed, compute_resize_anchor_offset, resolve_settings_binary,
    resolve_settings_binary_with, settings_socket_path, settings_socket_path_with,
    settings_socket_path_with_uid, vt_switch_target,
};
use types::{
    ActiveKeyRepeat, ActiveSwipeGesture, CachedSurfaceBufferSize, GHOST_LAUNCH_AFFINITY_TTL,
    MAX_BELL_RATE_LIMIT_CLIENTS, MAX_KEY_REPEAT_TICKS_PER_POLL, MAX_MODAL_CHAIN_DEPTH,
    MAX_PENDING_GHOST_LAUNCH_AFFINITIES, MAX_RECENT_INPUT_SERIALS, MAX_UNTRUSTED_ACTIVATION_TOKENS,
    OVERVIEW_CLOSE_RESCUE_WINDOW, OverviewKeyOutcome, PendingBufferCommitKind,
    PendingCommitBufferFlag, PendingCommitInfo, PendingGhostLaunchAffinity, PendingResizeAnchor,
    PendingToplevelPlacement, SwipeAxis, UnmappedWaylandToplevel, XdgOutputInstance,
    send_settings_focus_async,
};
pub(crate) use types::{SurfaceContentCommitSeq, surface_content_commit_seq};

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
    /// Live `notify` filesystem watcher for user `shell.toml` / `kylver.toml` hot-reloads.
    shell_config_watcher: Option<ThemeWatcher>,
    /// Active DRM late-latching frame scheduling configuration (`[compositor]` in `shell.toml`
    /// / `kylver.toml`).
    frame_scheduling: FrameSchedulingConfig,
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
    /// Native Wayland `xdg_toplevel` surfaces unmapped by committing a null buffer, retained so
    /// the client can perform a fresh initial commit + buffer attach to remap the same role object.
    unmapped_wayland_toplevels: HashMap<ObjectId, UnmappedWaylandToplevel>,
    /// Latest compositor-initiated size configure serial per Wayland window that has not yet been
    /// acknowledged by the client (prevents stale in-flight commits from reverting a compositor
    /// resize on floating windows).
    pending_compositor_resize_serial: HashMap<WindowId, Serial>,
    /// Window currently being re-framed to match its own client-committed size, so its echo
    /// configure does not populate [`Self::pending_compositor_resize_serial`].
    suppress_compositor_resize_serial_for: Option<WindowId>,
    /// Retained bottom/right resize anchors for windows whose top/left edge was resized and whose
    /// client has not yet committed a buffer matching the new configure size.
    pending_resize_anchors: HashMap<WindowId, PendingResizeAnchor>,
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
    /// `wl_output` global state.
    pub output_manager_state: OutputManagerState,
    /// Compositor-managed `zxdg_output_manager_v1` / `zxdg_output_v1` global state.
    pub xdg_output_manager: XdgOutputManager,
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
    /// Per-instance `zwp_virtual_keyboard_v1` keymaps, held keys, and modifier contributions.
    pub virtual_keyboards: VirtualKeyboardRegistry,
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
    /// Last synchronized [`XWaylandScaleMode`], used to detect runtime mode switches (including
    /// between modes that share `client_scale == 1.0`).
    pub(crate) last_xwayland_scale_mode: Option<XWaylandScaleMode>,
    /// Per-output physical X11 coordinate space used under [`XWaylandScaleMode::Native`].
    pub(crate) xwayland_output_space: XWaylandOutputSpace,
    /// Most recent `Xft.dpi` integer pushed to X11 `RESOURCE_MANAGER` via `xrdb -merge`, used to
    /// avoid redundant child spawns across unrelated output changes.
    pub(crate) last_xwayland_xft_dpi: Option<i32>,
    /// Tracks Wayland/compositor-persisted clipboard & primary selection MIME types for
    /// focus-triggered re-advertisement to XWayland (`X11Wm::new_selection`).
    pub(crate) xwayland_selection_bridge: XWaylandSelectionBridge,
    /// When `true` in unit tests (without a live `Xwayland` binary), records focus-triggered
    /// selection re-advertisements into [`Self::test_xwm_selection_readvertisements`].
    #[cfg(test)]
    pub(crate) test_record_xwm_readvertisements: bool,
    /// Recorded `(SelectionTarget, mimes)` re-advertisements triggered by `SeatHandler::focus_changed`
    /// when `test_record_xwm_readvertisements` is enabled.
    #[cfg(test)]
    pub(crate) test_xwm_selection_readvertisements: Vec<(SelectionTarget, Vec<String>)>,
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
    /// Most recent global logical coordinates for active `wl_touch` slots (used to resolve drop
    /// output/window focus when a touch-initiated DnD grab finishes on `TouchUp`).
    active_touch_locations: HashMap<TouchSlot, Point<f64, Logical>>,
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
    /// Tablet tools whose most recently forwarded `zwp_tablet_tool_v2.pressure` value was
    /// non-zero, so tip-up emits `pressure(0)` before `up` for clients (notably Wine) that keep
    /// drawing if `up` arrives without a zero-pressure update.
    tablet_tool_nonzero_pressure: HashSet<TabletToolDescriptor>,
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
    /// Tracks the compositor-assigned initial pointer position while no input/warp/direct mutation
    /// has moved the cursor yet, so initial output setup can center on the first independent or
    /// primary output without overriding explicit pointer motion or test overrides.
    auto_centered_pointer: Option<Point<f64, Logical>>,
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
        let output_manager_state = OutputManagerState::new();
        let xdg_output_manager = XdgOutputManager::new(&display_handle);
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
        let _ = kylver_core::reduce(
            &mut core,
            Action::SetWindowGaps {
                inner_gap: initial_theme.tokens.space.inner_gap_px(),
                outer_gap: initial_theme.tokens.space.outer_gap_px(),
            },
        );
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

        #[cfg(test)]
        let workspace_cfg = WorkspaceConfig::default();
        #[cfg(not(test))]
        let workspace_cfg = WorkspaceConfig::load_default();
        let _ = core.set_workspace_count(workspace_cfg.workspace_count);

        #[cfg(test)]
        let frame_scheduling = FrameSchedulingConfig::default();
        #[cfg(not(test))]
        let frame_scheduling = FrameSchedulingConfig::load_default();
        #[cfg(test)]
        let shell_config_watcher: Option<ThemeWatcher> = None;
        #[cfg(not(test))]
        let shell_config_watcher = {
            let watch_files = FrameSchedulingConfig::user_watch_paths();
            if watch_files.is_empty() {
                None
            } else {
                match ThemeWatcher::new(watch_files, Vec::new()) {
                    Ok(watcher) => Some(watcher),
                    Err(err) => {
                        warn!(
                            error = %err,
                            "failed to start shell.toml/kylver.toml hot-reload watcher"
                        );
                        None
                    }
                }
            }
        };

        let now = Instant::now();
        let spring_config = SpringConfig {
            workspace_slide_gap: initial_theme.tokens.motion.workspace_slide_gap,
            ..SpringConfig::default()
        };
        let output_management = OutputManagementState::from_registry(&outputs);
        let xwayland_output_space = XWaylandOutputSpace::from_registry(&outputs);
        let gamma_control = GammaControlState::new();
        let color_arbiter = ColorControlArbiter;
        let night_light = NightLightManager::load_default();
        let initial_pointer = outputs.get(primary_id).map_or_else(
            || (0.0, 0.0).into(),
            |out| Self::output_center(out.logical_rect),
        );
        pointer.set_location(initial_pointer);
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
            shell_config_watcher,
            frame_scheduling,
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
            unmapped_wayland_toplevels: HashMap::new(),
            pending_compositor_resize_serial: HashMap::new(),
            suppress_compositor_resize_serial_for: None,
            pending_resize_anchors: HashMap::new(),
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
            xdg_output_manager,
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
            virtual_keyboards: VirtualKeyboardRegistry::new(),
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
            xwayland_scale_mode: XWaylandScaleMode::default(),
            last_xwayland_scale_mode: Some(XWaylandScaleMode::default()),
            xwayland_output_space,
            last_xwayland_xft_dpi: None,
            xwayland_selection_bridge: XWaylandSelectionBridge::new(),
            #[cfg(test)]
            test_record_xwm_readvertisements: false,
            #[cfg(test)]
            test_xwm_selection_readvertisements: Vec::new(),
            popups,
            seat,
            keyboard,
            pointer,
            touch,
            pointer_gestures_state,
            tablet_manager_state,
            active_touch_points: HashMap::new(),
            active_touch_origins: HashMap::new(),
            active_touch_locations: HashMap::new(),
            touch_unframed_slots: HashSet::new(),
            lock_touch_frame_pending: false,
            active_gesture_owner: None,
            tablet_seat_clients: HashMap::new(),
            tablet_fallback_tip_down: false,
            tablet_fallback_buttons: HashSet::new(),
            active_tablet_tools: Vec::new(),
            tablet_tool_nonzero_pressure: HashSet::new(),
            cursor_status: CursorImageStatus::default_named(),
            dnd_active: false,
            dnd_icon: None,
            windows: HashMap::new(),
            surface_to_window: HashMap::new(),
            x11_to_window: HashMap::new(),
            override_redirect_windows: Vec::new(),
            pointer_location: initial_pointer,
            auto_centered_pointer: Some(initial_pointer),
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
                | Action::UpdateFloatingRect { .. }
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
                | Action::SetWindowSizeHints { .. }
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
                | Action::SetWindowSizeHints { .. }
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
        let post_sync_size_hints = matches!(
            action,
            Action::CycleWorkspaceLayout
                | Action::SetWorkspaceLayout(_)
                | Action::ToggleFloating { .. }
                | Action::ToggleFocusedFloating
                | Action::SetFullscreen { .. }
                | Action::ToggleFullscreen
                | Action::EndGrab
                | Action::CancelGrab
                | Action::FocusWindow { .. }
                | Action::FocusNext
                | Action::FocusPrev
                | Action::FocusDirection(_)
        );
        match &action {
            Action::BeginResize { window, .. } => {
                if let Some(ws) = self.core.window(*window).map(|w| w.workspace) {
                    self.sync_workspace_size_hints_into_core(ws, Some(*window));
                }
            }
            Action::UpdateGrab { .. } => {
                if let Some(grabbed) = self.core.grabbed_window()
                    && let Some(ws) = self.core.window(grabbed).map(|w| w.workspace)
                {
                    self.sync_workspace_size_hints_into_core(ws, None);
                }
            }
            Action::ResizeFocused { .. }
            | Action::ResizeMaster { .. }
            | Action::LayoutCommand { .. } => {
                let ws = self.core.active_workspace();
                self.sync_workspace_size_hints_into_core(ws, None);
            }
            Action::ToggleFloating { id } => {
                if self
                    .core
                    .window(*id)
                    .is_some_and(|w| !w.stashed && !w.floating)
                {
                    let hints = self.compute_window_size_hints(*id, Some(true));
                    let _ = self.core.set_window_size_hints(*id, hints);
                }
            }
            Action::ToggleFocusedFloating => {
                if let Some(id) = self.core.focused_window()
                    && self
                        .core
                        .window(id)
                        .is_some_and(|w| !w.stashed && !w.floating)
                {
                    let hints = self.compute_window_size_hints(id, Some(true));
                    let _ = self.core.set_window_size_hints(id, hints);
                }
            }
            _ => {}
        }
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
        let ending_resize_grab = matches!(action, Action::EndGrab)
            .then(|| match self.core.active_grab() {
                Some(kylver_core::ActiveGrab::Resize { window, edges, .. }) => {
                    Some((*window, ContentResizeAnchor::from_edges(*edges)))
                }
                _ => None,
            })
            .flatten();
        enum ClearResizeAnchor {
            None,
            Window(WindowId),
            Workspace(u32),
            All,
        }
        let clear_anchor = match &action {
            Action::BeginMove { window, .. } => ClearResizeAnchor::Window(*window),
            Action::SetFullscreen { id, .. }
            | Action::SetMaximized { id, .. }
            | Action::ToggleFloating { id }
            | Action::SetFloatingRect { id, .. }
            | Action::StashWindow(id) => ClearResizeAnchor::Window(*id),
            Action::ToggleFullscreen
            | Action::ToggleMaximize
            | Action::ToggleFocusedFloating
            | Action::ResizeFocused { .. }
            | Action::StashFocused => self
                .core
                .focused_window()
                .map_or(ClearResizeAnchor::None, ClearResizeAnchor::Window),
            Action::SetWorkspaceLayout(_) | Action::CycleWorkspaceLayout => {
                ClearResizeAnchor::Workspace(self.core.active_workspace())
            }
            Action::SetWorkspaceLayouts(_) => ClearResizeAnchor::All,
            _ => ClearResizeAnchor::None,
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
        match clear_anchor {
            ClearResizeAnchor::None => {}
            ClearResizeAnchor::Window(win_id) => {
                self.pending_resize_anchors.remove(&win_id);
            }
            ClearResizeAnchor::Workspace(ws) => {
                self.pending_resize_anchors
                    .retain(|wid, _| self.core.window(*wid).is_some_and(|w| w.workspace != ws));
            }
            ClearResizeAnchor::All => {
                self.pending_resize_anchors.clear();
            }
        }
        if let Some((win_id, anchor)) = ending_resize_grab {
            if anchor.is_anchored()
                && let Some(win) = self.core.window(win_id)
            {
                let insets = crate::ssd_input::desired_window_content_insets(
                    self,
                    win_id,
                    kylver_ssd::SsdNegotiationPolicy::default(),
                );
                let content_rect = insets.content_rect(win.desired_pose.rect);
                let target_size = Size::new(
                    (content_rect.width.round() as i32).max(1),
                    (content_rect.height.round() as i32).max(1),
                );
                let already_matches = (win.committed_size.width - target_size.width).abs() <= 1
                    && (win.committed_size.height - target_size.height).abs() <= 1;
                if already_matches {
                    self.pending_resize_anchors.remove(&win_id);
                } else {
                    self.pending_resize_anchors
                        .entry(win_id)
                        .and_modify(|entry| {
                            entry.anchor = anchor;
                            entry.target_content_size = target_size;
                        })
                        .or_insert(PendingResizeAnchor {
                            anchor,
                            serial: self.pending_compositor_resize_serial.get(&win_id).copied(),
                            target_content_size: target_size,
                        });
                }
            } else {
                self.pending_resize_anchors.remove(&win_id);
            }
        }
        if post_sync_size_hints {
            let ws = self.core.active_workspace();
            if self.sync_workspace_size_hints_into_core(ws, None) && !self.core.is_overview_active()
            {
                let relayout_effects = kylver_core::reduce_with_layout(
                    &mut self.core,
                    Action::Relayout,
                    Some(&mut self.layout_registry),
                );
                self.execute_effects(relayout_effects);
            }
        }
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
            self.pending_compositor_resize_serial.remove(&removed_id);
            self.pending_resize_anchors.remove(&removed_id);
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

    /// Computes outer-frame [`WindowSizeHints`] for `id` by expanding its client-declared content
    /// `min_size` / `max_size` with the active SSD chrome insets.
    fn compute_window_size_hints(
        &self,
        id: WindowId,
        resize_override: Option<bool>,
    ) -> WindowSizeHints {
        let Some(managed) = self.windows.get(&id) else {
            return WindowSizeHints::UNCONSTRAINED;
        };
        let mut raw = raw_managed_window_size_hints(managed);
        if raw == WindowSizeHints::UNCONSTRAINED {
            return WindowSizeHints::UNCONSTRAINED;
        }
        if matches!(managed, ManagedWindow::X11(_)) && self.xwayland_uses_per_output_native_space()
        {
            let preferred_output = self.core.output_for_window(id);
            let (min_w, min_h) = self.xwayland_output_space.x11_size_to_logical(
                raw.min_width,
                raw.min_height,
                preferred_output,
                true,
            );
            let (max_w, max_h) = self.xwayland_output_space.x11_size_to_logical(
                raw.max_width,
                raw.max_height,
                preferred_output,
                true,
            );
            raw = WindowSizeHints {
                min_width: min_w,
                min_height: min_h,
                max_width: max_w,
                max_height: max_h,
            }
            .normalized();
        }
        let policy = kylver_ssd::SsdNegotiationPolicy::default();
        let insets = if let Some(as_floating) = resize_override {
            crate::ssd_input::resize_window_content_insets(self, id, as_floating, policy)
        } else if self.core.grabbed_window() == Some(id)
            && self
                .core
                .window(id)
                .is_some_and(|w| w.floating || self.core.is_workspace_floating_layout(w.workspace))
        {
            crate::ssd_input::floating_window_ssd_insets(self, id, policy)
        } else {
            crate::ssd_input::desired_window_content_insets(self, id, policy)
        };
        expand_size_hints_with_insets(raw, insets)
    }

    /// Synchronizes client `min_size` / `max_size` (expanded by active SSD insets) into
    /// [`Self::core`] via [`Action::SetWindowSizeHints`] whenever they differ from cached hints.
    pub(crate) fn sync_window_size_hints(&mut self, id: WindowId) -> bool {
        let hints = self.compute_window_size_hints(id, None);
        let changed = self.core.window(id).is_some_and(|w| w.size_hints != hints);
        if changed {
            self.dispatch(Action::SetWindowSizeHints { id, hints });
            true
        } else {
            false
        }
    }

    /// Refreshes outer-frame [`WindowSizeHints`] directly in [`Self::core`] for all non-stashed
    /// windows on `workspace` before or after layout/resize actions. Returns `true` if any window's
    /// hints changed.
    fn sync_workspace_size_hints_into_core(
        &mut self,
        workspace: u32,
        resize_begin_target: Option<WindowId>,
    ) -> bool {
        let ids: Vec<WindowId> = self.core.workspace_window_order(workspace);
        let mut any_changed = false;
        for wid in ids {
            let resize_override = (resize_begin_target == Some(wid)).then(|| {
                self.core.window(wid).is_some_and(|w| {
                    w.floating || self.core.is_workspace_floating_layout(w.workspace)
                })
            });
            let hints = self.compute_window_size_hints(wid, resize_override);
            if self.core.set_window_size_hints(wid, hints) {
                any_changed = true;
            }
        }
        any_changed
    }

    /// Builds a structured [`CompositorSnapshot`] reflecting live workspaces, layouts, open
    /// windows, outputs, theme metadata, and mounted `kylver-shell` panels.
    #[must_use]
    pub fn compositor_snapshot(&self) -> CompositorSnapshot {
        let theme = self.theme_store.snapshot();
        let roundness_percent = (theme.tokens.roundness * 100.0).round().clamp(0.0, 200.0) as u16;

        let workspaces = self
            .core
            .configured_workspace_summaries()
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
            workspace_count: self.core.workspace_count(),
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

    /// Synchronizes tiled window spacing (`space.inner_gap`, `space.outer_gap`) from the active
    /// theme snapshot into [`Self::core`], re-laying out active workspaces live when changed.
    pub fn sync_window_gaps_from_theme(&mut self) {
        let space = self.theme_store.snapshot().tokens.space;
        let inner_gap = space.inner_gap_px();
        let outer_gap = space.outer_gap_px();
        if self.core.inner_gap() != inner_gap || self.core.outer_gap() != outer_gap {
            self.dispatch(Action::SetWindowGaps {
                inner_gap,
                outer_gap,
            });
        }
    }

    /// Reloads layered system/user theme TOML files and broadcasts `theme_changed` +
    /// `state_snapshot` to any connected `kylver-shell`.
    pub fn reload_theme(&mut self) -> Arc<ThemeSnapshot> {
        let snap = self.theme_store.reload();
        self.sync_motion_config();
        self.sync_window_gaps_from_theme();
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
        self.sync_window_gaps_from_theme();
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
        self.sync_window_gaps_from_theme();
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

    /// Returns the configured minimum number of persistent workspace slots (`1..=10`).
    #[must_use]
    pub const fn workspace_count(&self) -> u32 {
        self.core.workspace_count()
    }

    /// Updates the configured minimum number of persistent workspace slots (`1..=10`) live,
    /// broadcasting an updated [`CompositorSnapshot`] to `kylver-shell` whenever the count
    /// changes.
    pub fn set_workspace_count(&mut self, count: u32) {
        if self.core.set_workspace_count(count) {
            self.metadata_revision = self.metadata_revision.wrapping_add(1);
            self.needs_redraw = true;
            self.push_shell_state_snapshot();
        }
    }

    /// Returns the active DRM late-latching [`FrameSchedulingConfig`].
    #[must_use]
    pub const fn frame_scheduling_config(&self) -> FrameSchedulingConfig {
        self.frame_scheduling
    }

    /// Updates the compositor's DRM [`FrameSchedulingConfig`] (clamping any out-of-range
    /// `render_margin_us` into valid bounds).
    pub fn set_frame_scheduling_config(&mut self, config: FrameSchedulingConfig) {
        self.frame_scheduling = config.sanitized();
    }

    /// Reloads layered `workspace_count`, `[stash]`, `[overview]`, and `[compositor]` settings
    /// from `shell.toml` / `kylver.toml` default paths and applies them live.
    pub fn reload_shell_toml_config(&mut self) {
        self.set_stash_config(StashConfig::load_default());
        self.set_overview_config(OverviewConfig::load_default());
        self.set_workspace_count(WorkspaceConfig::load_default().workspace_count);
        self.set_frame_scheduling_config(FrameSchedulingConfig::load_default());
    }

    /// Reloads layered `workspace_count`, `[stash]`, `[overview]`, and `[compositor]` settings
    /// from explicit `paths` in ascending precedence order and applies them live.
    pub fn reload_shell_toml_from_paths(&mut self, paths: &[PathBuf]) {
        self.set_stash_config(StashConfig::load_layered(paths));
        self.set_overview_config(OverviewConfig::load_layered(paths));
        self.set_workspace_count(WorkspaceConfig::load_layered(paths).workspace_count);
        self.set_frame_scheduling_config(FrameSchedulingConfig::load_layered(paths));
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
            .env_remove("WAYLAND_SOCKET")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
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
        match self.windows.get(&id) {
            Some(ManagedWindow::Wayland(toplevel)) => {
                let was_suspended = toplevel.with_pending_state(|pending| {
                    let had = pending.states.contains(xdg_toplevel::State::Suspended);
                    pending.states.unset(xdg_toplevel::State::Suspended);
                    had
                });
                if was_suspended {
                    toplevel.send_configure();
                }
            }
            Some(ManagedWindow::X11(x11)) if x11.is_minimized() => {
                let _ = x11.set_suspended(false);
            }
            Some(ManagedWindow::X11(_)) | None => {}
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

    /// Releases any active client pointer/popup/DnD grab, pointer constraint, overview pan drag,
    /// or multi-finger gesture right before `capture-overlay` takes interactive focus.
    ///
    /// In frozen screenshot mode, the GPU snapshot has already been captured prior to opening
    /// `capture-overlay`, so dismissing grabbed `xdg_popup`s here leaves them visible in the
    /// frozen backdrop while guaranteeing `capture-overlay` receives clean pointer and keyboard
    /// input from the very first motion/click (and leaving no orphaned ungrabbed popup behind).
    pub(crate) fn prepare_seat_for_capture_overlay(&mut self, time_ms: u32) {
        let serial = SERIAL_COUNTER.next_serial();
        self.overview_pan_drag = false;
        self.cancel_active_gestures(serial, time_ms);
        if self.dnd_active {
            self.cancel_dnd(serial, time_ms);
        }
        if self.pointer.is_grabbed() {
            let toplevel_surfaces: Vec<WlSurface> = self
                .windows
                .values()
                .filter_map(|win| match win {
                    ManagedWindow::Wayland(toplevel) => Some(toplevel.wl_surface().clone()),
                    ManagedWindow::X11(_) => None,
                })
                .collect();
            for root in &toplevel_surfaces {
                let popups: Vec<_> = PopupManager::popups_for_surface(root)
                    .map(|(popup, _)| popup)
                    .collect();
                for popup in popups {
                    let _ = PopupManager::dismiss_popup(root, &popup);
                }
            }
            self.popups.cleanup();
            let pointer = self.pointer.clone();
            pointer.unset_grab(self, serial, time_ms);
        }
        self.deactivate_pointer_constraint();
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

    /// Returns `true` if an inactive-workspace surface has a pending explicit-sync commit waiting
    /// to be signaled.
    #[must_use]
    pub const fn has_inactive_sync_commit(&self) -> bool {
        self.inactive_sync_commit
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

    /// Returns `true` if at least one window is currently targeted by an active toplevel capture
    /// session (`ext-image-copy-capture-v1` content session or native single-window screen
    /// recording) while the session is unlocked.
    #[must_use]
    pub fn has_active_toplevel_captures(&self) -> bool {
        !self.core.is_locked()
            && (self.image_capture.has_active_toplevel_captures()
                || self.capture.active_recording_window().is_some())
    }

    /// Returns `true` if `win_id` is currently targeted by an active toplevel capture session
    /// (`ext-image-copy-capture-v1` content session or native single-window screen recording)
    /// while the session is unlocked.
    #[must_use]
    pub fn is_window_actively_captured(&self, win_id: WindowId) -> bool {
        !self.core.is_locked()
            && (self.image_capture.is_window_actively_captured(win_id)
                || self.capture.active_recording_window() == Some(win_id))
    }

    /// Returns `true` if `win_id` should receive `wl_surface.frame` callbacks at full active
    /// display cadence rather than the throttled [`INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL`].
    ///
    /// True whenever `win_id` is visible on an active output OR is actively being captured as a
    /// toplevel screencast / single-window recording while unlocked.
    #[must_use]
    pub fn should_pace_window_actively(&self, win_id: WindowId) -> bool {
        self.is_window_visible(win_id) || self.is_window_actively_captured(win_id)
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
    /// While the session is locked, background windows, desktop shell panels, and role-less
    /// surfaces are censored and never inhibit idle; only a committed, live
    /// `ext_session_lock_surface_v1` that explicitly created an inhibitor counts as visible.
    ///
    /// While unlocked, plain role-less `wl_surface`s (with no window, panel, lock surface,
    /// subsurface, popup, or other Wayland role — e.g. `sway-audio-idle-inhibit`) are treated as
    /// visible, matching Sway and Hyprland. Unmapped `xdg_toplevel` surfaces retain the
    /// `"xdg_toplevel"` role and therefore do not inhibit idle while unmapped.
    #[must_use]
    pub fn is_surface_visible_for_idle_inhibit(&self, surface: &WlSurface) -> bool {
        if !surface.is_alive() || !surface.alive() {
            return false;
        }
        let Some(root) = self.resolve_surface_root(surface) else {
            return false;
        };
        if !root.is_alive() || !root.alive() {
            return false;
        }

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

        if let Some(panel) = self.shell.panel_for_surface(&root) {
            return panel.visible
                && panel.output_id.is_none_or(|oid| {
                    self.outputs
                        .get(oid)
                        .is_some_and(ManagedOutput::is_independent)
                });
        }

        if self.session_lock.contains_surface(&root.id())
            || self.unmapped_wayland_toplevels.contains_key(&root.id())
            || self.override_redirect_windows.iter().any(|w| {
                w.wl_surface()
                    .as_ref()
                    .is_some_and(|wl| wl.id() == root.id())
            })
        {
            return false;
        }

        get_role(surface).is_none() && get_role(&root).is_none()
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
        let slide_state_changed = slide_was_active != self.reconciler.is_workspace_sliding();
        if self.decorations_dirty
            || scale_was_animating
            || self.reconciler.is_scale_animating()
            || slide_state_changed
        {
            self.sync_window_decorations_state(&snap);
        }
        if slide_state_changed {
            self.sync_x11_hidden_states();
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
        let restore_maximized: Vec<WindowId> = focused_moved_entry
            .as_ref()
            .map(|entry| {
                entry
                    .exited_maximized
                    .iter()
                    .copied()
                    .filter(|&max_id| {
                        !to_move.contains(&max_id)
                            && self
                                .core
                                .window(max_id)
                                .is_some_and(|w| w.workspace == win_ws)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let restore_last_maximized_focus = focused_moved_entry
            .as_ref()
            .and_then(|entry| entry.prev_last_maximized_focus)
            .filter(|&max_id| {
                !to_move.contains(&max_id)
                    && self
                        .core
                        .window(max_id)
                        .is_some_and(|w| w.workspace == win_ws)
            });

        self.dispatch(Action::RelocateWindowToWorkspace {
            windows: to_move.clone(),
            workspace: parent_ws,
            restore_focus,
            restore_fullscreen,
            restore_last_fullscreen_focus,
            restore_maximized,
            restore_last_maximized_focus,
        });

        for &wid in &to_move {
            if let Some(entry) = self.pending_toplevel_placement.get_mut(&wid) {
                entry.initial_workspace = parent_ws;
                entry.prev_focus = None;
                entry.exited_fullscreen.clear();
                entry.prev_last_fullscreen_focus = None;
                entry.exited_maximized.clear();
                entry.prev_last_maximized_focus = None;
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

    fn restore_pending_maximized_for_modal(&mut self, id: WindowId) -> bool {
        let Some(win_ws) = self.core.window(id).map(|w| w.workspace) else {
            return false;
        };
        let Some((exited_maximized, prev_last_maximized_focus)) = self
            .pending_toplevel_placement
            .get_mut(&id)
            .filter(|entry| entry.initial_workspace == win_ws && !entry.exited_maximized.is_empty())
            .map(|entry| {
                (
                    std::mem::take(&mut entry.exited_maximized),
                    entry.prev_last_maximized_focus.take(),
                )
            })
        else {
            return false;
        };

        let mut restored_any = false;
        for &mid in &exited_maximized {
            if Some(mid) == prev_last_maximized_focus {
                continue;
            }
            if mid != id
                && self
                    .core
                    .window(mid)
                    .is_some_and(|w| w.workspace == win_ws && !w.maximized)
            {
                self.dispatch(Action::SetMaximized {
                    id: mid,
                    maximized: true,
                });
                restored_any = true;
            }
        }
        if let Some(lmf) = prev_last_maximized_focus
            && lmf != id
            && exited_maximized.contains(&lmf)
            && self
                .core
                .window(lmf)
                .is_some_and(|w| w.workspace == win_ws && !w.maximized)
        {
            self.dispatch(Action::SetMaximized {
                id: lmf,
                maximized: true,
            });
            restored_any = true;
        }
        restored_any
    }

    /// Registers a native Wayland `xdg_toplevel` as a managed window in `core`, `self.windows`,
    /// `self.surface_to_window`, and `self.foreign_toplevels`.
    ///
    /// Shared by `XdgShellHandler::new_toplevel` and the null-buffer remap path so remapped
    /// toplevels preserve their `title`, `app_id`, `parent`, `min_size`/`max_size`, modal state,
    /// and any pre-remap maximize/fullscreen requests.
    fn register_wayland_toplevel(
        &mut self,
        surface: ToplevelSurface,
        requested_maximized: Option<bool>,
        requested_fullscreen: Option<bool>,
    ) -> WindowId {
        let id = self.core.allocate_window_id();
        let wl_surface = surface.wl_surface().clone();
        let wl_id = wl_surface.id();
        let toplevel_handle = surface.clone();
        let is_modal = with_states(&wl_surface, |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .is_some_and(|data| data.lock().map(|guard| guard.modal).unwrap_or(false))
        });
        let initial_workspace = self.core.active_workspace();
        let raw_prev_focus = self.core.focused_window();
        let prev_focus = self.resolve_pending_prev_focus(initial_workspace, raw_prev_focus);
        let inherited_placement = raw_prev_focus
            .and_then(|pf| self.pending_toplevel_placement.get(&pf))
            .filter(|entry| entry.initial_workspace == initial_workspace)
            .map(|entry| {
                (
                    entry.exited_fullscreen.clone(),
                    entry.prev_last_fullscreen_focus,
                    entry.exited_maximized.clone(),
                    entry.prev_last_maximized_focus,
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
        let pre_maximized: Vec<WindowId> = self
            .core
            .window_order()
            .iter()
            .copied()
            .filter(|&wid| {
                self.core
                    .window(wid)
                    .is_some_and(|w| w.workspace == initial_workspace && w.maximized)
            })
            .collect();
        let pre_last_maximized_focus = self.core.last_maximized_focus(initial_workspace);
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
        let mut exited_maximized: Vec<WindowId> = pre_maximized
            .into_iter()
            .filter(|&wid| {
                self.core
                    .window(wid)
                    .is_some_and(|w| w.workspace == initial_workspace && !w.maximized)
            })
            .collect();
        let mut prev_last_maximized_focus = (!exited_maximized.is_empty())
            .then_some(pre_last_maximized_focus)
            .flatten();
        if let Some((inherited_fs, inherited_lff, inherited_max, inherited_lmf)) =
            inherited_placement
        {
            for wid in inherited_fs {
                if !exited_fullscreen.contains(&wid) {
                    exited_fullscreen.push(wid);
                }
            }
            if prev_last_fullscreen_focus.is_none() {
                prev_last_fullscreen_focus = inherited_lff;
            }
            for wid in inherited_max {
                if !exited_maximized.contains(&wid) {
                    exited_maximized.push(wid);
                }
            }
            if prev_last_maximized_focus.is_none() {
                prev_last_maximized_focus = inherited_lmf;
            }
        }
        self.pending_toplevel_placement.insert(
            id,
            PendingToplevelPlacement {
                initial_workspace,
                prev_focus,
                exited_fullscreen,
                prev_last_fullscreen_focus,
                exited_maximized,
                prev_last_maximized_focus,
            },
        );
        self.foreign_toplevels
            .register::<Self>(&mut self.foreign_toplevel_list, id, title, app_id);
        self.sync_window_output_membership(id);
        let _ = self.sync_window_metadata(id);
        self.sync_window_size_hints(id);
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

        if is_modal {
            let was_focused = self.core.focused_window() == Some(id);
            self.modal_windows.insert(id);
            self.sync_core_modal_parents();
            if !self.maybe_rescue_overview_close_modal_for_child(id) {
                let relocated = self.relocate_unmapped_child_to_parent_workspace(id);
                if !relocated {
                    let restored_maximized =
                        was_focused && self.restore_pending_maximized_for_modal(id);
                    self.apply_modal_presentation_with_focus_hint(
                        id,
                        &toplevel_handle,
                        restored_maximized,
                    );
                }
            }
        } else {
            if !self.modal_windows.is_empty() {
                self.sync_core_modal_parents();
            }
            if toplevel_handle.parent().is_some()
                && !self.maybe_rescue_overview_close_modal_for_child(id)
            {
                let _ = self.relocate_unmapped_child_to_parent_workspace(id);
            }
        }

        if requested_maximized == Some(true) {
            self.dispatch(Action::SetMaximized {
                id,
                maximized: true,
            });
        }
        if requested_fullscreen == Some(true) {
            self.dispatch(Action::SetFullscreen {
                id,
                fullscreen: true,
            });
        }

        id
    }

    /// Removes a managed Wayland `xdg_toplevel` from `core`, `self.windows`,
    /// `self.surface_to_window`, foreign toplevel tracking, modal tracking, active popups, pointer
    /// constraints, stash state, and focus.
    ///
    /// Shared by `toplevel_destroyed` and [`Self::unmap_wayland_toplevel`]; returns the removed
    /// [`ToplevelSurface`] if `wl_id` was currently managed as a Wayland window, or `None` if it
    /// was already unmanaged.
    fn unmanage_wayland_toplevel(
        &mut self,
        wl_id: &ObjectId,
        reason: &str,
    ) -> Option<ToplevelSurface> {
        self.prune_touch_points_for_surface(wl_id);
        let id = self.surface_to_window.get(wl_id).copied()?;
        if self.pointer.current_focus().is_some_and(|focus| {
            focus
                .wl_surface()
                .is_some_and(|wl| self.window_id_for_surface(&wl) == Some(id))
        }) {
            self.deactivate_pointer_constraint();
        }
        if let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&id).cloned() {
            let root = toplevel.wl_surface();
            let popups: Vec<_> = PopupManager::popups_for_surface(root)
                .map(|(popup, _)| popup)
                .collect();
            if !popups.is_empty() {
                for popup in popups {
                    let _ = PopupManager::dismiss_popup(root, &popup);
                }
                self.popups.cleanup();
            }
        }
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
        self.pending_compositor_resize_serial.remove(&id);
        self.pending_resize_anchors.remove(&id);
        self.surface_to_window.remove(wl_id);
        let removed_window = self.windows.remove(&id);
        if was_modal || !self.modal_windows.is_empty() {
            self.sync_core_modal_parents();
        }
        self.foreign_toplevels
            .remove(&mut self.foreign_toplevel_list, id);
        info!(?id, "{reason}");
        if was_modal {
            self.restore_focus_after_modal(modal_parent, was_focused);
        }
        self.dispatch(Action::WindowRemoved { id });
        match removed_window {
            Some(ManagedWindow::Wayland(toplevel)) => Some(toplevel),
            _ => None,
        }
    }

    /// Unmanages a mapped Wayland `xdg_toplevel` after a null-buffer commit
    /// (`wl_surface.attach(NULL)` + `commit`) while retaining its role object in
    /// [`Self::unmapped_wayland_toplevels`] for a future `xdg-shell` remap sequence.
    fn unmap_wayland_toplevel(&mut self, surface: &WlSurface) {
        let Some(toplevel) =
            self.unmanage_wayland_toplevel(&surface.id(), "xdg_toplevel unmapped via null buffer")
        else {
            return;
        };
        toplevel.with_pending_state(|pending| {
            pending.size = None;
            pending.states.unset(xdg_toplevel::State::Activated);
            pending.states.unset(xdg_toplevel::State::Fullscreen);
            pending.states.unset(xdg_toplevel::State::Maximized);
            pending.states.unset(xdg_toplevel::State::Suspended);
            for edge in [
                xdg_toplevel::State::TiledLeft,
                xdg_toplevel::State::TiledRight,
                xdg_toplevel::State::TiledTop,
                xdg_toplevel::State::TiledBottom,
            ] {
                pending.states.unset(edge);
            }
        });
        toplevel.reset_initial_configure_sent();
        self.leave_surface_tree_all_outputs(surface);
        self.unmapped_wayland_toplevels.insert(
            surface.id(),
            UnmappedWaylandToplevel {
                surface: toplevel,
                requested_maximized: None,
                requested_fullscreen: None,
            },
        );
    }

    fn apply_modal_presentation(&mut self, id: WindowId, toplevel: &ToplevelSurface) {
        self.apply_modal_presentation_with_focus_hint(id, toplevel, false);
    }

    fn apply_modal_presentation_with_focus_hint(
        &mut self,
        id: WindowId,
        toplevel: &ToplevelSurface,
        was_focused_before_restore: bool,
    ) {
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
            && (was_focused_before_restore
                || focused == Some(id)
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
                self.sync_window_gaps_from_theme();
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

        let shell_config_changed = self
            .shell_config_watcher
            .as_ref()
            .is_some_and(ThemeWatcher::poll_changed);
        if shell_config_changed {
            info!(
                "detected shell.toml/kylver.toml change; reloading [stash], [overview], and [compositor] config"
            );
            self.reload_shell_toml_config();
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
            if b == b'0' {
                return OverviewKeyOutcome::Actions(vec![Action::SwitchWorkspace(10)]);
            }
        }

        if modifiers.ctrl && !modifiers.mod_key && key.len() == 1 {
            let b = key.as_bytes()[0];
            if (b'1'..=b'9').contains(&b) {
                return OverviewKeyOutcome::Actions(vec![Action::OverviewSelectIndex(
                    usize::from(b - b'1'),
                )]);
            }
            if b == b'0' {
                return OverviewKeyOutcome::Actions(vec![Action::OverviewSelectIndex(9)]);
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
                            let next_size = Size::new(content_w.max(1), content_h.max(1));
                            let prev_size = toplevel.with_pending_state(|pending| {
                                let prev = pending.size;
                                pending.size = Some((next_size.width, next_size.height).into());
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
                                prev
                            });
                            let serial = toplevel.send_configure();
                            let size_changed = prev_size
                                .is_none_or(|p| p.w != next_size.width || p.h != next_size.height);
                            if self.suppress_compositor_resize_serial_for != Some(id)
                                && size_changed
                            {
                                self.pending_compositor_resize_serial.insert(id, serial);
                            }
                            if let Some(kylver_core::ActiveGrab::Resize { window, edges, .. }) =
                                self.core.active_grab()
                                && *window == id
                            {
                                let anchor = ContentResizeAnchor::from_edges(*edges);
                                if anchor.is_anchored() {
                                    self.pending_resize_anchors.insert(
                                        id,
                                        PendingResizeAnchor {
                                            anchor,
                                            serial: Some(serial),
                                            target_content_size: next_size,
                                        },
                                    );
                                } else {
                                    self.pending_resize_anchors.remove(&id);
                                }
                            }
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
                    if mode == CaptureOverlayMode::Screenshot
                        && !self.headless_mode
                        && !self.capture.is_frozen()
                    {
                        // Snapshot the live desktop (including any open client popovers, X11
                        // menus, tooltips, or Overview) into frozen GPU textures BEFORE sending
                        // `capture_command("overlay")` so focus changes cannot dismiss popovers
                        // prior to capture.
                        self.capture.request_frozen_overlay();
                        self.needs_redraw = true;
                    } else {
                        if mode == CaptureOverlayMode::Video {
                            self.capture.request_unfreeze();
                            self.needs_redraw = true;
                        }
                        let args_json = serde_json::json!({ "mode": mode.as_str() }).to_string();
                        self.shell.send_capture_command("overlay", &args_json);
                    }
                    Ok(format!("Capture overlay opened ({})", mode.as_str()))
                } else {
                    Err("kylver-shell is not connected".to_owned())
                }
            }
            Ok(CaptureActionOutcome::Ok { message, event }) => {
                if let Some(ev) = event {
                    self.shell.send_capture_event(&ev);
                }
                self.sync_x11_hidden_states();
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
        if action == "overlay-mode" {
            let mode = serde_json::from_str::<serde_json::Value>(args_json)
                .ok()
                .and_then(|v| {
                    v.get("mode")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                });
            match mode.as_deref() {
                Some("video") => {
                    self.capture.request_unfreeze();
                    self.needs_redraw = true;
                }
                Some("screenshot")
                    if !self.core.is_locked()
                        && !self.headless_mode
                        && !self.capture.is_frozen()
                        && !self.capture.has_pending_freeze() =>
                {
                    self.capture.request_freeze_for_visible_overlay();
                    self.needs_redraw = true;
                }
                _ => {}
            }
            return;
        }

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
        self.sync_x11_hidden_states();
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

    #[must_use]
    fn output_center(rect: Rect) -> Point<f64, Logical> {
        (
            f64::from(rect.x) + f64::from(rect.width) * 0.5,
            f64::from(rect.y) + f64::from(rect.height) * 0.5,
        )
            .into()
    }

    #[must_use]
    fn pointer_is_untouched(&self) -> bool {
        self.auto_centered_pointer == Some(self.pointer_location)
    }

    /// Places the initial pointer at the logical center of `rect` and synchronizes Smithay's
    /// `PointerHandle` position, pointer focus, cursor output membership, and image-copy cursor
    /// metadata.
    pub(crate) fn place_initial_pointer_at_rect_center(&mut self, rect: Rect) {
        let center = Self::output_center(rect);
        self.pointer_location = center;
        self.auto_centered_pointer = Some(center);
        self.pointer.set_location(center);
        self.sync_pointer_output_focus(center);
        let time_ms = self.elapsed_ms();
        self.refresh_pointer_focus(time_ms);
        self.sync_cursor_output_membership();
        self.sync_image_copy_cursors();
    }

    /// Registers a new output (e.g. DRM hotplug or headless virtual output), synchronizes it into
    /// [`Self::core`] via [`Action::OutputAdded`], and refreshes snapshots and surface membership.
    pub fn add_output(&mut self, info: OutputSummary) -> OutputId {
        let had_independent = self.outputs.iter().any(ManagedOutput::is_independent);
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
        if !had_independent
            && self.pointer_is_untouched()
            && let Some(rect) = self
                .outputs
                .get(id)
                .filter(|out| out.is_independent())
                .map(|out| out.logical_rect)
        {
            self.place_initial_pointer_at_rect_center(rect);
        } else {
            self.pointer_location = self.clamp_pointer(self.pointer_location);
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
        let old_name = self.outputs.get(id).map(|out| out.info.name.clone());
        let will_retire_global = self.outputs.will_retire_global_on_update(id, &info)?;
        if will_retire_global
            && let Some(old_out) = self.outputs.get(id).map(|out| out.wl_output.clone())
        {
            self.leave_all_surfaces_on_output(id, &old_out);
        }

        let (
            updated_summary,
            logical,
            scale_120,
            enabled,
            is_independent,
            name_changed,
            unmirrored,
        ) = {
            let (managed, unmirrored) =
                self.outputs.update_output(&self.display_handle, id, info)?;
            let name_changed = old_name.as_deref() != Some(managed.info.name.as_str());
            (
                managed.info.clone(),
                managed.logical_size(),
                managed.info.scale_120.max(60),
                managed.enabled,
                managed.is_independent(),
                name_changed,
                unmirrored,
            )
        };

        if !enabled {
            self.session_lock.handle_output_removed(id);
        }
        if !is_independent {
            let _ = self.gamma_control.handle_output_disabled(id);
            if let Some(ref prev_name) = old_name {
                self.image_capture.handle_output_removed(prev_name);
            }
        } else if name_changed && let Some(ref prev_name) = old_name {
            self.image_capture.handle_output_removed(prev_name);
        }
        let gamma_active = is_independent && self.gamma_control.has_active_lut(id);
        if let Some(managed) = self.outputs.get_mut(id) {
            managed.info.gamma_controlled = gamma_active;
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
                .filter(|out| out.is_independent())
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

        if !is_independent {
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

        let recentered_initial = is_independent
            && self.pointer_is_untouched()
            && self.primary_output().is_some_and(|p| p.id == id);
        if recentered_initial && let Some(rect) = self.outputs.get(id).map(|out| out.logical_rect) {
            let center = Self::output_center(rect);
            self.pointer_location = center;
            self.auto_centered_pointer = Some(center);
            self.pointer.set_location(center);
        } else {
            self.pointer_location = self.clamp_pointer(self.pointer_location);
        }
        self.sync_output_management();
        self.sync_all_window_output_memberships();
        self.sync_xwayland_scale();
        self.sync_x11_hidden_states();
        self.sync_shell_exclusive_zone();
        if self.core.is_locked() {
            if !was_enabled && enabled {
                self.on_output_added_for_session_lock(id);
            }
            self.reconfigure_lock_surfaces_for_outputs();
        }
        let time_ms = self.elapsed_ms();
        self.refresh_pointer_focus(time_ms);
        self.sync_cursor_output_membership();
        if is_independent && !self.core.is_locked() {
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
        vrr: Option<crate::monitors::VrrMode>,
        tearing: Option<TearingPolicy>,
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
        if let Some(vrr_mode) = vrr {
            next.vrr = vrr_mode;
            if vrr_mode == crate::monitors::VrrMode::Off || !next.vrr_capable {
                next.vrr_active = false;
            }
        }
        if !next.enabled {
            next.vrr_active = false;
        }
        if let Some(policy) = tearing {
            next.tearing = policy;
        } else if next.tearing == TearingPolicy::Off {
            let stored = self
                .monitor_store
                .get_for_output(
                    &next.name,
                    (!next.serial.trim().is_empty()).then_some(next.serial.as_str()),
                )
                .map_or(TearingPolicy::Off, |cfg| cfg.tearing);
            next.tearing = stored;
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
                vrr: updated.vrr,
                tearing: updated.tearing,
            });
        }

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
            tearing: updated.tearing,
            vrr: updated.vrr,
        };
        if let Err(err) = self.monitor_store.upsert_and_save(saved) {
            warn!(error = %err, "failed to persist monitors.toml");
        }

        Ok(updated)
    }

    /// Updates the read-only hardware VRR capability (`vrr_capable`) and live CRTC `VRR_ENABLED`
    /// status (`vrr_active`) reported for `output_id` in [`OutputSummary`] snapshots.
    ///
    /// Returns `true` if either field changed.
    pub fn set_output_vrr_state(
        &mut self,
        output_id: OutputId,
        vrr_capable: bool,
        vrr_active: bool,
    ) -> bool {
        let Some(managed) = self.outputs.get_mut(output_id) else {
            return false;
        };
        let effective_active = vrr_capable && vrr_active;
        let capable_changed = managed.info.vrr_capable != vrr_capable;
        let active_changed = managed.info.vrr_active != effective_active;
        if !capable_changed && !active_changed {
            return false;
        }
        managed.info.vrr_capable = vrr_capable;
        managed.info.vrr_active = effective_active;
        if capable_changed {
            crate::output_management::sync_outputs(self);
        }
        true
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
    /// on global logical `bounds` (used for surfaces rendered across every overlapping output, such
    /// as XWayland override-redirect windows and drag-and-drop icons).
    pub fn update_surface_outputs(&mut self, surface: &WlSurface, bounds: Rect) {
        self.sync_surface_outputs_by_bounds(surface, bounds, None);
    }

    pub(crate) fn sync_surface_outputs_for_lock(
        &self,
        surface: &WlSurface,
        _bounds: Rect,
        output_id: OutputId,
    ) {
        self.sync_surface_to_output(surface, output_id);
    }

    fn sync_surface_to_output(&self, surface: &WlSurface, output_id: OutputId) {
        let target_id = Some(output_id)
            .filter(|&oid| {
                self.outputs
                    .get(oid)
                    .is_some_and(ManagedOutput::is_independent)
            })
            .or_else(|| self.focused_output().map(|out| out.id))
            .or_else(|| self.primary_output().map(|out| out.id));
        let desired: Vec<OutputId> = target_id.into_iter().collect();
        self.sync_surface_outputs_exact(surface, &desired);
    }

    fn sync_surface_outputs_by_bounds(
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
        self.sync_surface_outputs_exact(surface, &desired);
    }

    fn sync_surface_outputs_exact(&self, surface: &WlSurface, desired: &[OutputId]) {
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
                        guard.entered.clear();
                        guard.entered.extend_from_slice(desired);
                        (to_leave, to_enter)
                    } else {
                        (Vec::new(), desired.to_vec())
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
            self.sync_surface_outputs_exact(surface, &[target.id]);
        }
    }

    /// Synchronizes `wl_output::enter` / `wl_output::leave` events and preferred fractional scale
    /// for window `id`, its subsurfaces, and its `xdg_popup` children based on its owning output.
    ///
    /// Managed windows and their popups are rendered strictly per output workspace (never drawn on
    /// neighbouring outputs), so membership follows the owning independent output rather than raw
    /// logical rectangle overlap — preventing off-screen scroll columns or overhanging floating
    /// windows from entering an adjacent output and adopting its preferred scale.
    pub fn sync_window_output_membership(&self, id: WindowId) {
        let Some(window) = self.windows.get(&id) else {
            return;
        };
        let Some(wl) = window.wl_surface() else {
            return;
        };
        let target_id = self
            .core
            .output_for_window(id)
            .filter(|&oid| {
                self.outputs
                    .get(oid)
                    .is_some_and(ManagedOutput::is_independent)
            })
            .or_else(|| self.focused_output().map(|out| out.id))
            .or_else(|| self.primary_output().map(|out| out.id));
        let desired: Vec<OutputId> = target_id.into_iter().collect();

        self.sync_surface_outputs_exact(&wl, &desired);

        if window.as_wayland().is_some() {
            let popups: Vec<WlSurface> = PopupManager::popups_for_surface(&wl)
                .map(|(popup, _)| popup.wl_surface().clone())
                .collect();
            for popup_wl in popups {
                self.sync_surface_outputs_exact(&popup_wl, &desired);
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
                let bounds = self.x11_surface_logical_rect(or_win);
                self.sync_surface_outputs_by_bounds(&wl, bounds, None);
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
            self.sync_surface_outputs_exact(cursor_surface, &[out.id]);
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
                self.sync_surface_outputs_exact(&panel.surface, &[out.id]);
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
        self.sync_surface_outputs_by_bounds(&icon.surface, bounds, target_id);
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
        if let Some(lock_entry) = self.session_lock.active_surface_for_output(output_id) {
            leave_surface_tree_on_output(
                lock_entry.lock_surface.wl_surface(),
                output_id,
                wl_output,
            );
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
        self.active_touch_locations.clear();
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
            self.active_touch_locations.remove(&slot);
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
        self.tablet_tool_nonzero_pressure.clear();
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

    /// Returns the active or post-grab pending [`ContentResizeAnchor`] for `win_id` so stale
    /// buffers stay pinned to the fixed bottom/right edge(s) during top/left interactive resizes.
    #[must_use]
    pub fn content_resize_anchor(&self, win_id: WindowId) -> ContentResizeAnchor {
        if let Some(kylver_core::ActiveGrab::Resize { window, edges, .. }) = self.core.active_grab()
            && *window == win_id
        {
            return ContentResizeAnchor::from_edges(*edges);
        }
        self.pending_resize_anchors
            .get(&win_id)
            .map_or(ContentResizeAnchor::default(), |entry| entry.anchor)
    }

    /// Computes the logical `(dx, dy)` stale-content anchor shift for `win_id` inside
    /// `content_rect` during top/left edge resizes.
    #[must_use]
    pub fn resize_anchor_offset_for_window(
        &self,
        win_id: WindowId,
        content_rect: Rect,
    ) -> (f32, f32) {
        let anchor = self.content_resize_anchor(win_id);
        if !anchor.is_anchored() {
            return (0.0, 0.0);
        }
        let committed = self
            .core
            .window(win_id)
            .map_or(Size::new(0, 0), |w| w.committed_size);
        compute_resize_anchor_offset(content_rect, committed, anchor)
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
            let insets = crate::ssd_input::window_content_insets(
                self,
                win_id,
                kylver_ssd::SsdNegotiationPolicy::default(),
            );
            let content_rect = insets.content_rect(pose.rect);
            let (anchor_dx, anchor_dy) = self.resize_anchor_offset_for_window(win_id, content_rect);
            let pose_scale = f64::from(pose.scale.clamp(0.05, 8.0));
            return Some(Rectangle::new(
                (
                    f64::from(
                        (vis_x + f64::from(anchor_dx) * pose_scale).round() as i32
                            - (f64::from(geo_offset.x) * pose_scale).round() as i32,
                    ),
                    f64::from(
                        (vis_y + f64::from(anchor_dy) * pose_scale).round() as i32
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
            let geo = self.x11_surface_logical_rect(or_win);
            return Some(Rectangle::new(
                (f64::from(geo.x), f64::from(geo.y)).into(),
                (
                    f64::from(geo.width.max(1.0)),
                    f64::from(geo.height.max(1.0)),
                )
                    .into(),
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
        let raw_local = self.pointer_location - origin;
        let local = if let Some((sx, sy)) = self.xwayland_surface_scale(&wl) {
            Point::<f64, Logical>::from((raw_local.x * sx, raw_local.y * sy))
        } else {
            raw_local
        };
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
        self.auto_centered_pointer = None;
        self.pointer_location = next;
        self.sync_image_copy_cursors();
        self.needs_redraw = true;
        if self.shell.is_capture_overlay_visible() {
            self.overview_pan_drag = false;
        }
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
        self.auto_centered_pointer = None;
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
                        let xw_scale = self.xwayland_surface_scale(&wl);
                        let in_region = |p: Point<f64, Logical>| -> bool {
                            region.as_ref().is_none_or(|r| {
                                let raw_local = p - bounds.loc;
                                let local = if let Some((sx, sy)) = xw_scale {
                                    Point::<f64, Logical>::from((
                                        raw_local.x * sx,
                                        raw_local.y * sy,
                                    ))
                                } else {
                                    raw_local
                                };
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
        self.auto_centered_pointer = None;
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

    /// Returns `true` if any **visible** or **actively captured** window, popup, override-redirect
    /// surface, cursor, or DnD icon (or live lock surface while locked) currently has pending
    /// `wl_surface.frame` callbacks waiting to be signaled at active display cadence.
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
            if !self.should_pace_window_actively(win_id) {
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

    /// Returns `true` if any uncaptured **inactive-workspace** window or popup currently has
    /// pending `wl_surface.frame` callbacks waiting to be signaled at the throttled cadence.
    #[must_use]
    pub fn has_inactive_pending_frame_callbacks(&self) -> bool {
        for (&win_id, window) in &self.windows {
            if self.should_pace_window_actively(win_id) {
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

    /// Sends Wayland frame-done callbacks to every **visible** or **actively captured** mapped
    /// toplevel, X11 surface, override-redirect window, active popup surface tree, cursor, and DnD
    /// icon (or exclusively live lock surfaces while locked).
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
            if !self.should_pace_window_actively(win_id) {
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

    /// Sends Wayland frame-done callbacks to uncaptured **inactive-workspace** windows and their
    /// popups (called at [`INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL`] so hidden apps do not
    /// render at display refresh rate while still avoiding swapchain stalls).
    pub fn send_inactive_frame_callbacks(&self) {
        let time_ms = u32::try_from(self.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
        for (&win_id, window) in &self.windows {
            if self.should_pace_window_actively(win_id) {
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
            if state == ButtonState::Released {
                self.sync_pointer_focus_if_changed(time_msec);
            }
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

        // Immediately sync output/window focus and snap normal pointer focus onto the drop target
        // after a DnD release so cross-output drops (e.g. Firefox tab tear-off) focus the target
        // output and managed window, and hover/clicks work without extra mouse movement.
        if was_dnd && !self.dnd_active {
            self.focus_after_dnd_drop(self.pointer_location, button_serial);
            self.refresh_pointer_focus(time_msec);
        } else if state == ButtonState::Released {
            // Releasing the last held button ends Smithay's implicit `ClickGrab` with
            // `restore_focus = false`; sync pointer focus immediately so a drag released over
            // another surface (or empty space) transfers `wl_pointer` focus without waiting for
            // another motion event.
            self.sync_pointer_focus_if_changed(time_msec);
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
        self.dispatch_workflow_key_syms(
            modifiers,
            &candidate_syms[..sym_count],
            has_active_fullscreen,
            locked,
            is_repeat,
        )
    }

    /// Evaluates a slice of candidate [`Keysym`]s against `workflow_registry`, deduplicating
    /// canonicalized [`KeyChord`]s so each chord is queried at most once.
    fn dispatch_workflow_key_syms(
        &self,
        modifiers: &ModifiersState,
        candidate_syms: &[Keysym],
        has_active_fullscreen: bool,
        locked: bool,
        is_repeat: bool,
    ) -> Option<(KeyChord, Keysym, Vec<Action>)> {
        if candidate_syms.is_empty() {
            return None;
        }

        let ctx = self.workflow_context();
        let mut tried_chords: [Option<KeyChord>; 3] = [None, None, None];
        let mut tried_len = 0_usize;

        for &sym in candidate_syms {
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

    /// Disarms any active compositor key-repeat chord whose required modifier is no longer active.
    pub(crate) fn disarm_key_repeat_for_modifiers(&mut self) {
        if let Some(ref repeat) = self.active_key_repeat {
            let mods = self.keyboard.modifier_state();
            let req = repeat.chord.modifiers;
            if (req.mod_key && !mods.logo && !mods.alt)
                || (req.shift && !mods.shift)
                || (req.ctrl && !mods.ctrl)
            {
                self.active_key_repeat = None;
            }
        }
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
        let is_virtual = self.ime.is_virtual_keyboard_dispatching();
        if !is_virtual
            && self.virtual_keyboards.has_active_virtual_keymap()
            && !self
                .virtual_keyboards
                .is_active_keymap_held_by_ime_grab(self)
        {
            let _ = crate::virtual_keyboard::restore_physical_keymap_if_virtual_active(self);
        }

        let is_repeat = !is_virtual
            && key_state == KeyState::Pressed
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
        if !is_virtual {
            self.xkb_runtime.record_key_transition(keycode, key_state);
        }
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
                } else if state.core.is_overview_active()
                    && !state.shell.is_capture_overlay_visible()
                {
                    if let Some((chord, _, actions)) = state.dispatch_workflow_key_candidates(
                        modifiers,
                        &keysym_handle,
                        false,
                        false,
                        is_repeat,
                    ) && !actions.is_empty()
                        && actions.iter().all(|act| {
                            matches!(
                                act,
                                Action::OpenCaptureOverlay { .. } | Action::ToggleScreenRecording
                            )
                        })
                    {
                        matched_chord = Some(chord);
                        FilterResult::Intercept(actions)
                    } else {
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
                            OverviewKeyOutcome::Actions(actions) => {
                                FilterResult::Intercept(actions)
                            }
                            OverviewKeyOutcome::CloseWindow(win_id) => {
                                overview_close_window = Some(win_id);
                                FilterResult::Intercept(Vec::new())
                            }
                            OverviewKeyOutcome::Swallow => FilterResult::Intercept(Vec::new()),
                        }
                    }
                } else if state.dnd_active
                    && (mod_sym.raw() == xkb::keysyms::KEY_Escape
                        || raw_sym.raw() == xkb::keysyms::KEY_Escape)
                {
                    cancel_dnd = true;
                    FilterResult::Intercept(Vec::new())
                } else if state.core.active_grab().is_some()
                    && (mod_sym.raw() == xkb::keysyms::KEY_Escape
                        || raw_sym.raw() == xkb::keysyms::KEY_Escape)
                {
                    FilterResult::Intercept(vec![Action::CancelGrab])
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
        if key_state == KeyState::Released {
            self.disarm_key_repeat_for_modifiers();
        }

        // Keep cached XKB layout and locked modifier flags (`Caps Lock`, `Num Lock`) in sync so
        // `kylver.osd` and `kylver-shell` immediately receive `compositor.changed`.
        let mod_state = self.keyboard.modifier_state();
        if !is_virtual {
            let xkb_runtime = &self.xkb_runtime;
            self.virtual_keyboards
                .sync_physical_mods_after_physical_key(
                    mod_state,
                    xkb_runtime.pressed_keycodes(),
                    || xkb_runtime.compile_physical_keymap(),
                );
        }
        let next_locks = KeyboardLockState {
            caps_lock: mod_state.caps_lock,
            num_lock: mod_state.num_lock,
        };
        let locks_changed = self.keyboard_locks != next_locks;
        if locks_changed {
            self.keyboard_locks = next_locks;
        }
        if !self.virtual_keyboards.has_active_virtual_keymap() {
            let active_group = Layout(mod_state.serialized.layout_effective);
            if self.xkb_runtime.sync_active_layout_from_xkb(active_group) || locks_changed {
                self.push_shell_state_snapshot();
            }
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

    /// Delivers a `zwp_virtual_keyboard_v1` key event that echoes a physically held key forwarded
    /// through an active `zwp_input_method_keyboard_grab_v2` (e.g. `fcitx5` passing through an
    /// unconsumed keystroke) directly to compositor keybind evaluation / the focused Wayland
    /// client without mutating `state.keyboard`'s XKB state a second time.
    pub(crate) fn handle_ime_echoed_virtual_key(
        &mut self,
        keycode: Keycode,
        key_state: KeyState,
        time: u32,
        grabbed_snapshot: Option<crate::ime::ImeGrabbedKey>,
        sync_modifiers_on_delivery: bool,
    ) {
        if self.core.is_locked() {
            return;
        }

        let serial = SERIAL_COUNTER.next_serial();
        let now = Instant::now();

        if key_state == KeyState::Released {
            if self.suppressed_keys.remove(&keycode) {
                return;
            }
            let keyboard = self.keyboard.clone();
            if let Some(focus) = keyboard.current_focus()
                && let Some(surface) = focus.wl_surface()
                && let Some(client) = surface.client()
            {
                let wl_state: smithay::reexports::wayland_server::protocol::wl_keyboard::KeyState =
                    key_state.into();
                let evdev = keycode.raw().saturating_sub(8);
                for kbd in keyboard.client_keyboards(&client) {
                    kbd.key(serial.into(), time, evdev, wl_state);
                }
                if sync_modifiers_on_delivery {
                    let seat = self.seat.clone();
                    let mods = keyboard.modifier_state();
                    KeyboardTarget::modifiers(&focus, &seat, self, mods, serial);
                }
            }
            return;
        }

        // `KeyState::Pressed`: check unlocked compositor intercepts using the keysyms captured
        // when the physical press updated XKB state, without calling `xkb_state_update_key` again.
        if let Some(snap) = grabbed_snapshot {
            if self.dnd_active
                && (snap.mod_sym.raw() == xkb::keysyms::KEY_Escape
                    || snap.raw_sym.raw() == xkb::keysyms::KEY_Escape)
            {
                self.suppressed_keys.insert(keycode);
                self.cancel_dnd(serial, time);
                return;
            }
            if self.core.active_grab().is_some()
                && (snap.mod_sym.raw() == xkb::keysyms::KEY_Escape
                    || snap.raw_sym.raw() == xkb::keysyms::KEY_Escape)
            {
                self.suppressed_keys.insert(keycode);
                self.dispatch(Action::CancelGrab);
                return;
            }

            let mut candidate_syms = [Keysym::new(xkb::keysyms::KEY_NoSymbol); 3];
            let mut sym_count = 0_usize;
            for sym in [Some(snap.mod_sym), Some(snap.raw_sym), snap.latin_sym]
                .into_iter()
                .flatten()
            {
                if sym.raw() != xkb::keysyms::KEY_NoSymbol
                    && !candidate_syms[..sym_count].contains(&sym)
                {
                    candidate_syms[sym_count] = sym;
                    sym_count += 1;
                }
            }
            if let Some((_chord, _, actions)) = self.dispatch_workflow_key_syms(
                &snap.modifiers,
                &candidate_syms[..sym_count],
                self.core.has_active_fullscreen(),
                false,
                false,
            ) {
                self.suppressed_keys.insert(keycode);
                let had_actions = !actions.is_empty();
                for action in actions {
                    self.dispatch(action);
                }
                if had_actions && self.dnd_active {
                    self.refresh_pointer_focus(time);
                }
                return;
            }
        }

        let keyboard = self.keyboard.clone();
        if let Some(focus) = keyboard.current_focus()
            && let Some(surface) = focus.wl_surface()
            && let Some(client) = surface.client()
        {
            let wl_state: smithay::reexports::wayland_server::protocol::wl_keyboard::KeyState =
                key_state.into();
            let evdev = keycode.raw().saturating_sub(8);
            for kbd in keyboard.client_keyboards(&client) {
                kbd.key(serial.into(), time, evdev, wl_state);
            }
            if sync_modifiers_on_delivery {
                let seat = self.seat.clone();
                let mods = keyboard.modifier_state();
                KeyboardTarget::modifiers(&focus, &seat, self, mods, serial);
            }
            self.record_input_serial(serial, client.id(), now);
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

    /// Maps a normalized `[0.0..=1.0]` absolute input coordinate `(norm_x, norm_y)` (in physical
    /// panel axes) into global logical compositor coordinates for an output with `logical_rect`
    /// and `transform` (`Normal`, `_90`, `_180`, `_270`, `Flipped`, `Flipped90`, `Flipped180`,
    /// `Flipped270`).
    #[must_use]
    pub(crate) fn map_normalized_point_to_output(
        norm_x: f64,
        norm_y: f64,
        logical_rect: Rect,
        transform: Transform,
    ) -> Point<f64, Logical> {
        let logical_size: smithay::utils::Size<f64, Logical> = (
            f64::from(logical_rect.width).max(1.0),
            f64::from(logical_rect.height).max(1.0),
        )
            .into();
        let unrotated_size = transform.invert().transform_size(logical_size);
        let raw: Point<f64, Logical> =
            (norm_x * unrotated_size.w, norm_y * unrotated_size.h).into();
        let transformed = transform.transform_point_in(raw, &unrotated_size);
        (
            f64::from(logical_rect.x) + transformed.x,
            f64::from(logical_rect.y) + transformed.y,
        )
            .into()
    }

    /// Maps an [`AbsolutePositionEvent`] into global logical compositor coordinates, honoring an
    /// optional `mapped_output` connector name and the target output's [`Transform`] (rotation /
    /// flip), otherwise targeting the focused or primary independent output.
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
            let transform = out.wl_output.current_transform();
            let norm = event.position_transformed((1, 1).into());
            Self::map_normalized_point_to_output(norm.x, norm.y, out.logical_rect, transform)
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

    /// Synchronizes focused output and managed window focus after a completed drag-and-drop drop
    /// at `pos` (once the DnD grab has unwound so pointer/touch handle locks are no longer held).
    ///
    /// - Dropping onto a managed window focuses that window (and its output atomically, respecting
    ///   modal redirection and exclusive-keyboard shell panels).
    /// - Dropping onto a non-window area (e.g. empty workspace on a second monitor) focuses the
    ///   output containing `pos` so newly spawned windows (such as torn-off browser tabs) open on
    ///   the destination output without stealing focus to an occluded window.
    fn focus_after_dnd_drop(&mut self, pos: Point<f64, Logical>, serial: Serial) {
        if self.core.is_locked()
            || self.core.is_overview_active()
            || self.core.active_grab().is_some()
        {
            return;
        }
        if let Some((_, _, Some(win_id))) = self.surface_under_point_with_window(pos) {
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
        } else {
            self.sync_pointer_output_focus(pos);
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
                self.active_touch_locations.insert(slot, pos);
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
                    self.active_touch_locations.insert(slot, pos);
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
                self.active_touch_locations.insert(slot, pos);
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
            self.active_touch_locations.insert(slot, pos);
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
        self.active_touch_locations.insert(slot, pos);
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
        self.active_touch_locations.insert(slot, pos);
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
        let drop_pos = self.active_touch_locations.remove(&slot);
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
        let was_dnd = self.dnd_active;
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
        if was_dnd
            && !self.dnd_active
            && let Some(pos) = drop_pos
        {
            self.focus_after_dnd_drop(pos, serial);
        }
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
        self.tablet_tool_nonzero_pressure.remove(desc);
    }

    fn is_nonzero_tablet_pressure(pressure: f64) -> bool {
        pressure.is_finite()
            && pressure > 0.0
            && (pressure.clamp(0.0, 1.0) * 65535.0).round() as u32 > 0
    }

    fn queue_tablet_tool_axes<B: InputBackend, E: TabletToolEvent<B>>(
        &mut self,
        tool_desc: &TabletToolDescriptor,
        tool: &TabletToolHandle,
        event: &E,
    ) {
        if event.pressure_has_changed() {
            let pressure = event.pressure();
            tool.pressure(pressure);
            if Self::is_nonzero_tablet_pressure(pressure) {
                self.tablet_tool_nonzero_pressure.insert(tool_desc.clone());
            } else {
                self.tablet_tool_nonzero_pressure.remove(tool_desc);
            }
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

    fn tablet_tool_proximity_out(
        &mut self,
        tool_desc: &TabletToolDescriptor,
        tool: &TabletToolHandle,
        time_ms: u32,
    ) {
        self.tablet_tool_nonzero_pressure.remove(tool_desc);
        tool.proximity_out(time_ms);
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
                let dev_id = event.device().id();
                let mapped_output = self
                    .resolve_mapped_output(device_ctx, &dev_id)
                    .map(str::to_owned);
                let single_independent = self
                    .outputs
                    .iter()
                    .filter(|out| out.enabled && out.is_independent())
                    .count()
                    == 1;
                let pos: Point<f64, Logical> = if mapped_output.is_some() || single_independent {
                    self.map_absolute_event_to_logical(&event, mapped_output.as_deref())
                } else if let Some(bounds) = self.outputs.independent_bounding_rect() {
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

                if !self.core.is_locked()
                    && self.core.is_overview_active()
                    && !self.shell.is_capture_overlay_visible()
                {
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
                if self.core.is_locked() || self.shell.is_capture_overlay_visible() {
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
                        self.tablet_tool_nonzero_pressure.remove(&tool_desc);
                        self.auto_centered_pointer = None;
                        self.pointer_location = pos;
                        self.needs_redraw = true;
                        if self.core.is_overview_active() || self.tablet_fallback_tip_down {
                            self.tablet_tool_proximity_out(&tool_desc, &tool, time_ms);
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
                        self.tablet_tool_proximity_out(&tool_desc, &tool, time_ms);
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

                self.auto_centered_pointer = None;
                self.pointer_location = pos;
                self.needs_redraw = true;
                if self.core.is_overview_active() || self.tablet_fallback_tip_down {
                    self.tablet_tool_proximity_out(&tool_desc, &tool, time_ms);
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
                    self.queue_tablet_tool_axes(&tool_desc, &tool, &event);
                    tool.motion(pos, Some((wl, origin)), &tablet, serial, time_ms);
                    self.sync_cursor_output_membership();
                } else {
                    self.tablet_tool_proximity_out(&tool_desc, &tool, time_ms);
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

                self.auto_centered_pointer = None;
                self.pointer_location = pos;
                self.needs_redraw = true;

                // If an active fallback pointer tip-down drag is finishing, always release it on
                // the fallback pointer path even if the stylus crossed onto a tablet-aware client.
                if event.tip_state() == TabletToolTipState::Up
                    && std::mem::take(&mut self.tablet_fallback_tip_down)
                {
                    self.tablet_tool_proximity_out(&tool_desc, &tool, time_ms);
                    self.apply_pointer_motion(pos, time_ms);
                    self.apply_pointer_button(0x110, ButtonState::Released, time_ms);
                    return;
                }

                if self.core.is_overview_active() {
                    self.tablet_tool_proximity_out(&tool_desc, &tool, time_ms);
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
                    self.queue_tablet_tool_axes(&tool_desc, &tool, &event);
                    // Ensure clients (notably Wine) always receive a zero-pressure update before
                    // `zwp_tablet_tool_v2.up` if the last forwarded pressure was non-zero.
                    if event.tip_state() == TabletToolTipState::Up
                        && self.tablet_tool_nonzero_pressure.remove(&tool_desc)
                        && tool_desc
                            .capabilities
                            .contains(TabletToolCapabilities::PRESSURE)
                    {
                        tool.pressure(0.0);
                    }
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
                    self.tablet_tool_proximity_out(&tool_desc, &tool, time_ms);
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
                    self.tablet_tool_proximity_out(&tool_desc, &tool, time_ms);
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
        let mut best: Option<(i32, WindowId, f32, f32, Rect, f32)> = None;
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
            best = Some((effective_z, win_id, vis_x, vis_y, pose.rect, pose.scale));
        }

        if let Some((_, win_id, vis_x, vis_y, pose_rect, scale)) = best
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
            let content_rect = insets.content_rect(pose_rect);
            let (anchor_dx, anchor_dy) = self.resize_anchor_offset_for_window(win_id, content_rect);
            let pose_scale = f64::from(scale.clamp(0.05, 8.0));
            let content_origin_x = vis_x + (insets.left + anchor_dx) * scale;
            let content_origin_y = vis_y + (insets.top + anchor_dy) * scale;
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
            let geo = self.x11_surface_logical_rect(or_win);
            if px >= f64::from(geo.x)
                && py >= f64::from(geo.y)
                && px < f64::from(geo.x + geo.width.max(1.0))
                && py < f64::from(geo.y + geo.height.max(1.0))
            {
                let origin: Point<f64, Logical> = (f64::from(geo.x), f64::from(geo.y)).into();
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
                let swaps_axes = matches!(
                    attrs.buffer_transform,
                    wl_output::Transform::_90
                        | wl_output::Transform::_270
                        | wl_output::Transform::Flipped90
                        | wl_output::Transform::Flipped270
                );
                let (size, buffer) = match attrs.buffer.as_ref() {
                    Some(BufferAssignment::NewBuffer(buf)) => {
                        let size = if buf.is_alive() {
                            smithay::backend::renderer::buffer_dimensions(buf).map(|dims| {
                                let (bw, bh) = if swaps_axes {
                                    (dims.h, dims.w)
                                } else {
                                    (dims.w, dims.h)
                                };
                                Size::new((bw / scale).max(1), (bh / scale).max(1))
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
                if commit_info.visual_dirty || commit_info.kind != PendingBufferCommitKind::None {
                    states
                        .data_map
                        .insert_if_missing_threadsafe(SurfaceContentCommitSeq::default);
                    if let Some(seq) = states.data_map.get::<SurfaceContentCommitSeq>() {
                        seq.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                states
                    .data_map
                    .insert_if_missing_threadsafe(CachedSurfaceBufferSize::default);
                if let Some(cached_size) = states.data_map.get::<CachedSurfaceBufferSize>()
                    && let Ok(mut slot) = cached_size.logical_buffer_size.lock()
                {
                    match commit_info.kind {
                        PendingBufferCommitKind::Removed => {
                            *slot = None;
                        }
                        PendingBufferCommitKind::NewBuffer => {
                            *slot = size;
                        }
                        PendingBufferCommitKind::None => {
                            if let Some(sz) = size {
                                *slot = Some(sz);
                            }
                        }
                    }
                }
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
            if commit_info.input_region_changed
                && self
                    .shell
                    .panels()
                    .any(|p| p.visible && p.role == PanelRole::Bar && p.surface == *surface)
            {
                self.needs_redraw = true;
            }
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

        if let Some(panel_target_id) = self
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
                    .map(|out| out.id)
            })
        {
            self.sync_surface_outputs_exact(surface, &[panel_target_id]);
        }

        if commit_buffer_kind == PendingBufferCommitKind::Removed {
            if self
                .surface_to_window
                .get(&surface.id())
                .is_some_and(|id| matches!(self.windows.get(id), Some(ManagedWindow::Wayland(_))))
            {
                self.unmap_wayland_toplevel(surface);
                return;
            }
            if let Some(unmapped) = self.unmapped_wayland_toplevels.get(&surface.id()) {
                unmapped.surface.reset_initial_configure_sent();
                return;
            }
        } else if self.unmapped_wayland_toplevels.contains_key(&surface.id()) {
            let has_live_buffer = (commit_buffer_kind == PendingBufferCommitKind::NewBuffer
                && (committed_buffer.as_ref().is_some_and(Resource::is_alive)
                    || fallback_size.is_some()
                    || (self.track_renderer_buffers
                        && with_renderer_surface_state(surface, |s| s.buffer().is_some())
                            .unwrap_or(false))))
                || self
                    .rune_surfaces
                    .surface(&surface.id())
                    .and_then(RuneSurfaceRecord::logical_size)
                    .is_some();
            if has_live_buffer {
                if let Some(unmapped) = self.unmapped_wayland_toplevels.remove(&surface.id()) {
                    let _ = self.register_wayland_toplevel(
                        unmapped.surface,
                        unmapped.requested_maximized,
                        unmapped.requested_fullscreen,
                    );
                }
            } else {
                if let Some(unmapped) = self.unmapped_wayland_toplevels.get(&surface.id())
                    && !unmapped.surface.is_initial_configure_sent()
                {
                    unmapped.surface.send_configure();
                }
                return;
            }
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
        self.sync_window_size_hints(win_id);

        // If a newly mapped transient child window has `xdg_toplevel::set_parent` pointing at a
        // window that recently received an overview close request, rescue it immediately.
        if self.core.is_overview_active() && !self.recent_overview_close_requests.is_empty() {
            let _ = self.maybe_rescue_overview_close_modal_for_child(win_id);
        }

        let rune_fallback_size = self
            .rune_surfaces
            .surface(&surface.id())
            .and_then(RuneSurfaceRecord::logical_size);
        let root_fallback_size = fallback_size.or(rune_fallback_size);

        // Resolve logical committed size honoring clamped `xdg_surface::set_window_geometry`
        // (intersected with the root+subsurface bounding box per xdg-shell) and `wp_viewporter`
        // destination size so Chromium delegated overlays (which may attach a 1x1
        // `wp_single_pixel_buffer_v1` stretched via `wp_viewport` to the root surface) do not
        // report bogus 1x1 window sizes or trigger spurious resize crossfades. For bufferless
        // `kylver_rune_surface_v1` windows, fall back to the logical dimensions from
        // `commit_frame`.
        let prev_committed_size = self
            .core
            .window(win_id)
            .map(|w| w.committed_size)
            .filter(|s| s.width > 0 && s.height > 0);
        let committed_size = resolve_committed_surface_size(
            surface,
            self.track_renderer_buffers,
            root_fallback_size,
        )
        .map(|sz| {
            if let Some((sx, sy)) = self.xwayland_surface_scale(surface) {
                Size::new(
                    (f64::from(sz.width.max(1)) / sx).round().max(1.0) as i32,
                    (f64::from(sz.height.max(1)) / sy).round().max(1.0) as i32,
                )
            } else {
                sz
            }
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

        // Reconcile pending compositor-initiated resize configures and post-grab resize anchors
        // against Smithay's live `XdgToplevelSurfaceData::pending_configures()` queue.
        let has_pending_compositor_resize =
            if let Some(&req_serial) = self.pending_compositor_resize_serial.get(&win_id) {
                let still_pending = with_states(surface, |states| {
                    states
                        .data_map
                        .get::<XdgToplevelSurfaceData>()
                        .and_then(|mutex| mutex.lock().ok())
                        .is_some_and(|guard| {
                            guard
                                .pending_configures()
                                .iter()
                                .any(|cfg| cfg.serial == req_serial)
                        })
                });
                if !still_pending {
                    self.pending_compositor_resize_serial.remove(&win_id);
                }
                still_pending
            } else {
                false
            };

        if self.core.grabbed_window() != Some(win_id)
            && let Some(anchor_entry) = self.pending_resize_anchors.get(&win_id).copied()
        {
            let serial_still_pending = anchor_entry.serial.is_some_and(|req_serial| {
                with_states(surface, |states| {
                    states
                        .data_map
                        .get::<XdgToplevelSurfaceData>()
                        .and_then(|mutex| mutex.lock().ok())
                        .is_some_and(|guard| {
                            guard
                                .pending_configures()
                                .iter()
                                .any(|cfg| cfg.serial == req_serial)
                        })
                })
            });
            let committed_matches_target = committed_size.is_some_and(|sz| {
                (sz.width - anchor_entry.target_content_size.width).abs() <= 1
                    && (sz.height - anchor_entry.target_content_size.height).abs() <= 1
            });
            if !serial_still_pending || committed_matches_target {
                self.pending_resize_anchors.remove(&win_id);
            }
        }

        // For floating Wayland windows (both in `kylver.floating` and individually floated windows
        // in tiled layouts), keep the outer floating frame sized to:
        // 1. Clamped fixed client dimensions (`min_size == max_size > 0`, honoring clamped
        //    effective window geometry whenever a buffer is attached), OR
        // 2. The client's newly committed effective window geometry when no compositor-initiated
        //    resize configure is still pending and no interactive grab/fullscreen/maximized state
        //    is active.
        if matches!(self.windows.get(&win_id), Some(ManagedWindow::Wayland(_)))
            && self.core.grabbed_window() != Some(win_id)
            && let Some(win) = self.core.window(win_id)
            && !win.fullscreen
            && !win.maximized
            && !win.stashed
            && (win.floating || self.core.is_workspace_floating_layout(win.workspace))
        {
            let clamped_raw_hints = self
                .windows
                .get(&win_id)
                .map(raw_managed_window_size_hints)
                .unwrap_or(WindowSizeHints::UNCONSTRAINED);
            let fixed_client_size =
                if clamped_raw_hints.is_fixed_width() && clamped_raw_hints.is_fixed_height() {
                    Some((clamped_raw_hints.min_width, clamped_raw_hints.min_height))
                } else {
                    None
                };
            let client_committed_new_geometry = committed_size.filter(|&sz| {
                !has_pending_compositor_resize
                    && (commit_buffer_kind == PendingBufferCommitKind::NewBuffer
                        || prev_committed_size != Some(sz))
            });
            let target_client_size = fixed_client_size
                .or_else(|| client_committed_new_geometry.map(|sz| (sz.width, sz.height)));

            if let Some((client_w, client_h)) = target_client_size {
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
                let target_outer_w = (client_w as f32 + insets.left + insets.right).min(max_w);
                let target_outer_h = (client_h as f32 + insets.top + insets.bottom).min(max_h);
                let cur_rect = win.floating_rect.unwrap_or(win.desired_pose.rect);
                if (cur_rect.width - target_outer_w).abs() > 0.5
                    || (cur_rect.height - target_outer_h).abs() > 0.5
                {
                    let min_x = usable.x;
                    let max_x = (usable.x + max_w - target_outer_w).max(min_x);
                    let min_y = usable.y;
                    let max_y = (usable.y + max_h - target_outer_h).max(min_y);
                    let (raw_x, raw_y) = if self.modal_windows.contains(&win_id) {
                        (
                            (cur_rect.x + (cur_rect.width - target_outer_w) * 0.5).round(),
                            (cur_rect.y + (cur_rect.height - target_outer_h) * 0.5).round(),
                        )
                    } else {
                        (cur_rect.x, cur_rect.y)
                    };
                    let x = raw_x.clamp(min_x, max_x);
                    let y = raw_y.clamp(min_y, max_y);
                    let prev_suppress = self.suppress_compositor_resize_serial_for;
                    self.suppress_compositor_resize_serial_for = Some(win_id);
                    self.dispatch(Action::UpdateFloatingRect {
                        id: win_id,
                        rect: Rect::new(x, y, target_outer_w, target_outer_h),
                    });
                    self.suppress_compositor_resize_serial_for = prev_suppress;
                }
            }
        }
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.unmapped_wayland_toplevels.remove(&surface.id());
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
        self.unmapped_wayland_toplevels
            .remove(&surface.wl_surface().id());
        let _ = self.register_wayland_toplevel(surface, None, None);
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let wl_id = surface.wl_surface().id();
        self.unmapped_wayland_toplevels.remove(&wl_id);
        let _ = self.unmanage_wayland_toplevel(&wl_id, "xdg_toplevel destroyed");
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
        {
            self.sync_surface_to_output(surface.wl_surface(), out_id);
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
        let wl_id = surface.wl_surface().id();
        if let Some(unmapped) = self.unmapped_wayland_toplevels.get_mut(&wl_id) {
            unmapped.requested_maximized = Some(true);
            surface.with_pending_state(|pending| {
                pending.states.set(xdg_toplevel::State::Maximized);
            });
            if surface.is_initial_configure_sent() {
                surface.send_configure();
            }
            return;
        }
        let configured = if let Some(&id) = self.surface_to_window.get(&wl_id) {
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
        let wl_id = surface.wl_surface().id();
        if let Some(unmapped) = self.unmapped_wayland_toplevels.get_mut(&wl_id) {
            unmapped.requested_maximized = Some(false);
            surface.with_pending_state(|pending| {
                pending.states.unset(xdg_toplevel::State::Maximized);
            });
            if surface.is_initial_configure_sent() {
                surface.send_configure();
            }
            return;
        }
        let configured = if let Some(&id) = self.surface_to_window.get(&wl_id) {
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
        let wl_id = surface.wl_surface().id();
        if let Some(unmapped) = self.unmapped_wayland_toplevels.get_mut(&wl_id) {
            unmapped.requested_fullscreen = Some(true);
            surface.with_pending_state(|pending| {
                pending.states.set(xdg_toplevel::State::Fullscreen);
            });
            if surface.is_initial_configure_sent() {
                surface.send_configure();
            }
            return;
        }
        if let Some(&id) = self.surface_to_window.get(&wl_id) {
            self.dispatch(Action::SetFullscreen {
                id,
                fullscreen: true,
            });
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        let wl_id = surface.wl_surface().id();
        if let Some(unmapped) = self.unmapped_wayland_toplevels.get_mut(&wl_id) {
            unmapped.requested_fullscreen = Some(false);
            surface.with_pending_state(|pending| {
                pending.states.unset(xdg_toplevel::State::Fullscreen);
            });
            if surface.is_initial_configure_sent() {
                surface.send_configure();
            }
            return;
        }
        if let Some(&id) = self.surface_to_window.get(&wl_id) {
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
            let was_focused = self.core.focused_window() == Some(id);
            self.modal_windows.insert(id);
            self.sync_core_modal_parents();
            if self.maybe_rescue_overview_close_modal_for_child(id) {
                return;
            }
            let restored_maximized = was_focused && self.restore_pending_maximized_for_modal(id);
            self.apply_modal_presentation_with_focus_hint(id, &toplevel, restored_maximized);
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
        if !self
            .unmapped_wayland_toplevels
            .contains_key(&toplevel.wl_surface().id())
            || toplevel.is_initial_configure_sent()
        {
            toplevel.send_configure();
        }
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, _mode: DecorationMode) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        if !self
            .unmapped_wayland_toplevels
            .contains_key(&toplevel.wl_surface().id())
            || toplevel.is_initial_configure_sent()
        {
            toplevel.send_configure();
        }
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        if !self
            .unmapped_wayland_toplevels
            .contains_key(&toplevel.wl_surface().id())
            || toplevel.is_initial_configure_sent()
        {
            toplevel.send_configure();
        }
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
        self.sync_xwayland_selections_on_focus_change(focused);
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
        // Note: Smithay invokes `dropped` while holding the `PointerHandle`/`TouchHandle` inner
        // mutex during `unset_grab`. Output/window focus synchronization therefore runs right
        // after `pointer.button` / `touch.up` unwinds (in `apply_pointer_button` /
        // `handle_touch_up`), once `self.dnd_active` transitions to `false`.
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
            let raw_local = self.pointer_location - origin;
            let local = if let Some((sx, sy)) = self.xwayland_surface_scale(surface) {
                Point::<f64, Logical>::from((raw_local.x * sx, raw_local.y * sy))
            } else {
                raw_local
            };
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
            let logical_hint = if let Some((sx, sy)) = self.xwayland_surface_scale(surface) {
                Point::<f64, Logical>::from((location.x / sx, location.y / sy))
            } else {
                location
            };
            let local_x = logical_hint.x.clamp(0.0, (bounds.size.w - 1.0).max(0.0));
            let local_y = logical_hint.y.clamp(0.0, (bounds.size.h - 1.0).max(0.0));
            let next = self.clamp_pointer((bounds.loc.x + local_x, bounds.loc.y + local_y).into());
            self.auto_centered_pointer = None;
            self.pointer_location = next;
            pointer.set_location(next);
            self.sync_cursor_output_membership();
            self.sync_image_copy_cursors();
            self.needs_redraw = true;
        }
    }
}

// Expand `delegate_compositor!(KylverState)` so `WlRegion` can drop non-positive rectangle
// dimensions (`width <= 0 || height <= 0`) before Smithay 0.7.0's `Size::from` debug_assert
// panics on negative client regions (e.g. LibreOffice sending `(-1, -1)`).
delegate_global_dispatch!(KylverState: [
    WlCompositor: ()
] => CompositorState);
delegate_global_dispatch!(KylverState: [
    WlSubcompositor: ()
] => CompositorState);
delegate_dispatch!(KylverState: [
    WlCompositor: ()
] => CompositorState);
delegate_dispatch!(KylverState: [
    WlSurface: SurfaceUserData
] => CompositorState);
delegate_dispatch!(KylverState: [
    WlCallback: ()
] => CompositorState);
delegate_dispatch!(KylverState: [
    WlSubcompositor: ()
] => CompositorState);
delegate_dispatch!(KylverState: [
    WlSubsurface: SubsurfaceUserData
] => CompositorState);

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
delegate_shm!(KylverState);
delegate_dmabuf!(KylverState);
delegate_drm_syncobj!(KylverState);
// `wl_output` is delegated to Smithay's `OutputManagerState`; `zxdg_output_manager_v1` /
// `zxdg_output_v1` are dispatched by `KylverState` directly so XWayland receives per-output native
// physical geometry under `XWaylandScaleMode::Native` while Wayland clients continue receiving
// standard logical geometry.
delegate_global_dispatch!(KylverState: [
    WlOutput: WlOutputData
] => OutputManagerState);
delegate_dispatch!(KylverState: [
    WlOutput: OutputUserData
] => OutputManagerState);

impl KylverState {
    fn resolve_xdg_output_geometry(
        &self,
        smithay_output: &Output,
        client: &Client,
        is_xwayland: bool,
    ) -> (Point<i32, Logical>, Option<SmithaySize<i32, Logical>>) {
        if is_xwayland && self.xwayland_uses_per_output_native_space() {
            let output_id = self
                .outputs
                .iter()
                .find(|out| out.wl_output == *smithay_output)
                .or_else(|| {
                    let name = smithay_output.name();
                    self.outputs.iter().find(|out| out.info.name == name)
                })
                .map(|out| out.id);
            if let Some(entry) =
                output_id.and_then(|id| self.xwayland_output_space.entry_for_output(id))
            {
                return (entry.x11_rect.loc, Some(entry.x11_rect.size));
            }
            let size = smithay_output.current_mode().map(|mode| {
                smithay_output
                    .current_transform()
                    .transform_size(SmithaySize::from((mode.size.w.max(1), mode.size.h.max(1))))
            });
            return (smithay_output.current_location(), size);
        }

        let client_scale = self.client_compositor_state(client).client_scale();
        let loc = smithay_output.current_location();
        let logical_position = Point::<i32, Logical>::from((
            (f64::from(loc.x) * client_scale).round() as i32,
            (f64::from(loc.y) * client_scale).round() as i32,
        ));
        let logical_size = smithay_output.current_mode().map(|mode| {
            let out_scale = smithay_output.current_scale().fractional_scale();
            let scaled = SmithaySize::<i32, Logical>::from((
                ((f64::from(mode.size.w) / out_scale) * client_scale).round() as i32,
                ((f64::from(mode.size.h) / out_scale) * client_scale).round() as i32,
            ));
            smithay_output.current_transform().transform_size(scaled)
        });
        (logical_position, logical_size)
    }

    /// Synchronizes all live `zxdg_output_v1` resources with the latest output geometry and
    /// XWayland scale mode, emitting updated `logical_size` / `logical_position` and terminating
    /// `done` events only for instances whose reported geometry actually changed.
    pub fn sync_xdg_outputs(&mut self) {
        let mut instances = std::mem::take(&mut self.xdg_output_manager.instances);
        instances.retain_mut(|inst| {
            let Ok(xdg_output) = inst.xdg_output.upgrade() else {
                return false;
            };
            let Ok(wl_output) = inst.wl_output.upgrade() else {
                return false;
            };
            let Some(smithay_output) = inst.output.upgrade() else {
                return false;
            };
            let still_active = self
                .outputs
                .iter()
                .any(|out| out.global.is_some() && out.wl_output == smithay_output);
            if !still_active {
                return true;
            }
            let Some(client) = xdg_output.client() else {
                return false;
            };
            let is_xwayland = inst.is_xwayland || self.is_xwayland_client(&client);
            inst.is_xwayland = is_xwayland;
            let (pos, size) =
                self.resolve_xdg_output_geometry(&smithay_output, &client, is_xwayland);
            let pos_changed = inst.last_logical_pos != Some(pos);
            let size_changed = inst.last_logical_size != size;
            if pos_changed || size_changed {
                if size_changed && let Some(sz) = size {
                    xdg_output.logical_size(sz.w, sz.h);
                }
                if pos_changed {
                    xdg_output.logical_position(pos.x, pos.y);
                }
                if xdg_output.version() < 3 {
                    xdg_output.done();
                }
                if wl_output.version() >= 2 {
                    wl_output.done();
                }
                inst.last_logical_pos = Some(pos);
                inst.last_logical_size = size;
            }
            true
        });
        self.xdg_output_manager.instances = instances;
    }
}

impl GlobalDispatch<ZxdgOutputManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZxdgOutputManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZxdgOutputManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &ZxdgOutputManagerV1,
        request: zxdg_output_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zxdg_output_manager_v1::Request::GetXdgOutput {
            id,
            output: wl_output,
        } = request
        {
            let xdg_output = data_init.init(id, KylverXdgOutputUserData);
            let Some(smithay_output) = Output::from_resource(&wl_output) else {
                return;
            };
            let is_xwayland = state.is_xwayland_client(client);
            let (pos, size) =
                state.resolve_xdg_output_geometry(&smithay_output, client, is_xwayland);
            xdg_output.logical_position(pos.x, pos.y);
            if let Some(sz) = size {
                xdg_output.logical_size(sz.w, sz.h);
            }
            if xdg_output.version() >= 2 {
                xdg_output.name(smithay_output.name());
                xdg_output.description(smithay_output.description());
            }
            if xdg_output.version() < 3 {
                xdg_output.done();
            }
            if wl_output.version() >= 2 {
                wl_output.done();
            }
            state.xdg_output_manager.instances.push(XdgOutputInstance {
                xdg_output: xdg_output.downgrade(),
                wl_output: wl_output.downgrade(),
                output: smithay_output.downgrade(),
                is_xwayland,
                last_logical_pos: Some(pos),
                last_logical_size: size,
            });
        }
    }
}

impl Dispatch<ZxdgOutputV1, KylverXdgOutputUserData> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZxdgOutputV1,
        _request: zxdg_output_v1::Request,
        _data: &KylverXdgOutputUserData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        resource: &ZxdgOutputV1,
        _data: &KylverXdgOutputUserData,
    ) {
        state
            .xdg_output_manager
            .instances
            .retain(|inst| inst.xdg_output.id() != resource.id());
    }
}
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

fn surface_local_logical_size(
    states: &SurfaceData,
    is_root: bool,
    root_fallback_size: Option<Size>,
) -> Option<smithay::utils::Size<i32, Logical>> {
    if let Some(rs_data) = states.data_map.get::<RendererSurfaceStateUserData>() {
        let guard = rs_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(sz) = guard.surface_size().filter(|sz| sz.w > 0 && sz.h > 0) {
            return Some(sz);
        }
        // `RendererSurfaceState` is present and has no mapped view: the surface has no buffer
        // attached (unless it is a bufferless `kylver_rune_surface_v1` root surface with an
        // explicit fallback size).
        return is_root
            .then_some(root_fallback_size)
            .flatten()
            .filter(|sz| sz.width > 0 && sz.height > 0)
            .map(|sz| (sz.width, sz.height).into());
    }

    let (has_live_buffer, attr_buf_size) = {
        let mut guard = states.cached_state.get::<SurfaceAttributes>();
        let attrs = guard.current();
        let scale = attrs.buffer_scale.max(1);
        let swaps_axes = matches!(
            attrs.buffer_transform,
            wl_output::Transform::_90
                | wl_output::Transform::_270
                | wl_output::Transform::Flipped90
                | wl_output::Transform::Flipped270
        );
        let cached_buf_size = || {
            states
                .data_map
                .get::<CachedSurfaceBufferSize>()
                .and_then(|c| c.logical_buffer_size.lock().ok().and_then(|g| *g))
        };
        match attrs.buffer.as_ref() {
            Some(BufferAssignment::NewBuffer(buf)) => {
                let sz = if buf.is_alive() {
                    smithay::backend::renderer::buffer_dimensions(buf).map(|dims| {
                        let (bw, bh) = if swaps_axes {
                            (dims.h, dims.w)
                        } else {
                            (dims.w, dims.h)
                        };
                        Size::new((bw / scale).max(1), (bh / scale).max(1))
                    })
                } else {
                    None
                }
                .or_else(cached_buf_size);
                (true, sz)
            }
            Some(BufferAssignment::Removed) => (false, None),
            None => {
                let cached = cached_buf_size();
                (cached.is_some(), cached)
            }
        }
    };

    let fallback_sz = is_root
        .then_some(root_fallback_size)
        .flatten()
        .filter(|sz| sz.width > 0 && sz.height > 0);
    let mapped = has_live_buffer || fallback_sz.is_some();
    if !mapped {
        return None;
    }

    let viewport_dst = states
        .cached_state
        .get::<ViewportCachedState>()
        .current()
        .size()
        .filter(|sz| sz.w > 0 && sz.h > 0);
    if viewport_dst.is_some() {
        return viewport_dst;
    }

    attr_buf_size
        .or(fallback_sz)
        .filter(|sz| sz.width > 0 && sz.height > 0)
        .map(|sz| (sz.width, sz.height).into())
}

/// Computes the logical bounding box of `root` and all mapped descendant subsurfaces in `root`'s
/// surface-local coordinate space (`(0, 0)` = root surface top-left).
///
/// Returns `None` when neither the root surface nor any mapped subsurface has a known positive
/// logical size.
#[must_use]
pub fn surface_tree_bounding_box(
    root: &WlSurface,
    root_fallback_size: Option<Size>,
) -> Option<Rectangle<i32, Logical>> {
    let root_id = root.id();
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    let mut found_any = false;

    with_surface_tree_downward(
        root,
        Point::<i32, Logical>::from((0, 0)),
        |surf, states, &parent_loc| {
            let is_root = surf.id() == root_id;
            let Some(sz) = surface_local_logical_size(states, is_root, root_fallback_size) else {
                return TraversalAction::SkipChildren;
            };
            let offset = if is_root {
                Point::from((0, 0))
            } else {
                states
                    .cached_state
                    .get::<SubsurfaceCachedState>()
                    .current()
                    .location
            };
            let loc = parent_loc + offset;
            min_x = min_x.min(loc.x);
            min_y = min_y.min(loc.y);
            max_x = max_x.max(loc.x.saturating_add(sz.w));
            max_y = max_y.max(loc.y.saturating_add(sz.h));
            found_any = true;
            TraversalAction::DoChildren(loc)
        },
        |_, _, _| {},
        |_, _, _| true,
    );

    if found_any && max_x > min_x && max_y > min_y {
        Some(Rectangle::new(
            Point::from((min_x, min_y)),
            (max_x - min_x, max_y - min_y).into(),
        ))
    } else {
        None
    }
}

/// Computes the effective `xdg-shell` window geometry for `surface` in surface-local logical
/// coordinates by clamping/intersecting any positive `xdg_surface::set_window_geometry` with the
/// bounding box of `surface` and its mapped subsurfaces.
///
/// Per `xdg-shell`:
/// - When `set_window_geometry` is unset, defaults to the surface-tree bounding box.
/// - When `set_window_geometry` is set and the surface tree has a known bounding box, clamps the
///   geometry to their intersection (falling back to the bounding box if disjoint).
/// - Before any buffer is attached (`bbox == None`), returns the positive declared geometry if any.
#[must_use]
pub fn effective_window_geometry(
    surface: &WlSurface,
    root_fallback_size: Option<Size>,
) -> Option<Rectangle<i32, Logical>> {
    let declared_geo = with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry
            .filter(|geo| geo.size.w > 0 && geo.size.h > 0)
    });
    let bbox = surface_tree_bounding_box(surface, root_fallback_size);

    match (declared_geo, bbox) {
        (Some(geo), Some(bb)) => {
            let x0 = geo.loc.x.max(bb.loc.x);
            let y0 = geo.loc.y.max(bb.loc.y);
            let x1 = geo
                .loc
                .x
                .saturating_add(geo.size.w)
                .min(bb.loc.x.saturating_add(bb.size.w));
            let y1 = geo
                .loc
                .y
                .saturating_add(geo.size.h)
                .min(bb.loc.y.saturating_add(bb.size.h));
            if x1 > x0 && y1 > y0 {
                Some(Rectangle::new(
                    Point::from((x0, y0)),
                    (x1 - x0, y1 - y0).into(),
                ))
            } else {
                Some(bb)
            }
        }
        (None, Some(bb)) => Some(bb),
        (Some(geo), None) => Some(geo),
        (None, None) => None,
    }
}

/// Per-`wl_surface` monotonic content commit sequence stored in Smithay's `SurfaceData::data_map`.
///
/// Resolves a committed surface's logical size, preferring `xdg_surface::set_window_geometry`
/// clamped to the surface-tree bounding box (per `xdg-shell`), then `wp_viewporter`-adjusted
/// `RendererSurfaceState::surface_size` (or `ViewportCachedState::size` in headless mode), and
/// finally raw buffer dimensions divided by `buffer_scale`.
#[must_use]
pub fn resolve_committed_surface_size(
    surface: &WlSurface,
    _track_renderer_buffers: bool,
    fallback_buffer_size: Option<Size>,
) -> Option<Size> {
    effective_window_geometry(surface, fallback_buffer_size)
        .map(|geo| Size::new(geo.size.w, geo.size.h))
}

/// Returns the effective `xdg_surface::set_window_geometry` top-left offset clamped to the
/// bounding box of `surface` and its mapped subsurfaces (used to align CSD-shadowed clients like
/// Chromium/GTK4 flush against compositor borders and popups while preventing out-of-bounds
/// negative geometry offsets from creating empty bands).
#[must_use]
pub fn window_geometry_offset(surface: &WlSurface) -> Point<i32, Logical> {
    effective_window_geometry(surface, None)
        .map(|geo| geo.loc)
        .unwrap_or_default()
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

pub(crate) fn raw_managed_window_size_hints(window: &ManagedWindow) -> WindowSizeHints {
    match window {
        ManagedWindow::Wayland(toplevel) => {
            let surface = toplevel.wl_surface();
            let (raw_hints, declared_geo) = with_states(surface, |states| {
                let mut guard = states.cached_state.get::<SurfaceCachedState>();
                let cur = guard.current();
                (
                    WindowSizeHints {
                        min_width: cur.min_size.w.max(0),
                        min_height: cur.min_size.h.max(0),
                        max_width: cur.max_size.w.max(0),
                        max_height: cur.max_size.h.max(0),
                    }
                    .normalized(),
                    cur.geometry.filter(|geo| geo.size.w > 0 && geo.size.h > 0),
                )
            });
            let Some(bbox) = surface_tree_bounding_box(surface, None) else {
                return raw_hints;
            };
            let Some(eff_geo) = effective_window_geometry(surface, None) else {
                return raw_hints;
            };
            let clamped_w_from_geo = declared_geo.is_some_and(|geo| geo.size.w > eff_geo.size.w);
            let clamped_h_from_geo = declared_geo.is_some_and(|geo| geo.size.h > eff_geo.size.h);

            let mut hints = raw_hints;
            if (clamped_w_from_geo || hints.is_fixed_width())
                && hints.min_width > eff_geo.size.w
                && eff_geo.size.w <= bbox.size.w
            {
                hints.min_width = eff_geo.size.w;
                if hints.max_width > 0
                    && hints.max_width > eff_geo.size.w
                    && raw_hints.is_fixed_width()
                {
                    hints.max_width = eff_geo.size.w;
                }
            }
            if (clamped_h_from_geo || hints.is_fixed_height())
                && hints.min_height > eff_geo.size.h
                && eff_geo.size.h <= bbox.size.h
            {
                hints.min_height = eff_geo.size.h;
                if hints.max_height > 0
                    && hints.max_height > eff_geo.size.h
                    && raw_hints.is_fixed_height()
                {
                    hints.max_height = eff_geo.size.h;
                }
            }
            hints.normalized()
        }
        ManagedWindow::X11(x11) => {
            let min = x11.min_size().unwrap_or_default();
            let max = x11.max_size().unwrap_or_default();
            WindowSizeHints {
                min_width: min.w.max(0),
                min_height: min.h.max(0),
                max_width: max.w.max(0),
                max_height: max.h.max(0),
            }
            .normalized()
        }
    }
}

pub(crate) fn expand_size_hints_with_insets(
    raw: WindowSizeHints,
    insets: kylver_ssd::SsdInsets,
) -> WindowSizeHints {
    let raw = raw.normalized();
    let extra_w = (insets.left + insets.right).round().max(0.0) as i32;
    let extra_h = (insets.top + insets.bottom).round().max(0.0) as i32;
    WindowSizeHints {
        min_width: if raw.min_width > 0 {
            raw.min_width.saturating_add(extra_w)
        } else {
            0
        },
        min_height: if raw.min_height > 0 {
            raw.min_height.saturating_add(extra_h)
        } else {
            0
        },
        max_width: if raw.max_width > 0 {
            raw.max_width.saturating_add(extra_w)
        } else {
            0
        },
        max_height: if raw.max_height > 0 {
            raw.max_height.saturating_add(extra_h)
        } else {
            0
        },
    }
    .normalized()
}

#[cfg(test)]
mod tests;
