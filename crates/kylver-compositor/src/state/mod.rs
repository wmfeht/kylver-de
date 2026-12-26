// SPDX-License-Identifier: MIT

//! Shared Smithay Wayland protocol state wired to [`kylver_core`].

use std::{
    collections::{HashMap, HashSet, VecDeque},
    os::unix::io::OwnedFd,
    path::{Path, PathBuf},
    time::Instant,
};

use kylver_core::{CompositorState as CoreState, OutputId, Size, SpringReconciler, WindowId};
use kylver_gpu::{CaptureDmabufFormat, ClientBufferId};
use kylver_luau::{
    DecorationPluginRegistry, LayoutPluginRegistry, PluginWatcher, WorkflowRegistry,
};
use kylver_protocol::ipc::{InputDeviceSummary, KeyboardLockState};
use kylver_ssd::SsdEngine;
use kylver_tokens::{InputConfigStore, KeyboardConfig, ThemeStore, WindowRuleStore};
use smithay::{
    backend::input::{Keycode, TabletToolDescriptor, TouchSlot},
    desktop::PopupManager,
    input::{
        Seat, SeatState,
        keyboard::{KeyboardHandle, LedState, ModifiersState},
        pointer::{CursorImageStatus, PointerHandle},
        touch::TouchHandle,
    },
    reexports::{
        calloop::LoopHandle,
        wayland_server::{
            Client, DisplayHandle,
            backend::{ClientId, ObjectId},
        },
    },
    utils::{Logical, Point, Serial},
    wayland::{
        compositor::CompositorState,
        content_type::ContentTypeState,
        cursor_shape::CursorShapeManagerState,
        dmabuf::{DmabufGlobal, DmabufState},
        drm_syncobj::{DrmSyncPointSource, DrmSyncobjState},
        foreign_toplevel_list::ForeignToplevelListState,
        fractional_scale::FractionalScaleManagerState,
        idle_inhibit::IdleInhibitManagerState,
        output::OutputManagerState,
        pointer_constraints::PointerConstraintsState,
        pointer_gestures::PointerGesturesState,
        presentation::PresentationState,
        relative_pointer::RelativePointerManagerState,
        security_context::SecurityContextState,
        selection::{
            data_device::DataDeviceState,
            ext_data_control::DataControlState as ExtDataControlState,
            primary_selection::PrimarySelectionState,
            wlr_data_control::DataControlState as WlrDataControlState,
        },
        shell::xdg::{XdgShellState, decoration::XdgDecorationState, dialog::XdgDialogState},
        shm::ShmState,
        single_pixel_buffer::SinglePixelBufferState,
        tablet_manager::TabletManagerState,
        viewporter::ViewporterState,
        xdg_activation::XdgActivationState,
        xdg_foreign::XdgForeignState,
        xdg_system_bell::XdgSystemBellState,
        xwayland_keyboard_grab::XWaylandKeyboardGrabState,
        xwayland_shell::XWaylandShellState,
    },
    xwayland::{X11Surface, X11Wm},
};

use crate::{
    capture::CaptureManager,
    color_management::ColorManagementState,
    data_control::ClipboardPersistenceStore,
    focus::FocusTarget,
    foreign_toplevel::ForeignToplevelRegistry,
    frame_scheduling::FrameSchedulingConfig,
    gamma_control::{ColorControlArbiter, GammaControlState},
    hdr_store::HdrConfigStore,
    idle::IdleTracker,
    image_capture::ImageCopyCaptureManager,
    ime::ImeState,
    monitors::MonitorConfigStore,
    night_light::NightLightManager,
    output_management::OutputManagementState,
    output_registry::OutputRegistry,
    perf::PerfMonitor,
    presentation::{LastVBlankSample, TearingControlState},
    rune_surface::RuneSurfaceState,
    security_context::{GuardedSecurityContextSource, SecurityContextRegistry},
    session_lock::SessionLockRuntime,
    shell_protocol::ShellProtocolState,
    shell_supervisor::{ShellOwnershipMode, SupervisorStatus},
    stash::StashSuspendManager,
    theme_watch::ThemeWatcher,
    virtual_keyboard::VirtualKeyboardRegistry,
    xkb_state::XkbRuntimeState,
    xwayland::{ManagedWindow, XWaylandOutputSpace, XWaylandScaleMode, XWaylandSelectionBridge},
};
#[cfg(test)]
use smithay::wayland::selection::SelectionTarget;

