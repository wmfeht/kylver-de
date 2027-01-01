// SPDX-License-Identifier: MIT

use std::{
    collections::{HashMap, HashSet, VecDeque},
    os::unix::io::OwnedFd,
    path::{Path, PathBuf},
    time::Instant,
};

use kylver_core::{
    CompositorState as CoreState, DmabufFormatPair, OutputId, Size, SpringReconciler, WindowId,
};
use kylver_gpu::{CaptureDmabufFormat, ClientBufferId, ScanoutFormatModifier};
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
        dmabuf::{DmabufFeedback, DmabufGlobal, DmabufState},
        drm_syncobj::{DrmSyncPointSource, DrmSyncobjState},
        foreign_toplevel_list::ForeignToplevelListState,
        fractional_scale::FractionalScaleManagerState,
        idle_inhibit::IdleInhibitManagerState,
        keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState,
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
        xdg_system_bell::XdgSystemBellState,
        xwayland_keyboard_grab::XWaylandKeyboardGrabState,
        xwayland_shell::XWaylandShellState,
    },
    xwayland::{X11Surface, X11Wm},
};

use crate::{
    alpha_modifier::AlphaModifierState,
    background_effect::BackgroundEffectState,
    capture::CaptureManager,
    color_management::ColorManagementState,
    data_control::ClipboardPersistenceStore,
    ext_workspace::ExtWorkspaceState,
    focus::FocusTarget,
    foreign_toplevel::ForeignToplevelRegistry,
    frame_pacing::FramePacingState,
    frame_scheduling::FrameSchedulingConfig,
    gamma_control::{ColorControlArbiter, GammaControlState},
    hdr_store::HdrConfigStore,
    idle::IdleTracker,
    image_capture::ImageCopyCaptureManager,
    ime::ImeState,
    layer_shell::LayerShellRuntime,
    monitors::MonitorConfigStore,
    night_light::NightLightManager,
    output_management::OutputManagementState,
    output_registry::OutputRegistry,
    perf::PerfMonitor,
    portal_bridge::PortalBridgeState,
    presentation::{LastVBlankSample, TearingControlState},
    rune_surface::RuneSurfaceState,
    security_context::{GuardedSecurityContextSource, SecurityContextRegistry},
    session_lock::SessionLockRuntime,
    session_management::SessionManagementState,
    shell_protocol::ShellProtocolState,
    shell_supervisor::{ShellOwnershipMode, SupervisorStatus},
    stash::StashSuspendManager,
    theme_watch::ThemeWatcher,
    toplevel_drag::ToplevelDragState,
    toplevel_icon::ToplevelIconState,
    toplevel_tag::ToplevelTagState,
    virtual_keyboard::VirtualKeyboardRegistry,
    wlr_foreign_toplevel::WlrForeignToplevelState,
    xdg_foreign::KylverXdgForeignState,
    xkb_state::XkbRuntimeState,
    xwayland::{ManagedWindow, XWaylandOutputSpace, XWaylandScaleMode, XWaylandSelectionBridge},
};
#[cfg(test)]
use smithay::wayland::selection::SelectionTarget;

mod activation;
mod animations;
mod bell;
use bell::SystemBellPlayer;
mod capture_actions;
mod config_input;
mod config_reloads;
mod dispatch;
mod effects;
pub(crate) use effects::scrub_user_app_env;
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
pub(crate) mod input_inhibit;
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
pub(crate) use theme::apply_portal_wallpaper_target;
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
pub(crate) use input_hit_test::{WarpRootPlacement, subsurface_root_and_offset};
pub(crate) use input_pointer::ActivePointerConstraint;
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
    surface_local_logical_size,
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
    resolve_settings_binary_with, resolve_settings_binary_with_home, settings_socket_path,
    settings_socket_path_with, settings_socket_path_with_uid, vt_switch_target,
};
use types::{
    ActiveKeyRepeat, ActiveSwipeGesture, CachedSurfaceBufferSize, GHOST_LAUNCH_AFFINITY_TTL,
    MAX_BELL_RATE_LIMIT_CLIENTS, MAX_KEY_REPEAT_TICKS_PER_POLL, MAX_MODAL_CHAIN_DEPTH,
    MAX_PENDING_GHOST_LAUNCH_AFFINITIES, MAX_RECENT_INPUT_SERIALS, MAX_UNTRUSTED_ACTIVATION_TOKENS,
    OVERVIEW_CLOSE_RESCUE_WINDOW, OverviewKeyOutcome, PendingBufferCommitKind, PendingCommitInfo,
    PendingGhostLaunchAffinity, PendingResizeAnchor, PendingToplevelPlacement, SwipeAxis,
    UnmappedWaylandToplevel, XdgOutputInstance, send_settings_focus_async,
};
pub(crate) use types::{SurfaceContentCommitSeq, surface_content_commit_seq};

