// SPDX-License-Identifier: MIT

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    time::Instant,
};

use kylver_core::{
    Action, CompositorState as CoreState, OutputId, OutputInsets, Size, SpringConfig,
    SpringReconciler,
};
use kylver_luau::{
    DecorationPluginRegistry, KeybindOverrides, LayoutPluginRegistry, PluginWatcher,
    WorkflowRegistry, WorkspaceLayoutConfig,
};
use kylver_protocol::{
    ipc::{OutputModeSummary, OutputSummary},
    wayland::server::{
        kylver_rune_surface_manager_v1::KylverRuneSurfaceManagerV1,
        kylver_shell_manager_v1::KylverShellManagerV1,
    },
};
use kylver_ssd::SsdEngine;
use kylver_tokens::{InputConfigStore, KeyboardConfig, ThemeSnapshot, ThemeStore, WindowRuleStore};
use smithay::{
    input::{
        Seat, SeatState,
        keyboard::{KeyboardHandle, LedState, XkbConfig},
        pointer::{CursorImageStatus, PointerHandle},
        touch::TouchHandle,
    },
    reexports::{
        wayland_protocols_wlr::{
            gamma_control::v1::server::zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1,
            output_management::v1::server::zwlr_output_manager_v1::ZwlrOutputManagerV1,
            screencopy::v1::server::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
        },
        wayland_server::{DisplayHandle, Resource, backend::ClientId, protocol::wl_shm},
    },
    utils::{Logical, Point, Serial},
    wayland::{
        compositor::CompositorState,
        content_type::ContentTypeState,
        cursor_shape::CursorShapeManagerState,
        dmabuf::DmabufState,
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
};
use tracing::warn;

use crate::{
    alpha_modifier::AlphaModifierState,
    background_effect::BackgroundEffectState,
    capture::CaptureManager,
    color_management::ColorManagementState,
    data_control::ClipboardPersistenceStore,
    ext_workspace::ExtWorkspaceState,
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
    presentation::{CLOCK_MONOTONIC_ID, TearingControlState},
    rune_surface::RuneSurfaceState,
    security_context::{SecurityContextRegistry, can_view_privileged_desktop},
    session_lock::SessionLockRuntime,
    session_management::SessionManagementState,
    shell_protocol::ShellProtocolState,
    shell_supervisor::{ShellOwnershipMode, SupervisorStatus},
    stash::{OverviewConfig, StashConfig, StashSuspendManager, WorkspaceConfig},
    theme_watch::ThemeWatcher,
    toplevel_drag::ToplevelDragState,
    toplevel_icon::ToplevelIconState,
    toplevel_tag::ToplevelTagState,
    virtual_keyboard::VirtualKeyboardRegistry,
    wlr_foreign_toplevel::WlrForeignToplevelState,
    xdg_foreign::KylverXdgForeignState,
    xkb_state::XkbRuntimeState,
    xwayland::{XWaylandOutputSpace, XWaylandScaleMode, XWaylandSelectionBridge},
};

use super::{
    BackendStartup, KylverState, MAX_RECENT_INPUT_SERIALS, StartupPaths, SystemBellPlayer,
    XdgOutputManager, build_input_watcher, client_is_sandboxed,
};

// Keep the public state flat for disjoint borrows. Declare each startup bundle once and
// move its fields by name, without maintaining a second list of assignments. Every state
// field must come from exactly one bundle or be explicitly listed as a default.
macro_rules! state_parts {
    (
        $(bundle $part:ident: $bundle:ident { $($field:ident: $ty:ty,)+ })+
        defaults { $($empty:ident,)+ }
        test_defaults { $($test:ident,)+ }
    ) => {
        $(struct $bundle { $($field: $ty,)+ })+
        struct StateParts { $($part: $bundle,)+ }

        impl From<StateParts> for KylverState {
            fn from(parts: StateParts) -> Self {
                Self {
                    $($($field: parts.$part.$field,)+)+
                    $($empty: Default::default(),)+
                    $(#[cfg(test)] $test: Default::default(),)+
                }
            }
        }
    };
}

state_parts! {
    bundle plugins: PluginBundle {
        layout_registry: LayoutPluginRegistry,
        workflow_registry: WorkflowRegistry,
        decoration_registry: DecorationPluginRegistry,
        ssd_engine: SsdEngine,
        plugin_watcher: Option<PluginWatcher>,
        keybinds_watcher: Option<ThemeWatcher>,
        theme_watcher: Option<ThemeWatcher>,
        workspace_layouts_path: Option<PathBuf>,
        layouts_config_watcher: Option<ThemeWatcher>,
    }
    bundle globals: ProtocolGlobals {
        compositor_state: CompositorState,
        xdg_shell_state: XdgShellState,
        xdg_decoration_state: XdgDecorationState,
        xdg_dialog_state: XdgDialogState,
        xdg_foreign_state: KylverXdgForeignState,
        xdg_system_bell_state: XdgSystemBellState,
        toplevel_drag: ToplevelDragState,
        toplevel_icon: ToplevelIconState,
        toplevel_tag: ToplevelTagState,
        session_management: SessionManagementState,
        foreign_toplevel_list: ForeignToplevelListState,
        shm_state: ShmState,
        dmabuf_state: DmabufState,
        output_manager_state: OutputManagerState,
        xdg_output_manager: XdgOutputManager,
        data_device_state: DataDeviceState,
        primary_selection_state: PrimarySelectionState,
        ext_data_control_state: ExtDataControlState,
        wlr_data_control_state: WlrDataControlState,
        viewporter_state: ViewporterState,
        single_pixel_buffer_state: SinglePixelBufferState,
        fractional_scale_state: FractionalScaleManagerState,
        xdg_activation_state: XdgActivationState,
        security_context_state: SecurityContextState,
        cursor_shape_state: CursorShapeManagerState,
        relative_pointer_state: RelativePointerManagerState,
        pointer_constraints_state: PointerConstraintsState,
        pointer_gestures_state: PointerGesturesState,
        tablet_manager_state: TabletManagerState,
        idle_inhibit_state: IdleInhibitManagerState,
        keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState,
        presentation_state: PresentationState,
        tearing_control_state: TearingControlState,
        frame_pacing: FramePacingState,
        alpha_modifier: AlphaModifierState,
        background_effect: BackgroundEffectState,
        content_type_state: ContentTypeState,
        ime: ImeState,
        xwayland_shell_state: XWaylandShellState,
        xwayland_keyboard_grab_state: XWaylandKeyboardGrabState,
    }
    bundle seat: SeatBundle {
        seat_state: SeatState<KylverState>,
        seat: Seat<KylverState>,
        keyboard: KeyboardHandle<KylverState>,
        pointer: PointerHandle<KylverState>,
        touch: TouchHandle<KylverState>,
        xkb_runtime: XkbRuntimeState,
        last_applied_keyboard: KeyboardConfig,
        led_state: LedState,
        input_store: InputConfigStore,
        input_watcher: Option<ThemeWatcher>,
        last_applied_cursor: (String, u32),
        release_chord: super::input_inhibit::ConfiguredReleaseChord,
    }
    bundle session: SessionBundle {
        display_handle: DisplayHandle,
        socket_name: String,
        track_renderer_buffers: bool,
        core: CoreState,
        outputs: OutputRegistry,
        theme_store: ThemeStore,
        stash: StashSuspendManager,
        frame_scheduling: FrameSchedulingConfig,
        shell_config_watcher: Option<ThemeWatcher>,
        settings_socket_override: Option<PathBuf>,
    }
    bundle runtime: RuntimeBundle {
        reconciler: SpringReconciler,
        output_management: OutputManagementState,
        xwayland_output_space: XWaylandOutputSpace,
        pointer_location: Point<f64, Logical>,
        auto_centered_pointer: Option<Point<f64, Logical>>,
        terminal_cmd: String,
        start_time: Instant,
        last_tick: Instant,
        last_plugin_poll: Instant,
        decorations_dirty: bool,
        moving_drag_windows: std::collections::HashSet<kylver_core::WindowId>,
        preferred_scale_sync_pending: bool,
        state_revision: u64,
        structural_revision: u64,
        last_output_refresh_mhz: i32,
        needs_redraw: bool,
        next_client_buffer_id: u64,
    }
    bundle services: DesktopServices {
        shell: ShellProtocolState,
        layer_shell: LayerShellRuntime,
        shell_ownership_mode: ShellOwnershipMode,
        base_shell_ownership: ShellOwnershipMode,
        shell_disable_reason: Option<kylver_tokens::ShellDisableReason>,
        pending_shell_ownership_mode: Option<ShellOwnershipMode>,
        locker_command_config: kylver_tokens::LockerCommandConfig,
        shell_supervisor_status: SupervisorStatus,
        rune_surfaces: RuneSurfaceState,
        capture: CaptureManager,
        image_capture: ImageCopyCaptureManager,
        perf: PerfMonitor,
        perf_telemetry_enabled: bool,
        system_bell_mode: kylver_tokens::SystemBellMode,
        system_bell_player: SystemBellPlayer,
        monitor_store: MonitorConfigStore,
        hdr_store: HdrConfigStore,
        hdr_watcher: Option<ThemeWatcher>,
        rules_store: WindowRuleStore,
        rules_watcher: Option<ThemeWatcher>,
        sync_opacity_cache: super::transparency::ActiveSyncOpacityCache,
        gamma_control: GammaControlState,
        color_management: ColorManagementState,
        color_arbiter: ColorControlArbiter,
        night_light: NightLightManager,
        foreign_toplevels: ForeignToplevelRegistry,
        ext_workspace: ExtWorkspaceState,
        wlr_foreign_toplevel: WlrForeignToplevelState,
        clipboard_persistence: ClipboardPersistenceStore,
        recent_input_serials: VecDeque<(Serial, ClientId, Instant)>,
        security_context_registry: SecurityContextRegistry,
        presentation_clock_id: u32,
        idle_tracker: IdleTracker,
        portal_bridge: PortalBridgeState,
        session_lock: SessionLockRuntime,
        virtual_keyboards: VirtualKeyboardRegistry,
        virtual_pointers: crate::virtual_pointer::VirtualPointerRegistry,
        xwayland_scale_mode: XWaylandScaleMode,
        last_xwayland_scale_mode: Option<XWaylandScaleMode>,
        xwayland_selection_bridge: XWaylandSelectionBridge,
        cursor_status: CursorImageStatus,
    }
    defaults {
        max_outcome_strength, metadata_revision, overview_shortcuts_cache, input_store_explicit, device_summaries, gpu_summaries, pending_device_reconfig,
        cursor_generation, device_scroll_factors, device_mapped_outputs,
        shell_restart_count, xwayland_restart_count, pending_shell_restart, shell_restart_phase,
        last_night_light_snapshot_push, headless_mode, suppress_activation_env, default_top_inset,
        modifiers, nested_alt_mod, keyboard_locks, pending_led_state, active_key_repeat,
        suppressed_keys, suppressed_pointer_buttons, suppressed_tablet_buttons,
        suppressed_tablet_tip, shortcuts_inhibit, hotkeys, xx_hotkey,
        modal_windows, headless_modal_parents, xdg_dialog_surfaces, pending_toplevel_placement, unmapped_wayland_toplevels,
        window_placement_sources, window_placement_rule_ids, window_placement_centered, suppress_placement_override,
        pending_compositor_resize_serial, suppress_compositor_resize_serial_for,
        suppress_initial_configure_for,
        pending_resize_anchors, focus_epoch, last_visual_bell, last_audible_bell, system_bell_count, system_bell_sound_count, pending_bell_event,
        bell_last_ring_by_client, bell_last_unattributed_ring,
        dmabuf_global, default_dmabuf_feedback, default_dmabuf_fourccs,
        render_sampleable_formats, allowed_secondary_scanout_formats, dmabuf_formats_gen,
        capture_dmabuf_formats, capture_dmabuf_dev_t, drm_syncobj_state,
        pending_syncobj_sources, app_catalog_cache, pending_ghost_launches, pending_ghost_shell_requests,
        unrouted_new_windows, wayland_window_pidfds, recent_overview_close_requests,
        pending_stash_resumes,
        suppress_focus_effects,
        clipboard_owner_client, clipboard_owner_source, primary_selection_owner_client,
        primary_selection_owner_source, pending_selection_owner_client,
        pending_security_contexts, last_output_vblanks, presentation_evidence, suppress_dpms_broadcast,
        pending_wake_key_swallow, pending_suspend_request, last_broadcast_lock_state, last_broadcast_dpms,
        xwm, xwayland_display, xwayland_client, xwayland_loop_handle,
        xwayland_needs_restart, last_xwayland_xft_dpi, popups,
        active_touch_points, active_touch_origins, active_touch_locations,
        touch_unframed_slots, lock_touch_frame_pending, active_gesture_owner,
        tablet_seat_clients, tablet_fallback_tip_down, tablet_fallback_buttons,
        active_tablet_tools, tablet_tool_nonzero_pressure, dnd_active, dnd_icon,
        windows, surface_to_window, x11_to_window, override_redirect_windows,
        last_pointer_surface_local, should_quit, inactive_sync_commit, pending_vt_switch,
        buffer_ids, evicted_client_buffers, evicted_foreign_copy_windows, overview_pan_drag, overview_stash_hovered, overview_launch_button_hovered, overview_a11y, active_swipe, tab_badge_cache,
        pending_display_confirmations, hdr_capability_resolver, last_force_hdr_capable,
        pending_hdr_revert_events, pending_hdr_popover_commands,
        hdr_state_dirty_for_popover, active_hdr_popover_target, hdr_popover_close_emitted,
        simulated_nested_hdr,
    }
    test_defaults {
        decoration_sync_count, tab_badge_refresh_count, overview_shortcut_resolve_count, test_unsignaled_sync_windows,
        test_record_xwm_readvertisements, test_xwm_selection_readvertisements,
        settings_bin_override, spawned_commands,
    }
}

fn init_single_file_watcher(path: PathBuf, label: &str) -> Option<ThemeWatcher> {
    match ThemeWatcher::new(vec![path], Vec::new()) {
        Ok(watcher) => Some(watcher),
        Err(err) => {
            warn!(error = %err, "failed to initialize {label} hot-reload watcher");
            None
        }
    }
}

fn init_theme_watcher(theme_store: &ThemeStore) -> Option<ThemeWatcher> {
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
    if theme_files.is_empty() && theme_store.themes_dirs().is_empty() {
        return None;
    }
    match ThemeWatcher::new(theme_files, theme_store.themes_dirs().to_vec()) {
        Ok(watcher) => Some(watcher),
        Err(err) => {
            warn!(error = %err, "failed to initialize theme.toml hot-reload watcher");
            None
        }
    }
}

fn init_plugin_bundle(
    startup: &StartupPaths<'_>,
    theme_store: &ThemeStore,
    initial_theme: &ThemeSnapshot,
) -> PluginBundle {
    let theme_watcher = init_theme_watcher(theme_store);
    let layout_roots = LayoutPluginRegistry::default_roots(startup.layouts_dir);
    let layout_registry = LayoutPluginRegistry::discover(layout_roots, startup.active_layout);

    let keybinds_path = startup
        .keybinds_path
        .clone()
        .or_else(KeybindOverrides::default_path);
    let workflow_roots = WorkflowRegistry::default_roots(startup.workflows_dir);
    let workflow_registry =
        WorkflowRegistry::discover_with_keybinds_path(workflow_roots, keybinds_path.clone());
    let keybinds_watcher =
        keybinds_path.and_then(|path| init_single_file_watcher(path, "keybinds.toml"));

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
    let workspace_layouts_path = theme_store
        .user_path()
        .and_then(Path::parent)
        .map(|dir| dir.join("layouts.toml"));
    let layouts_config_watcher = workspace_layouts_path
        .clone()
        .and_then(|path| init_single_file_watcher(path, "layouts.toml"));

    PluginBundle {
        layout_registry,
        workflow_registry,
        decoration_registry,
        ssd_engine,
        plugin_watcher,
        keybinds_watcher,
        theme_watcher,
        workspace_layouts_path,
        layouts_config_watcher,
    }
}

fn init_protocol_globals(display_handle: &DisplayHandle) -> ProtocolGlobals {
    let primary_selection_state = PrimarySelectionState::new::<KylverState>(display_handle);
    let ext_data_control_state = ExtDataControlState::new::<KylverState, _>(
        display_handle,
        Some(&primary_selection_state),
        |client| !client_is_sandboxed(client),
    );
    let wlr_data_control_state = WlrDataControlState::new::<KylverState, _>(
        display_handle,
        Some(&primary_selection_state),
        |client| !client_is_sandboxed(client),
    );
    crate::idle::register_idle_notify_global(display_handle);
    crate::session_lock::register_session_lock_global(display_handle);
    crate::layer_shell::register_layer_shell_global(display_handle);
    let _ = display_handle.create_global::<KylverState, KylverShellManagerV1, ()>(
        KylverShellManagerV1::interface().version,
        (),
    );
    let _ = display_handle.create_global::<KylverState, KylverRuneSurfaceManagerV1, ()>(2, ());
    crate::portal_bridge::register_portal_bridge_global(display_handle);
    crate::xx_hotkey::register_xx_hotkey_global(display_handle);
    let _ = display_handle.create_global::<KylverState, ZwlrScreencopyManagerV1, ()>(3, ());
    crate::image_capture::register_image_capture_globals(display_handle);
    crate::pointer_warp::register_pointer_warp_global(display_handle);
    let _ = display_handle.create_global::<KylverState, ZwlrOutputManagerV1, ()>(4, ());
    let _ = display_handle.create_global::<KylverState, ZwlrGammaControlManagerV1, ()>(1, ());
    crate::ext_workspace::register_ext_workspace_global(display_handle);
    crate::wlr_foreign_toplevel::register_wlr_foreign_toplevel_global(display_handle);
    crate::color_management::register_color_management_globals(display_handle);

    ProtocolGlobals {
        compositor_state: CompositorState::new_v6::<KylverState>(display_handle),
        xdg_shell_state: XdgShellState::new::<KylverState>(display_handle),
        xdg_decoration_state: XdgDecorationState::new::<KylverState>(display_handle),
        xdg_dialog_state: XdgDialogState::new::<KylverState>(display_handle),
        xdg_foreign_state: KylverXdgForeignState::new(display_handle),
        xdg_system_bell_state: XdgSystemBellState::new::<KylverState>(display_handle),
        toplevel_drag: ToplevelDragState::new(display_handle),
        toplevel_icon: ToplevelIconState::new(display_handle),
        toplevel_tag: ToplevelTagState::new(display_handle),
        session_management: {
            #[cfg(test)]
            let store_dir = None;
            #[cfg(not(test))]
            let store_dir = crate::session_management::default_session_store_dir();
            SessionManagementState::new(display_handle, store_dir)
        },
        foreign_toplevel_list: ForeignToplevelListState::new_with_filter::<KylverState>(
            display_handle,
            |client| !client_is_sandboxed(client),
        ),
        shm_state: ShmState::new::<KylverState>(
            display_handle,
            vec![wl_shm::Format::Abgr8888, wl_shm::Format::Xbgr8888],
        ),
        dmabuf_state: DmabufState::new(),
        output_manager_state: OutputManagerState::new(),
        xdg_output_manager: XdgOutputManager::new(display_handle),
        data_device_state: DataDeviceState::new::<KylverState>(display_handle),
        primary_selection_state,
        ext_data_control_state,
        wlr_data_control_state,
        viewporter_state: ViewporterState::new::<KylverState>(display_handle),
        single_pixel_buffer_state: SinglePixelBufferState::new::<KylverState>(display_handle),
        fractional_scale_state: FractionalScaleManagerState::new::<KylverState>(display_handle),
        xdg_activation_state: XdgActivationState::new::<KylverState>(display_handle),
        security_context_state: SecurityContextState::new::<KylverState, _>(
            display_handle,
            can_view_privileged_desktop,
        ),
        cursor_shape_state: CursorShapeManagerState::new::<KylverState>(display_handle),
        relative_pointer_state: RelativePointerManagerState::new::<KylverState>(display_handle),
        pointer_constraints_state: PointerConstraintsState::new::<KylverState>(display_handle),
        pointer_gestures_state: PointerGesturesState::new::<KylverState>(display_handle),
        tablet_manager_state: TabletManagerState::new::<KylverState>(display_handle),
        idle_inhibit_state: IdleInhibitManagerState::new::<KylverState>(display_handle),
        keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState::new::<KylverState>(
            display_handle,
        ),
        presentation_state: PresentationState::new::<KylverState>(
            display_handle,
            CLOCK_MONOTONIC_ID,
        ),
        tearing_control_state: TearingControlState::new::<KylverState>(display_handle),
        frame_pacing: FramePacingState::new(display_handle),
        alpha_modifier: AlphaModifierState::new(display_handle),
        background_effect: BackgroundEffectState::new(display_handle),
        content_type_state: ContentTypeState::new::<KylverState>(display_handle),
        ime: ImeState::new_with_globals(display_handle),
        xwayland_shell_state: XWaylandShellState::new::<KylverState>(display_handle),
        xwayland_keyboard_grab_state: XWaylandKeyboardGrabState::new::<KylverState>(display_handle),
    }
}

fn add_startup_keyboard(
    seat: &mut Seat<KylverState>,
    initial_kb_cfg: KeyboardConfig,
) -> anyhow::Result<(KeyboardHandle<KylverState>, KeyboardConfig)> {
    let options = (!initial_kb_cfg.options.is_empty()).then(|| initial_kb_cfg.options.clone());
    let xkb_config = XkbConfig {
        rules: &initial_kb_cfg.rules,
        model: &initial_kb_cfg.model,
        layout: &initial_kb_cfg.layout,
        variant: &initial_kb_cfg.variant,
        options,
    };
    match seat.add_keyboard(
        xkb_config,
        initial_kb_cfg.repeat_delay,
        initial_kb_cfg.repeat_rate,
    ) {
        Ok(kbd) => Ok((kbd, initial_kb_cfg)),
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
            Ok((kbd, fallback_kb))
        }
    }
}

fn init_seat_bundle(display_handle: &DisplayHandle) -> anyhow::Result<SeatBundle> {
    #[cfg(test)]
    let input_store = InputConfigStore::in_memory(kylver_tokens::InputConfig::default());
    #[cfg(not(test))]
    let input_store = InputConfigStore::load_default();
    let input_watcher = build_input_watcher(&input_store);
    let initial_input_snapshot = input_store.snapshot();
    let initial_input_cfg = &initial_input_snapshot.config;
    let initial_kb_cfg = initial_input_cfg.keyboard.clone().normalized();
    let (raw_cursor_theme, cursor_size) =
        crate::cursor_theme::effective_cursor_config(&initial_input_cfg.cursor);
    let initial_cursor = (
        crate::xwayland::sanitize_cursor_theme(&raw_cursor_theme).to_owned(),
        cursor_size,
    );

    let mut seat_state = SeatState::new();
    let mut seat = seat_state.new_wl_seat(display_handle, "seat-0");
    let (keyboard, effective_kb_cfg) = add_startup_keyboard(&mut seat, initial_kb_cfg)?;
    let xkb_runtime = XkbRuntimeState::from_keyboard_handle(&keyboard, effective_kb_cfg);
    let last_applied_keyboard = xkb_runtime.config().clone();
    let initial_led_state = keyboard.led_state();
    let pointer = seat.add_pointer();
    let touch = seat.add_touch();

    Ok(SeatBundle {
        seat_state,
        seat,
        keyboard,
        pointer,
        touch,
        xkb_runtime,
        last_applied_keyboard,
        led_state: initial_led_state,
        input_store,
        input_watcher,
        last_applied_cursor: initial_cursor,
        release_chord: super::input_inhibit::ConfiguredReleaseChord::from_snapshot(
            &initial_input_snapshot,
        ),
    })
}

fn build_initial_output_summary(initial_size: Size) -> OutputSummary {
    let initial_w = u32::try_from(initial_size.width.max(1)).unwrap_or(1);
    let initial_h = u32::try_from(initial_size.height.max(1)).unwrap_or(1);
    OutputSummary {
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
        available_modes: vec![OutputModeSummary {
            width: initial_w,
            height: initial_h,
            refresh_mhz: 60_000,
        }],
        ..OutputSummary::default()
    }
}

fn load_persisted_workspace_layouts(
    core: &mut CoreState,
    path: Option<&Path>,
    active_layout: Option<&str>,
) {
    let Some(path) = path else {
        return;
    };
    match WorkspaceLayoutConfig::load_from_path(path) {
        Ok(cfg) => {
            if !cfg.disabled.is_empty() {
                let _ = kylver_core::reduce(core, Action::SetDisabledLayouts(cfg.disabled.clone()));
            }
            let mut restored = cfg.resolve_against(core.available_layouts());
            if active_layout.is_some() {
                restored.remove(&1);
            }
            if !restored.is_empty() {
                let _ = kylver_core::reduce(core, Action::SetWorkspaceLayouts(restored));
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

fn init_outputs_and_core(
    backend: &BackendStartup,
    active_layout: Option<&str>,
    initial_theme: &ThemeSnapshot,
    plugins: &PluginBundle,
) -> (OutputRegistry, OutputId, CoreState) {
    let mut outputs = OutputRegistry::new();
    let primary_id = outputs.register_output(
        &backend.display_handle,
        build_initial_output_summary(backend.initial_size),
    );
    let mut core = CoreState::new(backend.initial_size);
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
    let _ = kylver_core::reduce(
        &mut core,
        Action::SetAvailableLayouts {
            layouts: plugins.layout_registry.ordered_layout_ids(),
            default_layout: plugins.layout_registry.active_id().to_owned(),
        },
    );
    load_persisted_workspace_layouts(
        &mut core,
        plugins.workspace_layouts_path.as_deref(),
        active_layout,
    );
    #[cfg(test)]
    let (overview_cfg, workspace_cfg) = (OverviewConfig::default(), WorkspaceConfig::default());
    #[cfg(not(test))]
    let (overview_cfg, workspace_cfg) = (
        OverviewConfig::load_default(),
        WorkspaceConfig::load_default(),
    );
    core.set_overview_config(overview_cfg.cell_size, overview_cfg.max_ghost_cards);
    core.set_overview_show_top_chrome(overview_cfg.show_top_chrome);
    let _ = core.set_workspace_count(workspace_cfg.workspace_count);
    let _ = kylver_core::reduce(
        &mut core,
        Action::SetWorkspaceSwitching(workspace_cfg.workspace_switching),
    );
    (outputs, primary_id, core)
}

fn init_shell_config_and_stash() -> (
    StashSuspendManager,
    FrameSchedulingConfig,
    Option<ThemeWatcher>,
) {
    #[cfg(test)]
    {
        (
            StashSuspendManager::offline(StashConfig::default()),
            FrameSchedulingConfig::default(),
            None,
        )
    }
    #[cfg(not(test))]
    {
        let stash = StashSuspendManager::with_systemd(StashConfig::load_default());
        let frame_scheduling = FrameSchedulingConfig::load_default();
        let watch_files = FrameSchedulingConfig::user_watch_paths();
        let watcher = if watch_files.is_empty() {
            None
        } else {
            match ThemeWatcher::new(watch_files, Vec::new()) {
                Ok(w) => Some(w),
                Err(err) => {
                    warn!(
                        error = %err,
                        "failed to start shell.toml/kylver.toml hot-reload watcher"
                    );
                    None
                }
            }
        };
        (stash, frame_scheduling, watcher)
    }
}

fn init_runtime(
    outputs: &OutputRegistry,
    primary_id: OutputId,
    initial_theme: &ThemeSnapshot,
    pointer: &PointerHandle<KylverState>,
) -> RuntimeBundle {
    let spring_config = SpringConfig {
        workspace_slide_gap: initial_theme.tokens.motion.workspace_slide_gap,
        ..SpringConfig::default()
    };
    let initial_pointer = outputs.get(primary_id).map_or_else(
        || (0.0, 0.0).into(),
        |out| KylverState::output_center(out.logical_rect),
    );
    pointer.set_location(initial_pointer);
    let reconciler = SpringReconciler::new(spring_config);
    let output_management = OutputManagementState::from_registry(outputs);
    let xwayland_output_space = XWaylandOutputSpace::from_registry(outputs);
    #[cfg(test)]
    let terminal_cmd = kylver_core::detect_terminal_spec();
    #[cfg(not(test))]
    let terminal_cmd = crate::stash::TerminalConfig::load_default().resolve_spec();
    let start_time = Instant::now();
    RuntimeBundle {
        reconciler,
        output_management,
        xwayland_output_space,
        pointer_location: initial_pointer,
        auto_centered_pointer: Some(initial_pointer),
        terminal_cmd,
        start_time,
        last_tick: start_time,
        last_plugin_poll: start_time,
        decorations_dirty: true,
        moving_drag_windows: std::collections::HashSet::new(),
        preferred_scale_sync_pending: false,
        state_revision: 1,
        structural_revision: 1,
        last_output_refresh_mhz: 60_000,
        needs_redraw: true,
        next_client_buffer_id: 1,
    }
}

fn init_rules_store_and_watcher() -> (WindowRuleStore, Option<ThemeWatcher>) {
    #[cfg(test)]
    {
        (WindowRuleStore::in_memory(Vec::new()), None)
    }
    #[cfg(not(test))]
    {
        let store = WindowRuleStore::load_default();
        for err in store.last_errors() {
            warn!(
                path = %err.path.display(),
                error = %err.message,
                "failed to load window rule"
            );
        }
        let watch_dirs = store
            .user_dir()
            .map(|d| vec![d.to_path_buf()])
            .unwrap_or_default();
        let watcher = if watch_dirs.is_empty() {
            None
        } else {
            match ThemeWatcher::new(Vec::new(), watch_dirs) {
                Ok(w) => Some(w),
                Err(err) => {
                    warn!(error = %err, "failed to initialize rules/*.toml hot-reload watcher");
                    None
                }
            }
        };
        (store, watcher)
    }
}

fn init_system_bell_settings() -> (kylver_tokens::SystemBellMode, SystemBellPlayer) {
    #[cfg(test)]
    {
        (
            kylver_tokens::SystemBellMode::default(),
            SystemBellPlayer::disabled(),
        )
    }
    #[cfg(not(test))]
    {
        (
            crate::stash::SystemBellConfig::load_default().system_bell_mode,
            SystemBellPlayer::system(),
        )
    }
}

fn init_desktop_services(display_handle: &DisplayHandle) -> DesktopServices {
    #[cfg(test)]
    let (hdr_store, hdr_watcher) = (HdrConfigStore::in_memory(), None);
    #[cfg(not(test))]
    let (hdr_store, hdr_watcher) = {
        let store = HdrConfigStore::load_default();
        let watcher = store
            .path()
            .map(Path::to_path_buf)
            .and_then(|path| init_single_file_watcher(path, "hdr.toml"));
        (store, watcher)
    };
    let (rules_store, rules_watcher) = init_rules_store_and_watcher();
    #[cfg(test)]
    let sync_opacity_cache = super::transparency::ActiveSyncOpacityCache::default();
    #[cfg(not(test))]
    let sync_opacity_cache = super::transparency::ActiveSyncOpacityCache::load_default();
    let (system_bell_mode, system_bell_player) = init_system_bell_settings();
    DesktopServices {
        shell: ShellProtocolState::new(),
        layer_shell: LayerShellRuntime::new(),
        shell_ownership_mode: ShellOwnershipMode::Disabled,
        base_shell_ownership: ShellOwnershipMode::Disabled,
        shell_disable_reason: None,
        pending_shell_ownership_mode: None,
        locker_command_config: kylver_tokens::LockerCommandConfig::BuiltinShell,
        shell_supervisor_status: SupervisorStatus::Disabled,
        rune_surfaces: RuneSurfaceState::new(),
        capture: CaptureManager::new(),
        image_capture: ImageCopyCaptureManager::new(),
        perf: PerfMonitor::new(),
        perf_telemetry_enabled: crate::stash::PerfTelemetryConfig::load_default().enabled,
        system_bell_mode,
        system_bell_player,
        monitor_store: MonitorConfigStore::load_default(),
        hdr_store,
        hdr_watcher,
        rules_store,
        rules_watcher,
        sync_opacity_cache,
        gamma_control: GammaControlState::new(),
        color_management: ColorManagementState::new(),
        color_arbiter: ColorControlArbiter,
        night_light: NightLightManager::load_default(),
        foreign_toplevels: ForeignToplevelRegistry::new(),
        ext_workspace: ExtWorkspaceState::new(),
        wlr_foreign_toplevel: WlrForeignToplevelState::new(),
        clipboard_persistence: ClipboardPersistenceStore::new(),
        recent_input_serials: VecDeque::with_capacity(MAX_RECENT_INPUT_SERIALS),
        security_context_registry: SecurityContextRegistry::new(),
        presentation_clock_id: CLOCK_MONOTONIC_ID,
        idle_tracker: IdleTracker::new(),
        portal_bridge: PortalBridgeState::new(),
        session_lock: SessionLockRuntime::new(),
        virtual_keyboards: VirtualKeyboardRegistry::new(),
        virtual_pointers: crate::virtual_pointer::VirtualPointerRegistry::with_global(
            display_handle,
        ),
        xwayland_scale_mode: XWaylandScaleMode::default(),
        last_xwayland_scale_mode: Some(XWaylandScaleMode::default()),
        xwayland_selection_bridge: XWaylandSelectionBridge::new(),
        cursor_status: CursorImageStatus::default_named(),
    }
}

pub(super) fn build_kylver_state(
    backend: BackendStartup,
    theme_store: ThemeStore,
    paths: StartupPaths<'_>,
) -> anyhow::Result<KylverState> {
    let initial_theme = theme_store.snapshot();
    let plugins = init_plugin_bundle(&paths, &theme_store, &initial_theme);
    let globals = init_protocol_globals(&backend.display_handle);
    let seat = init_seat_bundle(&backend.display_handle)?;
    let (outputs, primary_id, core) =
        init_outputs_and_core(&backend, paths.active_layout, &initial_theme, &plugins);
    let (stash, frame_scheduling, shell_config_watcher) = init_shell_config_and_stash();
    let runtime = init_runtime(&outputs, primary_id, &initial_theme, &seat.pointer);
    let services = init_desktop_services(&backend.display_handle);

    Ok(StateParts {
        plugins,
        globals,
        seat,
        session: SessionBundle {
            display_handle: backend.display_handle,
            socket_name: backend.socket_name,
            track_renderer_buffers: backend.track_renderer_buffers,
            core,
            outputs,
            theme_store,
            stash,
            frame_scheduling,
            shell_config_watcher,
            settings_socket_override: paths.settings_socket_path,
        },
        runtime,
        services,
    }
    .into())
}
