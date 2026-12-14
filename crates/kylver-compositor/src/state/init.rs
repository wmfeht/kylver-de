//! Startup initialization helpers decomposing [`KylverState::new_with_config_paths`] into
//! cohesive protocol, seat, plugin/watcher, and output/core setup stages.

use std::{
    collections::{HashMap, HashSet, VecDeque},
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
    ipc::{KeyboardLockState, OutputModeSummary, OutputSummary},
    wayland::server::{
        kylver_rune_surface_manager_v1::KylverRuneSurfaceManagerV1,
        kylver_shell_manager_v1::KylverShellManagerV1,
    },
};
use kylver_ssd::SsdEngine;
use kylver_tokens::{InputConfigStore, KeyboardConfig, ThemeSnapshot, ThemeStore};
use smithay::{
    desktop::PopupManager,
    input::{
        Seat, SeatState,
        keyboard::{KeyboardHandle, LedState, ModifiersState, XkbConfig},
        pointer::{CursorImageStatus, PointerHandle},
        touch::TouchHandle,
    },
    reexports::{
        wayland_protocols_wlr::{
            gamma_control::v1::server::zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1,
            output_management::v1::server::zwlr_output_manager_v1::ZwlrOutputManagerV1,
            screencopy::v1::server::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
        },
        wayland_server::{DisplayHandle, protocol::wl_shm},
    },
    wayland::{
        compositor::CompositorState,
        content_type::ContentTypeState,
        cursor_shape::CursorShapeManagerState,
        dmabuf::DmabufState,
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
        xdg_system_bell::XdgSystemBellState,
        xwayland_keyboard_grab::XWaylandKeyboardGrabState,
        xwayland_shell::XWaylandShellState,
    },
};
use tracing::warn;

use crate::{
    capture::CaptureManager,
    data_control::ClipboardPersistenceStore,
    foreign_toplevel::ForeignToplevelRegistry,
    frame_scheduling::FrameSchedulingConfig,
    gamma_control::{ColorControlArbiter, GammaControlState},
    idle::IdleTracker,
    image_capture::ImageCopyCaptureManager,
    ime::ImeState,
    monitors::MonitorConfigStore,
    night_light::NightLightManager,
    output_management::OutputManagementState,
    output_registry::OutputRegistry,
    perf::PerfMonitor,
    presentation::{CLOCK_MONOTONIC_ID, TearingControlState},
    rune_surface::RuneSurfaceState,
    security_context::{SecurityContextRegistry, can_view_privileged_desktop},
    session_lock::SessionLockRuntime,
    shell_protocol::ShellProtocolState,
    shell_supervisor::{ShellOwnershipMode, SupervisorStatus},
    stash::{OverviewConfig, StashConfig, StashSuspendManager, WorkspaceConfig},
    theme_watch::ThemeWatcher,
    virtual_keyboard::VirtualKeyboardRegistry,
    xkb_state::XkbRuntimeState,
    xwayland::{XWaylandOutputSpace, XWaylandScaleMode, XWaylandSelectionBridge},
};

use super::{
    KylverState, MAX_RECENT_INPUT_SERIALS, XdgOutputManager, build_input_watcher,
    client_is_sandboxed,
};

pub(super) struct StartupPaths<'a> {
    pub(super) display_handle: DisplayHandle,
    pub(super) socket_name: String,
    pub(super) initial_size: Size,
    pub(super) track_renderer_buffers: bool,
    pub(super) layouts_dir: Option<&'a Path>,
    pub(super) workflows_dir: Option<&'a Path>,
    pub(super) active_layout: Option<&'a str>,
    pub(super) theme_store: ThemeStore,
    pub(super) keybinds_path: Option<PathBuf>,
    pub(super) settings_socket_path: Option<PathBuf>,
}

