//! Shared Smithay Wayland protocol state wired to [`kylver_core`].

use std::{
    collections::{HashMap, HashSet, VecDeque},
    os::unix::{io::OwnedFd, net::UnixStream},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use kylver_core::{
    Action, CloseOverviewMode, CompositorState as CoreState, GesturePhase, KeyChord, KeyModifiers,
    OutputId, OutputInsets, OverviewDirection, OverviewItemId, Rect, ResizeEdges, Size,
    SpringConfig, SpringReconciler, StashSuspendState, WindowId, WindowPose, WindowSizeHints,
};
use kylver_gpu::{CaptureDmabufFormat, ClientBufferId};
use kylver_luau::{
    DecorationPluginRegistry, FocusPolicy, KeybindOverrides, LayoutPluginRegistry, PluginWatcher,
    WorkflowRegistry, WorkspaceLayoutConfig,
};
use kylver_protocol::{
    ipc::{
        CaptureAction, CaptureAudioMode, CaptureTarget, InputDeviceSummary, KeyboardLockState,
        OutputSummary,
    },
    wayland::server::{
        kylver_rune_surface_manager_v1::KylverRuneSurfaceManagerV1,
        kylver_shell_manager_v1::{
            KeyboardInteractivity, KylverShellManagerV1, PanelLayer, PanelRole,
        },
    },
};
use kylver_ssd::SsdEngine;
use kylver_tokens::{
    DEFAULT_SCROLL_FACTOR, InputConfig, InputConfigStore, KeyboardConfig, MAX_SCROLL_FACTOR,
    MIN_SCROLL_FACTOR, ThemeStore,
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
            utils::{on_commit_buffer_handler, with_renderer_surface_state},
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
            },
        },
        wayland_protocols_wlr::{
            gamma_control::v1::server::zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1,
            output_management::v1::server::zwlr_output_manager_v1::ZwlrOutputManagerV1,
            screencopy::v1::server::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, Resource,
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
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Serial, Transform},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            BufferAssignment, CompositorClientState, CompositorHandler, CompositorState,
            RegionUserData, SubsurfaceCachedState, SubsurfaceUserData, SurfaceAttributes,
            SurfaceUserData, add_blocker, add_pre_commit_hook, get_parent, with_states,
        },
        content_type::{ContentTypeState, ContentTypeSurfaceCachedState},
        cursor_shape::CursorShapeManagerState,
        dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        drm_syncobj::{
            DrmSyncPointSource, DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState,
        },
        foreign_toplevel_list::{ForeignToplevelListHandler, ForeignToplevelListState},
        fractional_scale::{FractionalScaleHandler, FractionalScaleManagerState},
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
            PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
            XdgToplevelSurfaceData,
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
use tracing::{debug, warn};

use crate::{
    capture::CaptureManager,
    data_control::ClipboardPersistenceStore,
    focus::FocusTarget,
    foreign_toplevel::ForeignToplevelRegistry,
    frame_scheduling::FrameSchedulingConfig,
    gamma_control::{ColorControlArbiter, GammaControlState},
    idle::IdleTracker,
    image_capture::ImageCopyCaptureManager,
    ime::{ImeKeyRouting, ImeState},
    monitors::{MonitorConfigStore, TearingPolicy},
    night_light::NightLightManager,
    output_management::OutputManagementState,
    output_registry::OutputRegistry,
    perf::PerfMonitor,
    presentation::{CLOCK_MONOTONIC_ID, LastVBlankSample, TearingControlState},
    rune_surface::{RuneSurfaceRecord, RuneSurfaceState},
    security_context::{
        GuardedSecurityContextSource, SecurityContextRegistry, can_view_privileged_desktop,
    },
    session_lock::SessionLockRuntime,
    shell_protocol::{ShellProtocolState, panel_layer_rank},
    shell_supervisor::{ShellOwnershipMode, SupervisorStatus},
    stash::{OverviewConfig, StashConfig, StashSuspendManager, WorkspaceConfig},
    syncobj::{clear_surface_sync_points, snapshot_surface_sync_points},
    theme_watch::ThemeWatcher,
    virtual_keyboard::VirtualKeyboardRegistry,
    xkb_state::XkbRuntimeState,
    xwayland::{ManagedWindow, XWaylandOutputSpace, XWaylandScaleMode, XWaylandSelectionBridge},
};

mod activation;
mod animations;
mod bell;
mod capture_actions;
mod config_input;
mod config_reloads;
mod dispatch;
mod effects;
mod frames;
mod ghost_catalog;
mod gpu_resources;
mod idle_dpms;
mod modal_relocation;
mod modals;
mod monitor_config;
mod output_color;
mod outputs;
mod overview;
mod overview_keys;
mod overview_rescue;
mod shell_panels;
mod snapshots;
mod stash;
mod surface_geometry;
mod surface_outputs;
mod theme;
mod types;
mod windows;
mod xdg_output;

pub use crate::syncobj::{SurfaceSyncPoints, vulkan_dmabuf_formats};
use config_input::build_input_watcher;
#[cfg(test)]
use modals::resolve_acyclic_modal_parent;
pub(crate) use shell_panels::shell_panel_contains_input_point;
pub use surface_geometry::{
    effective_window_geometry, resolve_committed_surface_size, surface_tree_bounding_box,
    window_geometry_offset,
};
pub(crate) use surface_geometry::{
    expand_size_hints_with_insets, managed_window_metadata, raw_managed_window_size_hints,
};
#[cfg(test)]
use surface_outputs::{ceil_scale_from_120, wl_output_transform_from_quarter_turns};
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

#[cfg(test)]
mod tests;