mod activation;
mod animations;
mod bell;
use bell::SystemBellPlayer;
mod broker_badge;
mod capture_actions;
mod config_input;
mod config_reloads;
mod dispatch;
mod effects;
mod frames;
mod ghost_catalog;
mod gpu_resources;
mod hdr_popover;
mod idle_dpms;
mod init;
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
mod monitor_layout;
mod output_color;
mod outputs;
pub(crate) mod overview;
pub(crate) mod overview_a11y;
mod overview_keys;
pub(crate) use overview_keys::overview_can_confirm_empty_preview;
mod overview_rescue;
mod placement;
mod scene;
pub(crate) use scene::logical_bounds;
mod shell_panels;
mod snapshots;
mod stash;
mod stash_resume;
mod surface_geometry;
mod surface_outputs;
mod theme;
mod transparency;
mod types;
mod wayland_commit;
pub(crate) use wayland_commit::awaiting_first_buffer;
mod wayland_compositor;
mod wayland_seat;
mod wayland_xdg;
pub(crate) mod window_scene;
mod windows;
mod xdg_output;

pub use crate::syncobj::{SurfaceSyncPoints, vulkan_dmabuf_formats};
use config_input::build_input_watcher;
pub(crate) use ghost_catalog::ShellLaunchResult;
use init::build_kylver_state;
#[cfg(test)]
use modals::resolve_acyclic_modal_parent;
pub use monitor_config::{HdrCapabilityResolver, PendingDisplayConfirmation};
pub(crate) use shell_panels::shell_panel_contains_input_point;
pub use surface_geometry::{
    effective_window_geometry, resolve_committed_surface_size, surface_tree_bounding_box,
    window_geometry_offset,
};
pub(crate) use surface_geometry::{
    expand_size_hints_with_insets, managed_window_metadata, raw_managed_window_size_hints,
};
use surface_geometry::{raw_wayland_size_hints, wayland_toplevel_metadata};
#[cfg(test)]
use surface_outputs::{ceil_scale_from_120, wl_output_transform_from_quarter_turns};
pub use transparency::parse_active_opacity_sync_plugins;
#[cfg(test)]
use types::SETTINGS_SOCKET_NAME;
pub use types::{
    ActivationTokenVerdict, ActiveGestureOwner, BELL_MIN_INTERVAL, CachedGhostAppMeta, ClientState,
    ContentResizeAnchor, DndIcon, INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL, InputDeviceContext,
    KylverXdgOutputUserData, MAX_ACTIVATION_TOKEN_AGE, MAX_ACTIVATION_TOKENS,
    MAX_ACTIVATION_TOKENS_PER_CLIENT, SETTINGS_APP_ID, SETTINGS_BIN_NAME, SelectionOrigin,
    SettingsLaunchOutcome, ShellRestartPhase, SurfaceOutputState, VISUAL_BELL_DURATION,
    XdgOutputManager, client_is_sandboxed, compute_resize_anchor_offset, resolve_settings_binary,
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
    preferred_scale_sync_pending: bool,
    /// Monotonic revision bumped whenever managed window membership, metadata (`app_id`/`title`),
    /// or floating state changes (used by the O(1) `sync_window_decorations` fast-path skip key).
    metadata_revision: u64,
    overview_shortcuts_cache: Option<((u64, bool), kylver_ssd::OverviewTargetShortcuts)>,
    #[cfg(test)]
    overview_shortcut_resolve_count: usize,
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
    pub(crate) workspace_layouts_path: Option<PathBuf>,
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
    /// Active shell ownership mode reported in [`kylver_protocol::ipc::CompositorSnapshot`].
    pub shell_ownership_mode: ShellOwnershipMode,
    /// Live shell supervisor state reported in [`kylver_protocol::ipc::CompositorSnapshot`].
    pub shell_supervisor_status: SupervisorStatus,
    /// Cumulative number of compositor-initiated `kylver-shell` restarts in this session.
    pub shell_restart_count: u32,
    /// Cumulative number of compositor-initiated XWayland restarts in this session.
    pub xwayland_restart_count: u32,
    /// Set to `true` when `ControlRequest::ShellRestart` requests an immediate supervised
    /// `kylver-shell` restart in [`ShellOwnershipMode::CompositorOwned`] mode.
    pub pending_shell_restart: bool,
    pub shell_restart_phase: ShellRestartPhase,
    /// Unprivileged `kylver_rune_surface_v1` protocol server state for standalone GPU-free
    /// `xdg_toplevel` apps rendering via `memfd` Rune rings.
    pub rune_surfaces: RuneSurfaceState,
    /// Native compositor screen/video capture engine and `zwlr_screencopy_manager_v1` state.
    pub capture: CaptureManager,
    /// Modern `ext-image-capture-source-v1` + `ext-image-copy-capture-v1` server state.
    pub image_capture: ImageCopyCaptureManager,
    /// Live presented FPS and compositor process CPU% sampler.
    pub perf: PerfMonitor,
    pub perf_telemetry_enabled: bool,
    /// Persisted `~/.config/kylver/monitors.toml` display configuration store.
    pub monitor_store: MonitorConfigStore,
    /// Persisted `~/.config/kylver/hdr.toml` HDR configuration store and Tier 3 session state.
    pub hdr_store: HdrConfigStore,
    /// Live `notify` filesystem watcher for `~/.config/kylver/hdr.toml` hot-reloads.
    pub hdr_watcher: Option<ThemeWatcher>,
    /// Multi-output registry owning all connected Smithay `wl_output` globals and logical geometry.
    pub outputs: OutputRegistry,
    /// Standard `zwlr_output_management_v1` (v4) protocol server state.
    pub output_management: OutputManagementState,
    /// Standard `zwlr_gamma_control_v1` (v1) protocol server state and queued
    /// [`crate::gamma_control::PendingGammaUpdate`]s.
    pub gamma_control: GammaControlState,
    /// Wayland `wp_color_manager_v1` (v1–v3), `wp_color_representation_manager_v1`, and
    /// `frog_color_management_factory_v1` protocol server state.
    pub color_management: ColorManagementState,
    /// Per-output compositor-authoritative 15-second HDR confirmation/revert guards.
    pub pending_display_confirmations: HashMap<OutputId, PendingDisplayConfirmation>,
    /// Optional backend callback recomputing effective `hdr_capable` from hardware/EDID + override.
    hdr_capability_resolver: Option<HdrCapabilityResolver>,
    /// Tracks last applied `force_hdr_capable` value per output when no backend resolver is set.
    last_force_hdr_capable: HashMap<OutputId, bool>,
    /// Queued `(output_name, remaining_secs, error_message)` notifications for shell v7.
    pending_hdr_revert_events: Vec<(String, u8, String)>,
    /// Queued `(action, target_window_id, output_name)` popover commands for shell v7.
    pending_hdr_popover_commands: Vec<(String, Option<u64>, String)>,
    /// Set when HDR state mutated and `hdr_state_snapshot` should be pushed if popover is visible.
    pub hdr_state_dirty_for_popover: bool,
    /// Active `(target_window_id, output_id)` for the currently open/pinned `hdr-popover`.
    active_hdr_popover_target: Option<(Option<WindowId>, OutputId)>,
    /// Set once `"close"` has been emitted for the current visible `hdr-popover` session so
    /// consecutive lock-entry hooks do not emit duplicate `"close"` events prior to client ACK.
    pub(crate) hdr_popover_close_emitted: bool,
    /// Simulated HDR preview flag toggled on the nested backend via IPC.
    pub simulated_nested_hdr: bool,
    /// Pure Gamma ↔ Night Light arbitration policy evaluator.
    pub color_arbiter: ColorControlArbiter,
    /// Compositor Night Light scheduler, persisted `night_light.toml` store, and toggle ramp.
    pub night_light: NightLightManager,
    /// Last timestamp when a mid-ramp Night Light `CompositorSnapshot` was broadcast to
    /// `kylver-shell` (throttled to ~100ms during the 1200ms toggle ramp).
    last_night_light_snapshot_push: Option<Instant>,
    /// Whether this compositor instance is running in `--backend headless` (no Vulkan/GPU context).
    pub headless_mode: bool,
    pub(crate) suppress_activation_env: bool,
    /// Monotonic revision bumped whenever compositor snapshot state changes (used by D-Bus sync).
    pub state_revision: u64,
    pub(crate) structural_revision: u64,
    pub(crate) max_outcome_strength: Option<kylver_protocol::automation::OutcomeStrength>,
    /// Default top strut inset used when no out-of-process `kylver-shell` panels are mounted.
    pub default_top_inset: i32,
    /// Most recent primary output refresh rate in millihertz (for `OutputSummary`).
    pub last_output_refresh_mhz: i32,
    /// Latest keyboard modifier state (used for `Mod+LeftClick` / `Mod+RightClick` grabs).
    pub modifiers: ModifiersState,
    /// The nested backend accepts Alt when the host owns Super.
    pub(crate) nested_alt_mod: bool,
    /// Latest XKB locked modifier flags (`Caps Lock`, `Num Lock`) mirrored into
    /// [`kylver_protocol::ipc::CompositorSnapshot::keyboard_locks`].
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
    /// Pointer button codes whose `Pressed` event dismissed `hdr-popover` outside its surface so
    /// their matching `Released` event is consumed early without leaking to clients.
    suppressed_pointer_buttons: HashSet<u32>,
    /// Raw stylus barrel button codes whose `Pressed` event dismissed `hdr-popover` outside its
    /// surface so their matching `Released` event is consumed early without leaking to clients.
    suppressed_tablet_buttons: HashSet<u32>,
    /// Tracks whether a stylus tip `Down` dismissed `hdr-popover` outside its surface so the
    /// matching `Up` (and its `tool.motion`) is suppressed cleanly.
    suppressed_tablet_tip: bool,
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
    /// `zxdg_exporter_v2` / `zxdg_importer_v2` global state for cross-client parent linkage.
    pub xdg_foreign_state: XdgForeignState,
    /// `xdg_system_bell_v1` global state for client system bell requests.
    pub xdg_system_bell_state: XdgSystemBellState,
    /// `ext_foreign_toplevel_list_v1` global state (filtered to non-sandboxed clients).
    pub foreign_toplevel_list: ForeignToplevelListState,
    /// Registry mapping managed [`WindowId`]s to their `ext_foreign_toplevel_handle_v1` handles.
    pub foreign_toplevels: ForeignToplevelRegistry,
    /// Set of currently modal `xdg_dialog_v1` managed windows.
    pub modal_windows: HashSet<WindowId>,
    pub(crate) headless_modal_parents: HashMap<WindowId, WindowId>,
    /// Surfaces with a live `xdg_dialog_v1` role object (modal or non-modal).
    pub(crate) xdg_dialog_surfaces: HashSet<ObjectId>,
    /// Layered `rules/*.toml` store for placement, transparency, and HDR rules.
    pub rules_store: WindowRuleStore,
    /// Non-recursive filesystem watcher for live `rules/*.toml` hot-reload.
    pub(crate) rules_watcher: Option<ThemeWatcher>,
    pub(crate) sync_opacity_cache: transparency::ActiveSyncOpacityCache,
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
    system_bell_mode: kylver_tokens::SystemBellMode,
    pub last_visual_bell: Option<Instant>,
    last_audible_bell: Option<Instant>,
    pub(crate) broker_activity: bool,
    broker_badge: broker_badge::Presentation,
    system_bell_count: u64,
    system_bell_sound_count: u64,
    pending_bell_event: Option<Option<WindowId>>,
    system_bell_player: SystemBellPlayer,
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
    pub(crate) pending_stash_resumes: HashMap<WindowId, bool>,
    /// Cached synced Start Menu app catalog metadata & fallback `exec_argv` keyed by `desktop_id`.
    app_catalog_cache: HashMap<String, CachedGhostAppMeta>,
    /// Short-lived workspace affinities for recently launched overview ghost apps (`15 s` TTL).
    pending_ghost_launches: Vec<PendingGhostLaunchAffinity>,
    pending_ghost_shell_requests: HashMap<u64, ClientId>,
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
    /// Suppresses intermediate focus/activation effects during multi-step rescue transfers.
    suppress_focus_effects: bool,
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
    last_output_vblanks: HashMap<OutputId, (LastVBlankSample, crate::presentation::FrameContents)>,
    presentation_evidence: crate::presentation::PresentationEvidenceTracker,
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
    /// Terminal executable used by the terminal shortcut.
    pub terminal_cmd: String,
    /// Whether a right-button drag pan is currently active inside overview mode.
    overview_pan_drag: bool,
    pub(crate) overview_stash_hovered: bool,
    pub(crate) overview_launch_button_hovered: Option<kylver_ssd::OverviewLaunchFailureAction>,
    pub(crate) overview_a11y: overview_a11y::OverviewA11yBridge,
    /// Active libinput multi-finger touchpad swipe gesture state.
    active_swipe: Option<ActiveSwipeGesture>,
    /// Cached `(1-based tab index, total tabs)` per `(workspace, window_id)` snapshotted before
    /// overview mode strips per-column `tab_strip` metadata.
    tab_badge_cache: HashMap<(kylver_core::WorkspaceKey, WindowId), (usize, usize)>,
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

/// Backend resources and initial output size resolved after binding the Wayland socket.
pub(crate) struct BackendStartup {
    pub(crate) display_handle: DisplayHandle,
    pub(crate) socket_name: String,
    pub(crate) initial_size: Size,
    pub(crate) track_renderer_buffers: bool,
}

struct StartupPaths<'a> {
    layouts_dir: Option<&'a Path>,
    workflows_dir: Option<&'a Path>,
    active_layout: Option<&'a str>,
    keybinds_path: Option<PathBuf>,
    settings_socket_path: Option<PathBuf>,
}

