//! Shared Smithay Wayland protocol state wired to [`kylver_core`].

use std::{
    collections::{HashMap, HashSet, VecDeque},
    os::unix::{io::OwnedFd, net::UnixStream},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use kylver_core::{
    Action, CloseOverviewMode, CompositorState as CoreState, GesturePhase, KeyModifiers, OutputId,
    OutputInsets, OverviewDirection, OverviewItemId, Rect, ResizeEdges, Size, SpringConfig,
    SpringReconciler, StashSuspendState, WindowId, WindowSizeHints,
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
        kylver_shell_manager_v1::{KylverShellManagerV1, PanelRole},
    },
};
use kylver_ssd::SsdEngine;
use kylver_tokens::{InputConfig, InputConfigStore, KeyboardConfig, ThemeStore};
use smithay::{
    backend::{
        allocator::dmabuf::Dmabuf,
        input::{
            AbsolutePositionEvent, Axis, AxisSource, ButtonState, Device, Event, InputBackend,
            InputEvent, KeyState, Keycode, PointerAxisEvent, ProximityState,
            TabletToolCapabilities, TabletToolDescriptor, TabletToolEvent,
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
        find_popup_root_surface,
    },
    input::{
        Seat, SeatHandler, SeatState,
        keyboard::{KeyboardHandle, LedState, ModifiersState, XkbConfig},
        pointer::{CursorImageStatus, Focus, MotionEvent, PointerHandle},
        touch::TouchHandle,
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
    utils::{Logical, Point, SERIAL_COUNTER, Serial, Transform},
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
        pointer_constraints::PointerConstraintsState,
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
            TabletManagerState, TabletSeatHandler, TabletSeatUserData, TabletToolUserData,
            TabletUserData,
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
    ime::ImeState,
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
    shell_protocol::ShellProtocolState,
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
mod input_constraints;
mod input_events;
mod input_gestures;
mod input_hit_test;
mod input_ime_echo;
mod input_key_repeat;
mod input_keyboard;
mod input_pointer;
mod input_pointer_button;
mod input_reset;
mod input_tablet;
mod input_touch;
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