struct PluginBundle {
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

struct SeatBundle {
    seat_state: SeatState<KylverState>,
    seat: Seat<KylverState>,
    keyboard: KeyboardHandle<KylverState>,
    pointer: PointerHandle<KylverState>,
    touch: TouchHandle<KylverState>,
    xkb_runtime: XkbRuntimeState,
    last_applied_keyboard: KeyboardConfig,
    initial_led_state: LedState,
    input_store: InputConfigStore,
    input_watcher: Option<ThemeWatcher>,
    initial_cursor: (String, u32),
}

struct ProtocolGlobals {
    compositor_state: CompositorState,
    xdg_shell_state: XdgShellState,
    xdg_decoration_state: XdgDecorationState,
    xdg_dialog_state: XdgDialogState,
    xdg_system_bell_state: XdgSystemBellState,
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
    presentation_state: PresentationState,
    tearing_control_state: TearingControlState,
    content_type_state: ContentTypeState,
    ime: ImeState,
    xwayland_shell_state: XWaylandShellState,
    xwayland_keyboard_grab_state: XWaylandKeyboardGrabState,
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

fn init_plugin_bundle(startup: &StartupPaths<'_>, initial_theme: &ThemeSnapshot) -> PluginBundle {
    let theme_watcher = init_theme_watcher(&startup.theme_store);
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
    let workspace_layouts_path = startup
        .theme_store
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
    let _ = display_handle.create_global::<KylverState, KylverShellManagerV1, ()>(6, ());
    let _ = display_handle.create_global::<KylverState, KylverRuneSurfaceManagerV1, ()>(1, ());
    let _ = display_handle.create_global::<KylverState, ZwlrScreencopyManagerV1, ()>(3, ());
    crate::image_capture::register_image_capture_globals(display_handle);
    let _ = display_handle.create_global::<KylverState, ZwlrOutputManagerV1, ()>(4, ());
    let _ = display_handle.create_global::<KylverState, ZwlrGammaControlManagerV1, ()>(1, ());

    ProtocolGlobals {
        compositor_state: CompositorState::new_v6::<KylverState>(display_handle),
        xdg_shell_state: XdgShellState::new::<KylverState>(display_handle),
        xdg_decoration_state: XdgDecorationState::new::<KylverState>(display_handle),
        xdg_dialog_state: XdgDialogState::new::<KylverState>(display_handle),
        xdg_system_bell_state: XdgSystemBellState::new::<KylverState>(display_handle),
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
        presentation_state: PresentationState::new::<KylverState>(
            display_handle,
            CLOCK_MONOTONIC_ID,
        ),
        tearing_control_state: TearingControlState::new::<KylverState>(display_handle),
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
    let initial_input_cfg = input_store.snapshot().config;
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
        initial_led_state,
        input_store,
        input_watcher,
        initial_cursor,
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
    startup: &StartupPaths<'_>,
    initial_theme: &ThemeSnapshot,
    plugins: &PluginBundle,
) -> (OutputRegistry, OutputId, CoreState) {
    let mut outputs = OutputRegistry::new();
    let primary_id = outputs.register_output(
        &startup.display_handle,
        build_initial_output_summary(startup.initial_size),
    );
    let mut core = CoreState::new(startup.initial_size);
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
        startup.active_layout,
    );
    #[cfg(test)]
    let (overview_cfg, workspace_cfg) = (OverviewConfig::default(), WorkspaceConfig::default());
    #[cfg(not(test))]
    let (overview_cfg, workspace_cfg) = (
        OverviewConfig::load_default(),
        WorkspaceConfig::load_default(),
    );
    core.set_overview_config(overview_cfg.cell_size, overview_cfg.max_ghost_cards);
    let _ = core.set_workspace_count(workspace_cfg.workspace_count);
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

struct RuntimeDerived {
    reconciler: SpringReconciler,
    output_management: OutputManagementState,
    xwayland_output_space: XWaylandOutputSpace,
    initial_pointer: smithay::utils::Point<f64, smithay::utils::Logical>,
    terminal_cmd: String,
    now: Instant,
}

fn build_runtime_derived(
    outputs: &OutputRegistry,
    primary_id: OutputId,
    initial_theme: &ThemeSnapshot,
    pointer: &PointerHandle<KylverState>,
) -> RuntimeDerived {
    let spring_config = SpringConfig {
        workspace_slide_gap: initial_theme.tokens.motion.workspace_slide_gap,
        ..SpringConfig::default()
    };
    let initial_pointer = outputs.get(primary_id).map_or_else(
        || (0.0, 0.0).into(),
        |out| KylverState::output_center(out.logical_rect),
    );
    pointer.set_location(initial_pointer);
    RuntimeDerived {
        reconciler: SpringReconciler::new(spring_config),
        output_management: OutputManagementState::from_registry(outputs),
        xwayland_output_space: XWaylandOutputSpace::from_registry(outputs),
        initial_pointer,
        terminal_cmd: std::env::var("KYLVER_DEV_TERMINAL").unwrap_or_else(|_| "foot".to_owned()),
        now: Instant::now(),
    }
}

pub(super) fn build_kylver_state(startup: StartupPaths<'_>) -> anyhow::Result<KylverState> {
    let initial_theme = startup.theme_store.snapshot();
    let plugins = init_plugin_bundle(&startup, &initial_theme);
    let globals = init_protocol_globals(&startup.display_handle);
    let seat_bundle = init_seat_bundle(&startup.display_handle)?;
    let (outputs, primary_id, core) = init_outputs_and_core(&startup, &initial_theme, &plugins);
    let (stash, frame_scheduling, shell_config_watcher) = init_shell_config_and_stash();
    let derived = build_runtime_derived(&outputs, primary_id, &initial_theme, &seat_bundle.pointer);

    Ok(KylverState {
        core,
        reconciler: derived.reconciler,
        last_tick: derived.now,
        last_plugin_poll: derived.now,
        layout_registry: plugins.layout_registry,
        workflow_registry: plugins.workflow_registry,
        decoration_registry: plugins.decoration_registry,
        ssd_engine: plugins.ssd_engine,
        decorations_dirty: true,
        metadata_revision: 0,
        #[cfg(test)]
        decoration_sync_count: 0,
        #[cfg(test)]
        tab_badge_refresh_count: 0,
        plugin_watcher: plugins.plugin_watcher,
        keybinds_watcher: plugins.keybinds_watcher,
        workspace_layouts_path: plugins.workspace_layouts_path,
        layouts_config_watcher: plugins.layouts_config_watcher,
        theme_watcher: plugins.theme_watcher,
        theme_store: startup.theme_store,
        input_store: seat_bundle.input_store,
        input_store_explicit: false,
        input_watcher: seat_bundle.input_watcher,
        shell_config_watcher,
        frame_scheduling,
        xkb_runtime: seat_bundle.xkb_runtime,
        device_summaries: Vec::new(),
        pending_device_reconfig: false,
        cursor_generation: 0,
        last_applied_cursor: seat_bundle.initial_cursor,
        last_applied_keyboard: seat_bundle.last_applied_keyboard,
        device_scroll_factors: HashMap::new(),
        device_mapped_outputs: HashMap::new(),
        shell: ShellProtocolState::new(),
        shell_ownership_mode: ShellOwnershipMode::Disabled,
        shell_supervisor_status: SupervisorStatus::Disabled,
        shell_restart_count: 0,
        xwayland_restart_count: 0,
        pending_shell_restart: false,
        rune_surfaces: RuneSurfaceState::new(),
        capture: CaptureManager::new(),
        image_capture: ImageCopyCaptureManager::new(),
        perf: PerfMonitor::new(),
        monitor_store: MonitorConfigStore::load_default(),
        outputs,
        output_management: derived.output_management,
        gamma_control: GammaControlState::new(),
        color_arbiter: ColorControlArbiter,
        night_light: NightLightManager::load_default(),
        last_night_light_snapshot_push: None,
        headless_mode: false,
        state_revision: 1,
        default_top_inset: 0,
        last_output_refresh_mhz: 60_000,
        modifiers: ModifiersState::default(),
        keyboard_locks: KeyboardLockState::default(),
        led_state: seat_bundle.initial_led_state,
        pending_led_state: None,
        active_key_repeat: None,
        suppressed_keys: HashSet::new(),
        display_handle: startup.display_handle,
        socket_name: startup.socket_name,
        compositor_state: globals.compositor_state,
        xdg_shell_state: globals.xdg_shell_state,
        xdg_decoration_state: globals.xdg_decoration_state,
        xdg_dialog_state: globals.xdg_dialog_state,
        xdg_system_bell_state: globals.xdg_system_bell_state,
        foreign_toplevel_list: globals.foreign_toplevel_list,
        foreign_toplevels: ForeignToplevelRegistry::new(),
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
        shm_state: globals.shm_state,
        dmabuf_state: globals.dmabuf_state,
        dmabuf_global: None,
        capture_dmabuf_formats: Vec::new(),
        capture_dmabuf_dev_t: None,
        drm_syncobj_state: None,
        pending_syncobj_sources: Vec::new(),
        output_manager_state: globals.output_manager_state,
        xdg_output_manager: globals.xdg_output_manager,
        seat_state: seat_bundle.seat_state,
        data_device_state: globals.data_device_state,
        primary_selection_state: globals.primary_selection_state,
        ext_data_control_state: globals.ext_data_control_state,
        wlr_data_control_state: globals.wlr_data_control_state,
        clipboard_persistence: ClipboardPersistenceStore::new(),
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
        viewporter_state: globals.viewporter_state,
        single_pixel_buffer_state: globals.single_pixel_buffer_state,
        fractional_scale_state: globals.fractional_scale_state,
        xdg_activation_state: globals.xdg_activation_state,
        recent_input_serials: VecDeque::with_capacity(MAX_RECENT_INPUT_SERIALS),
        security_context_state: globals.security_context_state,
        security_context_registry: SecurityContextRegistry::new(),
        pending_security_contexts: Vec::new(),
        cursor_shape_state: globals.cursor_shape_state,
        relative_pointer_state: globals.relative_pointer_state,
        pointer_constraints_state: globals.pointer_constraints_state,
        idle_inhibit_state: globals.idle_inhibit_state,
        presentation_state: globals.presentation_state,
        presentation_clock_id: CLOCK_MONOTONIC_ID,
        tearing_control_state: globals.tearing_control_state,
        content_type_state: globals.content_type_state,
        last_output_vblanks: HashMap::new(),
        idle_tracker: IdleTracker::new(),
        session_lock: SessionLockRuntime::new(),
        ime: globals.ime,
        virtual_keyboards: VirtualKeyboardRegistry::new(),
        pending_dpms_target_output: None,
        pending_dpms_apply: None,
        last_broadcast_lock_state: (false, false),
        last_broadcast_dpms: HashMap::new(),
        xwayland_shell_state: globals.xwayland_shell_state,
        xwayland_keyboard_grab_state: globals.xwayland_keyboard_grab_state,
        xwm: None,
        xwayland_display: None,
        xwayland_client: None,
        xwayland_loop_handle: None,
        xwayland_needs_restart: false,
        xwayland_scale_mode: XWaylandScaleMode::default(),
        last_xwayland_scale_mode: Some(XWaylandScaleMode::default()),
        xwayland_output_space: derived.xwayland_output_space,
        last_xwayland_xft_dpi: None,
        xwayland_selection_bridge: XWaylandSelectionBridge::new(),
        #[cfg(test)]
        test_record_xwm_readvertisements: false,
        #[cfg(test)]
        test_xwm_selection_readvertisements: Vec::new(),
        popups: PopupManager::default(),
        seat: seat_bundle.seat,
        keyboard: seat_bundle.keyboard,
        pointer: seat_bundle.pointer,
        touch: seat_bundle.touch,
        pointer_gestures_state: globals.pointer_gestures_state,
        tablet_manager_state: globals.tablet_manager_state,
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
        pointer_location: derived.initial_pointer,
        auto_centered_pointer: Some(derived.initial_pointer),
        last_pointer_surface_local: None,
        start_time: derived.now,
        should_quit: false,
        needs_redraw: true,
        inactive_sync_commit: false,
        pending_vt_switch: None,
        track_renderer_buffers: startup.track_renderer_buffers,
        next_client_buffer_id: 1,
        buffer_ids: HashMap::new(),
        evicted_client_buffers: Vec::new(),
        terminal_cmd: derived.terminal_cmd,
        overview_pan_drag: false,
        active_swipe: None,
        tab_badge_cache: HashMap::new(),
        settings_socket_override: startup.settings_socket_path,
        #[cfg(test)]
        settings_bin_override: None,
        #[cfg(test)]
        spawned_commands: Vec::new(),
    })
}