impl<'a> StartupPaths<'a> {
    fn new(
        layouts_dir: Option<&'a Path>,
        workflows_dir: Option<&'a Path>,
        active_layout: Option<&'a str>,
    ) -> Self {
        Self {
            layouts_dir,
            workflows_dir,
            active_layout,
            keybinds_path: None,
            settings_socket_path: None,
        }
    }
}

impl KylverState {
    pub(crate) const fn should_publish_activation_env(&self) -> bool {
        !self.headless_mode && !self.suppress_activation_env
    }

    /// Start from the backend's actual output and socket, applying the configured overrides.
    pub(crate) fn from_backend(
        backend: BackendStartup,
        config: &crate::CompositorConfig,
    ) -> anyhow::Result<Self> {
        let theme_store = match config.user_theme_path.clone() {
            Some(path) => ThemeStore::load_from_paths(None, Some(path)),
            None => ThemeStore::load_default(),
        };
        let paths = StartupPaths {
            layouts_dir: config.layouts_dir.as_deref(),
            workflows_dir: config.workflows_dir.as_deref(),
            active_layout: config.active_layout.as_deref(),
            keybinds_path: config.keybinds_path.clone(),
            settings_socket_path: config.settings_socket_path.clone(),
        };
        build_kylver_state(backend, theme_store, paths)
    }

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
        let backend = BackendStartup {
            display_handle,
            socket_name,
            initial_size,
            track_renderer_buffers,
        };
        let paths = StartupPaths::new(layouts_dir, workflows_dir, active_layout);
        build_kylver_state(backend, ThemeStore::load_default(), paths)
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
        let backend = BackendStartup {
            display_handle,
            socket_name,
            initial_size,
            track_renderer_buffers,
        };
        let paths = StartupPaths::new(layouts_dir, workflows_dir, active_layout);
        build_kylver_state(backend, theme_store, paths)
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
        let backend = BackendStartup {
            display_handle,
            socket_name,
            initial_size,
            track_renderer_buffers,
        };
        let paths = StartupPaths {
            keybinds_path,
            settings_socket_path,
            ..StartupPaths::new(layouts_dir, workflows_dir, active_layout)
        };
        build_kylver_state(backend, theme_store, paths)
    }
}

#[cfg(test)]
mod tests;