pub struct KylverState {
    pub core: CoreState,
    pub reconciler: SpringReconciler,
    pub last_tick: Instant,
    last_plugin_poll: Instant,
    pub layout_registry: LayoutPluginRegistry,
    pub workflow_registry: WorkflowRegistry,
    pub decoration_registry: DecorationPluginRegistry,
    pub ssd_engine: SsdEngine,
    pub(crate) decorations_dirty: bool,
    pub(crate) moving_drag_windows: HashSet<WindowId>,
    preferred_scale_sync_pending: bool,
    pub(crate) metadata_revision: u64,
    overview_shortcuts_cache: Option<((u64, bool), kylver_ssd::OverviewTargetShortcuts)>,
    #[cfg(test)]
    overview_shortcut_resolve_count: usize,
    #[cfg(test)]
    decoration_sync_count: usize,
    #[cfg(test)]
    tab_badge_refresh_count: usize,
    pub plugin_watcher: Option<PluginWatcher>,
    pub keybinds_watcher: Option<ThemeWatcher>,
    pub(crate) workspace_layouts_path: Option<PathBuf>,
    layouts_config_watcher: Option<ThemeWatcher>,
    pub theme_watcher: Option<ThemeWatcher>,
    pub theme_store: ThemeStore,
    pub input_store: InputConfigStore,
    input_store_explicit: bool,
    pub input_watcher: Option<ThemeWatcher>,
    shell_config_watcher: Option<ThemeWatcher>,
    frame_scheduling: FrameSchedulingConfig,
    pub xkb_runtime: XkbRuntimeState,
    pub device_summaries: Vec<InputDeviceSummary>,
    pub gpu_summaries: Vec<kylver_protocol::ipc::GpuSummary>,
    pub pending_device_reconfig: bool,
    pub cursor_generation: u64,
    last_applied_cursor: (String, u32),
    last_applied_keyboard: KeyboardConfig,
    pub device_scroll_factors: HashMap<String, f64>,
    pub device_mapped_outputs: HashMap<String, String>,
    pub shell: ShellProtocolState,
    pub layer_shell: LayerShellRuntime,
    pub shell_ownership_mode: ShellOwnershipMode,
    pub base_shell_ownership: ShellOwnershipMode,
    pub shell_disable_reason: Option<kylver_tokens::ShellDisableReason>,
    pub pending_shell_ownership_mode: Option<ShellOwnershipMode>,
    pub locker_command_config: kylver_tokens::LockerCommandConfig,
    pub shell_supervisor_status: SupervisorStatus,
    pub shell_restart_count: u32,
    pub xwayland_restart_count: u32,
    pub pending_shell_restart: bool,
    pub shell_restart_phase: ShellRestartPhase,
    pub rune_surfaces: RuneSurfaceState,
    pub capture: CaptureManager,
    pub image_capture: ImageCopyCaptureManager,
    pub perf: PerfMonitor,
    pub perf_telemetry_enabled: bool,
    pub monitor_store: MonitorConfigStore,
    pub hdr_store: HdrConfigStore,
    pub hdr_watcher: Option<ThemeWatcher>,
    pub outputs: OutputRegistry,
    pub output_management: OutputManagementState,
    pub gamma_control: GammaControlState,
    pub color_management: ColorManagementState,
    pub pending_display_confirmations: HashMap<OutputId, PendingDisplayConfirmation>,
    hdr_capability_resolver: Option<HdrCapabilityResolver>,
    last_force_hdr_capable: HashMap<OutputId, bool>,
    pending_hdr_revert_events: Vec<(String, u8, String)>,
    pending_hdr_popover_commands: Vec<(String, Option<u64>, String)>,
    pub hdr_state_dirty_for_popover: bool,
    active_hdr_popover_target: Option<(Option<WindowId>, OutputId)>,
    pub(crate) hdr_popover_close_emitted: bool,
    pub simulated_nested_hdr: bool,
    pub color_arbiter: ColorControlArbiter,
    pub night_light: NightLightManager,
    last_night_light_snapshot_push: Option<Instant>,
    pub headless_mode: bool,
    pub(crate) suppress_activation_env: bool,
    pub state_revision: u64,
    pub(crate) structural_revision: u64,
    pub(crate) max_outcome_strength: Option<kylver_protocol::automation::OutcomeStrength>,
    pub default_top_inset: i32,
    pub last_output_refresh_mhz: i32,
    pub modifiers: ModifiersState,
    pub(crate) nested_alt_mod: bool,
    pub keyboard_locks: KeyboardLockState,
    led_state: LedState,
    pending_led_state: Option<LedState>,
    active_key_repeat: Option<ActiveKeyRepeat>,
    suppressed_keys: HashSet<Keycode>,
    suppressed_pointer_buttons: HashSet<u32>,
    suppressed_tablet_buttons: HashSet<u32>,
    suppressed_tablet_tip: bool,
    pub(crate) release_chord: input_inhibit::ConfiguredReleaseChord,
    pub(crate) shortcuts_inhibit: input_inhibit::InputShortcutsInhibitState,
    pub display_handle: DisplayHandle,
    pub socket_name: String,
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub xdg_decoration_state: XdgDecorationState,
    pub xdg_dialog_state: XdgDialogState,
    pub xdg_foreign_state: KylverXdgForeignState,
    pub xdg_system_bell_state: XdgSystemBellState,
    pub toplevel_drag: ToplevelDragState,
    pub toplevel_icon: ToplevelIconState,
    pub toplevel_tag: ToplevelTagState,
    pub session_management: SessionManagementState,
    pub foreign_toplevel_list: ForeignToplevelListState,
    pub foreign_toplevels: ForeignToplevelRegistry,
    pub ext_workspace: ExtWorkspaceState,
    pub wlr_foreign_toplevel: WlrForeignToplevelState,
    pub modal_windows: HashSet<WindowId>,
    pub(crate) headless_modal_parents: HashMap<WindowId, WindowId>,
    pub(crate) xdg_dialog_surfaces: HashSet<ObjectId>,
    pub rules_store: WindowRuleStore,
    pub(crate) rules_watcher: Option<ThemeWatcher>,
    pub(crate) window_placement_sources: HashMap<WindowId, kylver_core::rules::PlacementSource>,
    pub(crate) window_placement_rule_ids: HashMap<WindowId, String>,
    pub(crate) window_placement_centered: HashMap<WindowId, bool>,
    suppress_placement_override: bool,
    pub(crate) sync_opacity_cache: transparency::ActiveSyncOpacityCache,
    pending_toplevel_placement: HashMap<WindowId, PendingToplevelPlacement>,
    unmapped_wayland_toplevels: HashMap<ObjectId, UnmappedWaylandToplevel>,
    pending_compositor_resize_serial: HashMap<WindowId, Serial>,
    suppress_compositor_resize_serial_for: Option<WindowId>,
    suppress_initial_configure_for: Option<WindowId>,
    pending_resize_anchors: HashMap<WindowId, PendingResizeAnchor>,
    system_bell_mode: kylver_tokens::SystemBellMode,
    pub last_visual_bell: Option<Instant>,
    last_audible_bell: Option<Instant>,
    focus_epoch: u64,
    system_bell_count: u64,
    system_bell_sound_count: u64,
    pending_bell_event: Option<Option<WindowId>>,
    system_bell_player: SystemBellPlayer,
    bell_last_ring_by_client: HashMap<ClientId, Instant>,
    bell_last_unattributed_ring: Option<Instant>,
    pub shm_state: ShmState,
    pub dmabuf_state: DmabufState,
    dmabuf_global: Option<DmabufGlobal>,
    default_dmabuf_feedback: Option<DmabufFeedback>,
    default_dmabuf_fourccs: HashSet<u32>,
    render_sampleable_formats: Vec<DmabufFormatPair>,
    allowed_secondary_scanout_formats: Vec<ScanoutFormatModifier>,
    dmabuf_formats_gen: u64,
    capture_dmabuf_formats: Vec<CaptureDmabufFormat>,
    capture_dmabuf_dev_t: Option<u64>,
    pub drm_syncobj_state: Option<DrmSyncobjState>,
    pending_syncobj_sources: Vec<(Client, DrmSyncPointSource)>,
    pub output_manager_state: OutputManagerState,
    pub xdg_output_manager: XdgOutputManager,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub ext_data_control_state: ExtDataControlState,
    pub wlr_data_control_state: WlrDataControlState,
    pub clipboard_persistence: ClipboardPersistenceStore,
    pub stash: StashSuspendManager,
    pub(crate) pending_stash_resumes: HashMap<WindowId, bool>,
    app_catalog_cache: HashMap<String, CachedGhostAppMeta>,
    pending_ghost_launches: Vec<PendingGhostLaunchAffinity>,
    pending_ghost_shell_requests: HashMap<u64, ClientId>,
    unrouted_new_windows: HashSet<WindowId>,
    wayland_window_pidfds: HashMap<WindowId, (u32, OwnedFd)>,
    pub(crate) clipboard_owner_client: Option<ClientId>,
    pub(crate) clipboard_owner_source:
        Option<smithay::reexports::wayland_server::backend::ObjectId>,
    pub(crate) primary_selection_owner_client: Option<ClientId>,
    pub(crate) primary_selection_owner_source:
        Option<smithay::reexports::wayland_server::backend::ObjectId>,
    pub(crate) pending_selection_owner_client: Option<(
        ClientId,
        smithay::reexports::wayland_server::backend::ObjectId,
    )>,
    pub(crate) recent_overview_close_requests: HashMap<WindowId, Instant>,
    suppress_focus_effects: bool,
    #[cfg(test)]
    pub test_unsignaled_sync_windows: HashSet<WindowId>,
    pub viewporter_state: ViewporterState,
    pub single_pixel_buffer_state: SinglePixelBufferState,
    pub fractional_scale_state: FractionalScaleManagerState,
    pub xdg_activation_state: XdgActivationState,
    recent_input_serials: VecDeque<(Serial, ClientId, Instant)>,
    pub security_context_state: SecurityContextState,
    pub security_context_registry: SecurityContextRegistry,
    pending_security_contexts: Vec<GuardedSecurityContextSource>,
    pub cursor_shape_state: CursorShapeManagerState,
    pub relative_pointer_state: RelativePointerManagerState,
    pub pointer_constraints_state: PointerConstraintsState,
    pub idle_inhibit_state: IdleInhibitManagerState,
    pub keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState,
    pub presentation_state: PresentationState,
    presentation_clock_id: u32,
    pub tearing_control_state: TearingControlState,
    pub frame_pacing: FramePacingState,
    pub alpha_modifier: AlphaModifierState,
    pub background_effect: BackgroundEffectState,
    pub content_type_state: ContentTypeState,
    last_output_vblanks: HashMap<OutputId, (LastVBlankSample, crate::presentation::FrameContents)>,
    presentation_evidence: crate::presentation::PresentationEvidenceTracker,
    pub idle_tracker: IdleTracker,
    pub portal_bridge: PortalBridgeState,
    pub hotkeys: crate::hotkeys::GlobalHotkeyEngine,
    pub xx_hotkey: crate::xx_hotkey::XxHotkeyState,
    pub session_lock: SessionLockRuntime,
    pub ime: ImeState,
    pub virtual_keyboards: VirtualKeyboardRegistry,
    pub virtual_pointers: crate::virtual_pointer::VirtualPointerRegistry,
    suppress_dpms_broadcast: bool,
    pending_wake_key_swallow: bool,
    pending_suspend_request: bool,
    last_broadcast_lock_state: (bool, bool),
    last_broadcast_dpms: HashMap<String, bool>,
    pub xwayland_shell_state: XWaylandShellState,
    pub xwayland_keyboard_grab_state: XWaylandKeyboardGrabState,
    pub xwm: Option<X11Wm>,
    pub xwayland_display: Option<String>,
    pub xwayland_client: Option<Client>,
    pub xwayland_loop_handle: Option<LoopHandle<'static, Self>>,
    pub xwayland_needs_restart: bool,
    pub xwayland_scale_mode: XWaylandScaleMode,
    pub(crate) last_xwayland_scale_mode: Option<XWaylandScaleMode>,
    pub(crate) xwayland_output_space: XWaylandOutputSpace,
    pub(crate) last_xwayland_xft_dpi: Option<i32>,
    pub(crate) xwayland_selection_bridge: XWaylandSelectionBridge,
    #[cfg(test)]
    pub(crate) test_record_xwm_readvertisements: bool,
    #[cfg(test)]
    pub(crate) test_xwm_selection_readvertisements: Vec<(SelectionTarget, Vec<String>)>,
    pub popups: PopupManager,
    pub seat: Seat<Self>,
    pub keyboard: KeyboardHandle<Self>,
    pub pointer: PointerHandle<Self>,
    pub touch: TouchHandle<Self>,
    pub pointer_gestures_state: PointerGesturesState,
    pub tablet_manager_state: TabletManagerState,
    pub active_touch_points: HashMap<TouchSlot, FocusTarget>,
    active_touch_origins: HashMap<TouchSlot, Point<f64, Logical>>,
    active_touch_locations: HashMap<TouchSlot, Point<f64, Logical>>,
    touch_unframed_slots: HashSet<TouchSlot>,
    lock_touch_frame_pending: bool,
    pub active_gesture_owner: Option<ActiveGestureOwner>,
    tablet_seat_clients: HashMap<ClientId, usize>,
    tablet_fallback_tip_down: bool,
    tablet_fallback_buttons: HashSet<u32>,
    active_tablet_tools: Vec<TabletToolDescriptor>,
    tablet_tool_nonzero_pressure: HashSet<TabletToolDescriptor>,
    pub cursor_status: CursorImageStatus,
    pub dnd_active: bool,
    pub dnd_icon: Option<DndIcon>,
    pub windows: HashMap<WindowId, ManagedWindow>,
    pub surface_to_window: HashMap<ObjectId, WindowId>,
    pub x11_to_window: HashMap<u32, WindowId>,
    pub override_redirect_windows: Vec<X11Surface>,
    pub pointer_location: Point<f64, Logical>,
    pub(crate) auto_centered_pointer: Option<Point<f64, Logical>>,
    pub(crate) last_pointer_surface_local: Option<Point<f64, Logical>>,
    pub start_time: Instant,
    pub should_quit: bool,
    pub needs_redraw: bool,
    inactive_sync_commit: bool,
    pub pending_vt_switch: Option<i32>,
    pub track_renderer_buffers: bool,
    next_client_buffer_id: u64,
    buffer_ids: HashMap<ObjectId, ClientBufferId>,
    evicted_client_buffers: Vec<ClientBufferId>,
    evicted_foreign_copy_windows: Vec<u64>,
    pub terminal_cmd: String,
    overview_pan_drag: bool,
    pub(crate) overview_stash_hovered: bool,
    pub(crate) overview_launch_button_hovered: Option<kylver_ssd::OverviewLaunchFailureAction>,
    pub(crate) overview_a11y: overview_a11y::OverviewA11yBridge,
    active_swipe: Option<ActiveSwipeGesture>,
    tab_badge_cache: HashMap<(kylver_core::WorkspaceKey, WindowId), (usize, usize)>,
    pub(crate) settings_socket_override: Option<PathBuf>,
    #[cfg(test)]
    pub(crate) settings_bin_override: Option<String>,
    #[cfg(test)]
    pub(crate) spawned_commands: Vec<(String, Vec<String>)>,
}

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
