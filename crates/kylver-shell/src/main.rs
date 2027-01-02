// SPDX-License-Identifier: MIT

use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use clap::Parser;
use kylver_luau::{ExtensionManager, HostBridge};
use kylver_protocol::ipc::sd_notify_ready;
use kylver_services::{
    BatterySnapshot, BatteryState, PamAuthenticator, ServiceHub, ServicePaths, ShellConfig,
    SystemPamAuthenticator, ThemeService,
};
use kylver_shell_core::{
    CAPTURE_HUD_SURFACE_ID, ComponentPanelDriver, CoordinatorPaths, DEFAULT_OUTPUT_HEIGHT,
    DEFAULT_OUTPUT_WIDTH, DesktopWidgetCoordinator, DisplayCutouts, ExtensionEventGuard,
    ExtensionHotReloadGuard, LUAU_HUD_SURFACE_ID, LUAU_MODAL_SURFACE_ID, LUAU_PANEL_SURFACE_ID,
    LockRuntimeConfig, LockerMediaRuntime, NOTIFICATION_TOAST_SURFACE_ID, NativeSessionLocker,
    OSD_HUD_SURFACE_ID, RealHostBridge, ShellComponent, ShellDispatcher, ShellHost, SurfaceContext,
    TOOLTIP_SURFACE_ID, collect_desktop_extension_ids, default_config_path,
    default_grants_store_path, discover_bundled_extensions_dir, discover_user_extensions_dir,
    is_desktop_widgets_disabled_from_env, spawn_extension_hot_reload_with_bridge,
    sync_shell_config_to_extensions, wire_service_events_to_extensions,
};
#[cfg(test)]
use kylver_shell_core::{HDR_POPOVER_SURFACE_ID, PanelDriver};
use kylver_shell_ui::{
    CaptureHudSurface, CaptureOverlay, HdrPopoverSurface, LuauBarExtensions, LuauHudSurface,
    LuauModalSurface, LuauPanelSurface, NotificationToastSurface, OsdHudSurface, StartMenu,
    TooltipSurface, ZoneIndicatorsHook, lock_screen_font_setup, lock_screen_view,
    status_bar_factory_with_zone_indicators_and_anchors,
};
use kylver_tokens::{
    NO_SHELL_ENV_VAR, ShellDisableReason, default_shell_process_config_paths, resolve_shell_enabled,
};
use tempfile::NamedTempFile;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

mod search_providers_watch;

#[derive(Debug, Clone, PartialEq, Eq, Parser)]
#[command(
    name = "kylver-shell",
    version,
    about = "Kylver out-of-process GPU-free desktop shell daemon"
)]
struct Cli {
    #[arg(long, default_value_t = false)]
    check_enabled: bool,

    #[arg(long, default_value_t = false)]
    locker: bool,

    #[arg(long, value_name = "SERVICE")]
    pam_service: Option<String>,

    #[arg(long, default_value_t = false)]
    floating: bool,

    #[arg(long, default_value_t = false)]
    no_watchers: bool,

    #[cfg(debug_assertions)]
    #[arg(
        long,
        requires = "no_watchers",
        conflicts_with_all = ["locker", "floating"],
        help = "Mount the offline test bar only on the primary output"
    )]
    offline_primary_bar: bool,

    #[arg(long, value_name = "PATH")]
    cutouts: Option<PathBuf>,

    #[arg(long, value_name = "PATH")]
    extensions_dir: Option<PathBuf>,

    #[arg(long, default_value_t = false)]
    no_extensions: bool,

    #[arg(long, default_value_t = false)]
    no_desktop_widgets: bool,
}

fn apply_floating_override(paths: &mut ServicePaths) -> Result<NamedTempFile> {
    let mut guard = NamedTempFile::new().context("create floating bar override")?;
    guard.write_all(b"[bar]\nfloating = true\n")?;
    paths.system_shell_configs = paths.shell_config_layers();
    paths.shell_config = Some(guard.path().to_path_buf());
    Ok(guard)
}

struct ShellRuntimeBundle {
    host: ShellHost,
    _temp_cfg_guard: Option<NamedTempFile>,
    _ext_event_guard: Option<ExtensionEventGuard>,
    _ext_hot_reload_guard: Option<ExtensionHotReloadGuard>,
    _search_providers_watch_guard: Option<search_providers_watch::SearchProvidersWatchGuard>,
    loaded_extension_count: usize,
    #[cfg(test)]
    mounted_panel_ids: Vec<String>,
    #[cfg(test)]
    loaded_extension_ids: Vec<String>,
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(
            "kylver_shell=info,kylver_shell_core=info,kylver_shell_ui=info,kylver_services=info,kylver_luau=info",
        )
    });
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

fn load_cutouts(path: Option<&Path>, no_watchers: bool) -> Result<DisplayCutouts> {
    match path {
        Some(explicit) => DisplayCutouts::from_path(explicit).map_err(|err| {
            anyhow::anyhow!(
                "failed to load display cutouts from {}: {err}",
                explicit.display()
            )
        }),
        None if no_watchers => Ok(DisplayCutouts::empty()),
        None => Ok(DisplayCutouts::load_default()),
    }
}

fn build_floating_service_hub(cli: &Cli) -> Result<(ServiceHub, Option<NamedTempFile>)> {
    let mut paths = if cli.no_watchers {
        ServicePaths::offline()
    } else {
        ServicePaths::live()
    };
    let guard = apply_floating_override(&mut paths)?;
    let hub = ServiceHub::with_paths(paths);
    if !cli.no_watchers {
        hub.start_background_watchers();
        hub.start_session_services();
    }
    Ok((hub, Some(guard)))
}

fn build_service_hub(cli: &Cli) -> Result<(ServiceHub, Option<NamedTempFile>)> {
    if cli.floating {
        return build_floating_service_hub(cli);
    }
    if cli.no_watchers {
        let hub = ServiceHub::offline();
        #[cfg(debug_assertions)]
        if cli.offline_primary_bar {
            let mut config = hub.snapshot().config;
            config.bar.display_mode = kylver_services::BarDisplayMode::Primary;
            hub.set_config(config);
        }
        return Ok((hub, None));
    }
    let hub = ServiceHub::new();
    hub.start_background_watchers();
    hub.start_session_services();
    Ok((hub, None))
}

fn overlay_surface_context(
    panel_id: &str,
    hub: &ServiceHub,
    initially_visible: bool,
) -> SurfaceContext {
    SurfaceContext::new(
        panel_id,
        Arc::new(hub.snapshot()),
        None,
        (DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT),
        1.0,
        initially_visible,
    )
}

struct PanelMounts<'a> {
    host: &'a mut ShellHost,
    hub: &'a ServiceHub,
    dispatcher: &'a ShellDispatcher,
    #[cfg(test)]
    mounted_panel_ids: &'a mut Vec<String>,
}

impl PanelMounts<'_> {
    fn mount(&mut self, panel_id: &str, component: Box<dyn ShellComponent>) -> Result<()> {
        let ctx = overlay_surface_context(panel_id, self.hub, component.spec().initially_visible);
        let driver = ComponentPanelDriver::new(component, ctx, self.dispatcher.clone())
            .with_context(|| format!("failed to initialize `{panel_id}` panel runtime"))?;
        self.host.register_panel(Box::new(driver));
        #[cfg(test)]
        self.mounted_panel_ids.push(panel_id.to_owned());
        Ok(())
    }

    fn mount_builtins(&mut self) -> Result<()> {
        self.mount(
            NOTIFICATION_TOAST_SURFACE_ID,
            Box::new(
                NotificationToastSurface::new(self.hub.clone())
                    .with_bar_anchors(self.host.bar_anchors()),
            ),
        )?;
        let capture_overlay = CaptureOverlay::new(self.dispatcher.clone())
            .context("failed to initialize capture overlay panel runtime")?;
        #[cfg(test)]
        self.mounted_panel_ids
            .push(capture_overlay.spec().panel_id.clone());
        self.host.register_panel(Box::new(capture_overlay));
        self.mount(CAPTURE_HUD_SURFACE_ID, Box::new(CaptureHudSurface::new()))?;
        self.mount(OSD_HUD_SURFACE_ID, Box::new(OsdHudSurface::new()))?;

        let hdr_popover = HdrPopoverSurface::new(self.dispatcher.clone())
            .context("failed to initialize HDR popover panel runtime")?;
        #[cfg(test)]
        self.mounted_panel_ids
            .push(hdr_popover.spec().panel_id.clone());
        self.host.register_panel(Box::new(hdr_popover));

        // Built-in status bar buttons need floating tooltips even without extensions.
        let tooltips = self.host.tooltips();
        self.mount(TOOLTIP_SURFACE_ID, Box::new(TooltipSurface::new(tooltips)))
    }

    fn mount_extensions(
        &mut self,
        ext_mgr: &Arc<Mutex<ExtensionManager>>,
        runtime: &mut ExtensionRuntime,
    ) -> Result<()> {
        let popups = self.host.popups();
        let bar_anchors = self.host.bar_anchors();
        let active_modal = self.host.active_modal();
        let bar_exts = LuauBarExtensions::new(
            Arc::clone(ext_mgr),
            Arc::clone(&bar_anchors),
            self.dispatcher.clone(),
        )
        .with_popups(Arc::clone(&popups))
        .with_active_modal(active_modal.clone());
        let overflow = bar_exts.overflow_registry();
        runtime.zone_indicators = Some(bar_exts.zone_indicators_hook());

        let ext_mgr_for_panel = Arc::clone(ext_mgr);
        let hub_for_panel = self.hub.clone();
        self.host.set_luau_panel_factory(move |dispatcher| {
            let component: Box<dyn ShellComponent> = Box::new(
                LuauPanelSurface::new(
                    Arc::clone(&ext_mgr_for_panel),
                    Arc::clone(&popups),
                    Arc::clone(&bar_anchors),
                    dispatcher.clone(),
                )
                .with_overflow(overflow.clone()),
            );
            let ctx = overlay_surface_context(
                LUAU_PANEL_SURFACE_ID,
                &hub_for_panel,
                component.spec().initially_visible,
            );
            let driver = ComponentPanelDriver::new(component, ctx, dispatcher)?;
            Ok(Box::new(driver))
        });
        self.mount(
            LUAU_MODAL_SURFACE_ID,
            Box::new(
                LuauModalSurface::new(Arc::clone(ext_mgr), active_modal, self.dispatcher.clone())
                    .with_service_hub(self.hub.clone()),
            ),
        )?;
        self.mount(
            LUAU_HUD_SURFACE_ID,
            Box::new(LuauHudSurface::new(
                Arc::clone(ext_mgr),
                self.dispatcher.clone(),
            )),
        )
    }
}

struct ExtensionDirs {
    bundled: Option<PathBuf>,
    user: Option<PathBuf>,
}

impl ExtensionDirs {
    fn discover(cli: &Cli) -> Option<Self> {
        if cli.no_extensions {
            return None;
        }
        let bundled = match &cli.extensions_dir {
            Some(path) => path.is_dir().then(|| path.clone()),
            None => discover_bundled_extensions_dir(),
        };
        let user = if cli.no_watchers {
            None
        } else {
            discover_user_extensions_dir().filter(|p| p.is_dir())
        };

        if let Some(explicit) = &cli.extensions_dir
            && !explicit.is_dir()
        {
            warn!(
                path = %explicit.display(),
                "specified --extensions-dir does not exist; continuing with built-in chrome"
            );
        }
        if bundled.is_some() || user.is_some() {
            Some(Self { bundled, user })
        } else {
            None
        }
    }

    fn watch(
        self,
        manager: &Arc<Mutex<ExtensionManager>>,
        dispatcher: &ShellDispatcher,
        bridge: &Arc<RealHostBridge>,
    ) -> Option<ExtensionHotReloadGuard> {
        let roots: Vec<_> = self.bundled.into_iter().chain(self.user).collect();
        if roots.is_empty() {
            return None;
        }
        match spawn_extension_hot_reload_with_bridge(
            Arc::clone(manager),
            roots,
            dispatcher.clone(),
            Some(Arc::clone(bridge)),
        ) {
            Ok(guard) => Some(guard),
            Err(err) => {
                warn!(error = %err, "failed to start Luau extension hot-reload watcher");
                None
            }
        }
    }
}

#[derive(Default)]
struct ExtensionRuntime {
    hot_reload_guard: Option<ExtensionHotReloadGuard>,
    event_guard: Option<ExtensionEventGuard>,
    zone_indicators: Option<ZoneIndicatorsHook>,
    loaded_count: usize,
    #[cfg(test)]
    loaded_ids: Vec<String>,
}

impl ExtensionRuntime {
    fn load(
        &mut self,
        ext_mgr: &Mutex<ExtensionManager>,
        bridge: &RealHostBridge,
        hub: &ServiceHub,
    ) {
        let mut mgr = ext_mgr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let shell_cfg = hub.snapshot().config;
        let mut disabled: std::collections::BTreeSet<String> = shell_cfg
            .extensions
            .disabled
            .iter()
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty())
            .collect();
        disabled.extend(collect_desktop_extension_ids(
            mgr.bundled_dir(),
            mgr.user_dir(),
        ));
        let load_errors = mgr.discover_and_load_with_disabled(&disabled);
        for err in load_errors {
            warn!(error = %err, "isolated Luau extension load error");
        }
        let _ = sync_shell_config_to_extensions(&mut mgr, &shell_cfg);
        let loaded = mgr.list_extensions();
        self.loaded_count = loaded.len();
        #[cfg(test)]
        {
            self.loaded_ids = loaded
                .into_iter()
                .filter(|ext| ext.status == kylver_luau::ExtensionStatus::Active)
                .map(|ext| ext.id)
                .collect();
        }
        bridge.refresh_modal_cache_from(&mgr);
    }

    fn start(&mut self, cli: &Cli, mounts: &mut PanelMounts<'_>) -> Result<()> {
        let Some(dirs) = ExtensionDirs::discover(cli) else {
            let empty_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
                Arc::new(kylver_luau::NoopHostBridge),
                None,
                None,
            )));
            return mounts.mount(
                LUAU_MODAL_SURFACE_ID,
                Box::new(
                    LuauModalSurface::new(
                        empty_mgr,
                        mounts.host.active_modal(),
                        mounts.dispatcher.clone(),
                    )
                    .with_service_hub(mounts.hub.clone()),
                ),
            );
        };
        let hub = mounts.hub;
        let dispatcher = mounts.dispatcher;
        let bridge = Arc::new(
            RealHostBridge::new(hub.clone(), dispatcher.clone(), mounts.host.popups())
                .with_active_modal(mounts.host.active_modal())
                .with_bar_anchors(mounts.host.bar_anchors())
                .with_ext_configs(mounts.host.ext_configs())
                .with_offline_io_sandbox(cli.no_watchers),
        );

        let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
            Arc::clone(&bridge) as Arc<dyn HostBridge>,
            dirs.bundled.clone(),
            dirs.user.clone(),
        )));
        // Attach ExtensionManager BEFORE discover_and_load so extension `init()` callbacks
        // that schedule host timers (e.g. `shell.timer.*`) or inspect modal specs see a live
        // bridge rather than falling back to the un-ticked local queue.
        bridge.attach_extensions(&ext_mgr);
        self.load(&ext_mgr, &bridge, hub);
        mounts.host.set_extensions(Arc::clone(&ext_mgr));
        mounts.host.attach_polkit_auto_modal();
        mounts.host.attach_portal_picker_auto_modal();

        self.event_guard = Some(wire_service_events_to_extensions(
            hub,
            Arc::clone(&ext_mgr),
            dispatcher.clone(),
        ));

        if !cli.no_watchers {
            self.hot_reload_guard = dirs.watch(&ext_mgr, dispatcher, &bridge);
        }
        mounts.mount_extensions(&ext_mgr, self)
    }
}

struct SearchProviderSetup {
    dirs: Vec<(PathBuf, kylver_luau::ManifestSource)>,
    pending_registry: kylver_shell_ui::start_menu::SharedPendingRegistry,
    initial_diagnostics: Option<kylver_services::LauncherProviderDiagnostics>,
}

fn init_search_providers(
    cli: &Cli,
    config: &ShellConfig,
    start_menu: &mut StartMenu,
) -> SearchProviderSetup {
    let pending_registry = search_providers_watch::new_pending_registry_slot();
    let dirs = if !cli.no_extensions {
        start_menu
            .state_mut()
            .set_pending_registry(Arc::clone(&pending_registry));
        search_providers_watch::filter_search_provider_dirs(!cli.no_watchers)
    } else {
        Vec::new()
    };
    let initial_diagnostics = if !dirs.is_empty() {
        let policy = kylver_services::search_provider_policy(config);
        let registry =
            kylver_services::build_provider_registry_from_dirs_with_policy(&dirs, &policy);
        let diag = registry.diagnostics().clone();
        start_menu.state_mut().set_provider_registry(registry);
        Some(diag)
    } else {
        None
    };
    SearchProviderSetup {
        dirs,
        pending_registry,
        initial_diagnostics,
    }
}

fn finish_search_provider_setup(
    cli: &Cli,
    hub: &ServiceHub,
    setup: &SearchProviderSetup,
    dispatcher: &ShellDispatcher,
    rewatch_requested: Arc<std::sync::atomic::AtomicBool>,
) -> Option<search_providers_watch::SearchProvidersWatchGuard> {
    if let Some(diag) = setup.initial_diagnostics.clone() {
        dispatcher.dispatch(kylver_shell_core::ShellAction::ReportLauncherDiagnostics(
            diag,
        ));
    }
    if !cli.no_watchers {
        hub.spawn_file_index_scan();
    }
    if !cli.no_watchers && !cli.no_extensions {
        search_providers_watch::spawn_search_providers_watcher(
            !cli.no_watchers,
            setup.dirs.clone(),
            hub.clone(),
            Arc::clone(&setup.pending_registry),
            dispatcher.clone(),
            rewatch_requested,
        )
    } else {
        None
    }
}

fn attach_desktop_widgets(cli: &Cli, host: &mut ShellHost) {
    if is_desktop_widgets_disabled_from_env(cli.no_desktop_widgets) || cli.no_watchers {
        return;
    }
    let coord = DesktopWidgetCoordinator::from_paths(
        false,
        CoordinatorPaths {
            config_path: default_config_path(),
            grants_path: default_grants_store_path(),
            bundled_dir: discover_bundled_extensions_dir(),
            user_dir: discover_user_extensions_dir(),
        },
    );
    host.set_desktop_widgets(Arc::new(Mutex::new(coord)));
}

fn build_shell_bundle(cli: &Cli) -> Result<ShellRuntimeBundle> {
    let (hub, temp_cfg_guard) = build_service_hub(cli)?;
    let cutouts = load_cutouts(cli.cutouts.as_deref(), cli.no_watchers)?;

    let snapshot = hub.snapshot();
    let mut start_menu = StartMenu::from_snapshot(&snapshot);
    let search_setup = init_search_providers(cli, &snapshot.config, &mut start_menu);
    let launcher = start_menu
        .into_panel_driver()
        .context("failed to initialize Start Menu panel runtime")?;
    #[cfg(test)]
    let mut mounted_panel_ids = vec![launcher.spec().panel_id.clone()];

    let rewatch_requested = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut host = ShellHost::new(hub.clone())
        .with_cutouts(cutouts.clone())
        .with_panel(launcher);

    let dispatcher = host.dispatcher();
    if !cli.no_extensions {
        let reload_hub = hub.clone();
        let reload_registry = Arc::clone(&search_setup.pending_registry);
        let reload_dispatcher = dispatcher.clone();
        let reload_rewatch = Arc::clone(&rewatch_requested);
        let include_user = !cli.no_watchers;
        host = host.with_reload_hook(move || {
            search_providers_watch::reload_search_providers_now(
                include_user,
                &reload_hub,
                &reload_registry,
                &reload_dispatcher,
                &reload_rewatch,
            );
        });
    }
    let search_providers_watch_guard =
        finish_search_provider_setup(cli, &hub, &search_setup, &dispatcher, rewatch_requested);

    let mut mounts = PanelMounts {
        host: &mut host,
        hub: &hub,
        dispatcher: &dispatcher,
        #[cfg(test)]
        mounted_panel_ids: &mut mounted_panel_ids,
    };
    mounts.mount_builtins()?;
    let mut extensions = ExtensionRuntime::default();
    extensions.start(cli, &mut mounts)?;
    attach_desktop_widgets(cli, &mut host);

    let bar_anchors = host.bar_anchors();
    let host = host.with_bar_factory(status_bar_factory_with_zone_indicators_and_anchors(
        hub,
        cutouts,
        extensions.zone_indicators,
        Some(bar_anchors),
    ));

    Ok(ShellRuntimeBundle {
        host,
        _temp_cfg_guard: temp_cfg_guard,
        _ext_event_guard: extensions.event_guard,
        _ext_hot_reload_guard: extensions.hot_reload_guard,
        _search_providers_watch_guard: search_providers_watch_guard,
        loaded_extension_count: extensions.loaded_count,
        #[cfg(test)]
        mounted_panel_ids,
        #[cfg(test)]
        loaded_extension_ids: extensions.loaded_ids,
    })
}

fn resolve_locker_pam_override<'a>(
    cli_override: Option<&'a str>,
    config_override: Option<&'a str>,
) -> Option<&'a str> {
    cli_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| config_override.map(str::trim).filter(|s| !s.is_empty()))
}

fn read_sysfs_battery_snapshot_in(power_supply_dir: &Path) -> BatterySnapshot {
    let Ok(entries) = std::fs::read_dir(power_supply_dir) else {
        return BatterySnapshot::default();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    paths.sort();

    for path in paths {
        let Ok(kind) = std::fs::read_to_string(path.join("type")) else {
            continue;
        };
        if !kind.trim().eq_ignore_ascii_case("battery") {
            continue;
        }
        let Ok(cap_raw) = std::fs::read_to_string(path.join("capacity")) else {
            continue;
        };
        let Ok(pct) = cap_raw.trim().parse::<f64>() else {
            continue;
        };
        let status_raw = std::fs::read_to_string(path.join("status")).unwrap_or_default();
        let state = match status_raw.trim().to_ascii_lowercase().as_str() {
            "charging" => BatteryState::Charging,
            "discharging" => BatteryState::Discharging,
            "full" => BatteryState::FullyCharged,
            "not charging" => BatteryState::PendingCharge,
            _ => BatteryState::Unknown,
        };
        return BatterySnapshot {
            is_present: true,
            percentage: pct.clamp(0.0, 100.0),
            state,
            ..BatterySnapshot::default()
        };
    }

    BatterySnapshot::default()
}

fn build_native_locker(cli: &Cli) -> (NativeSessionLocker, String, Option<LockerMediaRuntime>) {
    let shell_cfg = if cli.no_watchers {
        ShellConfig::default()
    } else {
        ShellConfig::load_default()
    };
    let theme = if cli.no_watchers {
        ThemeService::offline()
    } else {
        ThemeService::load_default()
    };
    let theme_tokens = shell_cfg.shell_theme(theme.snapshot()).tokens;
    let battery = if cli.no_watchers {
        BatterySnapshot::default()
    } else {
        read_sysfs_battery_snapshot_in(Path::new("/sys/class/power_supply"))
    };

    let pam_override = resolve_locker_pam_override(
        cli.pam_service.as_deref(),
        shell_cfg.lock.pam_service.as_deref(),
    );
    let authenticator = Arc::new(SystemPamAuthenticator::with_service_override(pam_override));
    let resolved_pam = authenticator.service_name().to_owned();

    let decoration = if theme_tokens.effects.shell_inherit_decorations {
        Some(if cli.no_watchers {
            kylver_services::ShellDecorationSnapshot::default()
        } else {
            kylver_services::resolve_default_shell_decoration(&theme_tokens)
        })
    } else {
        None
    };

    let mut runtime_cfg =
        LockRuntimeConfig::from_system(theme_tokens, shell_cfg.lock, battery, None)
            .with_decoration(decoration);
    if !cli.no_watchers {
        runtime_cfg.apply_wallpaper_status_from_ipc();
    }
    let locker = NativeSessionLocker::with_authenticator(authenticator, runtime_cfg)
        .with_view(lock_screen_view)
        .with_font_setup(lock_screen_font_setup());
    let (locker, media_runtime) = locker.with_live_media(!cli.no_watchers);

    (locker, resolved_pam, media_runtime)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartupDecision {
    CheckEnabled { enabled: bool },
    ExitDisabled { reason: Option<ShellDisableReason> },
    RunLocker,
    RunDaemon,
}

fn resolve_startup_decision_with(
    cli: &Cli,
    resolve_enabled: impl FnOnce() -> (bool, Option<ShellDisableReason>),
) -> StartupDecision {
    if cli.check_enabled {
        return StartupDecision::CheckEnabled {
            enabled: resolve_enabled().0,
        };
    }
    if cli.locker {
        return StartupDecision::RunLocker;
    }
    let (enabled, reason) = resolve_enabled();
    if enabled {
        StartupDecision::RunDaemon
    } else {
        StartupDecision::ExitDisabled { reason }
    }
}

fn handle_disabled_startup(
    reason: Option<ShellDisableReason>,
    notify_socket: Option<&OsStr>,
    notify_ready: impl FnOnce(&str),
) {
    info!(
        reason = ?reason,
        "kylver-shell disabled via configuration; exiting cleanly"
    );
    // Notify systemd Type=notify so exiting 0 does not trigger Result=protocol restarts.
    if notify_socket.is_some_and(|value| !value.is_empty()) {
        notify_ready("kylver-shell disabled");
    }
}

fn run_daemon(cli: &Cli) -> Result<()> {
    let bundle = build_shell_bundle(cli)?;

    info!(
        floating = cli.floating,
        no_watchers = cli.no_watchers,
        no_extensions = cli.no_extensions,
        loaded_extensions = bundle.loaded_extension_count,
        "starting GPU-free kylver-shell daemon"
    );

    let ShellRuntimeBundle {
        host,
        _temp_cfg_guard,
        _ext_event_guard,
        _ext_hot_reload_guard,
        _search_providers_watch_guard,
        ..
    } = bundle;

    if cli.no_watchers {
        host.run_offline()
    } else {
        host.run()
    }
    .context("kylver-shell event loop exited with error")
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let decision = resolve_startup_decision_with(&cli, || {
        let env_no_shell = std::env::var(NO_SHELL_ENV_VAR).ok();
        resolve_shell_enabled(
            false,
            env_no_shell.as_deref(),
            &default_shell_process_config_paths(),
        )
    });

    if let StartupDecision::CheckEnabled { enabled } = decision {
        if enabled {
            return Ok(());
        }
        std::process::exit(1);
    }

    init_tracing();

    match decision {
        StartupDecision::RunLocker => {
            let (locker, pam_service, _media_runtime) = build_native_locker(&cli);
            info!(
                pam_service = %pam_service,
                no_watchers = cli.no_watchers,
                "starting GPU-free kylver-shell --locker"
            );
            locker
                .run()
                .context("kylver-shell --locker exited with error")
        }
        StartupDecision::ExitDisabled { reason } => {
            handle_disabled_startup(
                reason,
                std::env::var_os("NOTIFY_SOCKET").as_deref(),
                sd_notify_ready,
            );
            Ok(())
        }
        StartupDecision::RunDaemon => run_daemon(&cli),
        StartupDecision::CheckEnabled { .. } => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn offline_cli(extensions_dir: Option<PathBuf>) -> Cli {
        Cli {
            check_enabled: false,
            locker: false,
            pam_service: None,
            floating: false,
            no_watchers: true,
            #[cfg(debug_assertions)]
            offline_primary_bar: false,
            cutouts: None,
            no_extensions: extensions_dir.is_none(),
            no_desktop_widgets: false,
            extensions_dir,
        }
    }

    fn assert_custom_paths(custom: &Cli) {
        assert_eq!(custom.cutouts, Some(PathBuf::from("/tmp/cutouts.json")));
        assert_eq!(
            custom.extensions_dir,
            Some(PathBuf::from("/tmp/kylver-ext"))
        );
    }

    #[test]
    fn cli_parses_default_and_explicit_daemon_flags() {
        let defaults = Cli::try_parse_from(["kylver-shell"]).expect("parse defaults");
        assert_eq!(
            defaults,
            Cli {
                check_enabled: false,
                locker: false,
                pam_service: None,
                floating: false,
                no_watchers: false,
                #[cfg(debug_assertions)]
                offline_primary_bar: false,
                cutouts: None,
                extensions_dir: None,
                no_extensions: false,
                no_desktop_widgets: false,
            }
        );

        let custom = Cli::try_parse_from([
            "kylver-shell",
            "--floating",
            "--no-watchers",
            "--cutouts",
            "/tmp/cutouts.json",
            "--extensions-dir",
            "/tmp/kylver-ext",
            "--no-extensions",
        ])
        .expect("parse custom flags");
        assert!(!custom.locker);
        assert!(custom.floating);
        assert!(custom.no_watchers);
        assert_custom_paths(&custom);
        assert!(custom.no_extensions);
    }

    fn assert_pam_override_precedence() {
        assert_eq!(
            resolve_locker_pam_override(Some("  custom-pam  "), Some("cfg-pam")),
            Some("custom-pam")
        );
        assert_eq!(
            resolve_locker_pam_override(Some("   "), Some("cfg-pam")),
            Some("cfg-pam")
        );
        assert_eq!(resolve_locker_pam_override(None, None), None);
    }

    #[test]
    fn cli_parses_locker_mode_and_pam_service_flags() {
        let locker_cli = Cli::try_parse_from([
            "kylver-shell",
            "--locker",
            "--pam-service",
            "kylver-lock",
            "--no-watchers",
        ])
        .expect("parse locker flags");
        assert!(locker_cli.locker);
        assert_eq!(locker_cli.pam_service.as_deref(), Some("kylver-lock"));
        assert!(locker_cli.no_watchers);

        assert_pam_override_precedence();

        let (locker, resolved, media_runtime) = build_native_locker(&locker_cli);
        assert!(media_runtime.is_none());
        assert!(!resolved.is_empty());
        assert_eq!(locker.is_locked_reply(), "false");
    }

    #[test]
    fn sysfs_battery_reader_detects_laptop_battery_and_handles_desktop_absence() {
        let tmp = TempDir::new().expect("tempdir");
        let empty = read_sysfs_battery_snapshot_in(tmp.path());
        assert!(!empty.is_present);

        // AC adapter only -> still not a battery.
        let ac = tmp.path().join("AC0");
        std::fs::create_dir_all(&ac).expect("mkdir AC0");
        std::fs::write(ac.join("type"), "Mains\n").expect("write type");
        assert!(!read_sysfs_battery_snapshot_in(tmp.path()).is_present);

        // Laptop battery entry -> parsed cleanly.
        let bat = tmp.path().join("BAT0");
        std::fs::create_dir_all(&bat).expect("mkdir BAT0");
        std::fs::write(bat.join("type"), "Battery\n").expect("write type");
        std::fs::write(bat.join("capacity"), "74\n").expect("write capacity");
        std::fs::write(bat.join("status"), "Charging\n").expect("write status");
        let snap = read_sysfs_battery_snapshot_in(tmp.path());
        assert!(snap.is_present);
        assert!((snap.percentage - 74.0).abs() < 0.01);
        assert_eq!(snap.state, BatteryState::Charging);
    }

    #[test]
    fn floating_override_keeps_user_theme_variants_live() {
        let tmp = TempDir::new().expect("tempdir");
        let mut paths = ServicePaths::in_dir(tmp.path());
        let user = paths.shell_config.clone().expect("config");
        let _guard = apply_floating_override(&mut paths).expect("overlay");
        let hub = ServiceHub::with_paths(paths);
        let base = hub.apply_theme_preset("nord").expect("nord");
        std::fs::write(
            user,
            "[bar]\nfloating = false\n[theme_variants]\nnord = 'contrast'\n",
        )
        .expect("change variant");
        assert!(hub.reload_config().bar.floating);
        assert_ne!(hub.snapshot().theme.tokens.surface, base.tokens.surface);
    }

    #[cfg(debug_assertions)]
    #[test]
    fn build_service_hub_limits_primary_bar_to_offline_sessions() {
        use kylver_services::BarDisplayMode;

        let args = ["kylver-shell", "--offline-primary-bar"];
        assert!(Cli::try_parse_from(args).is_err());
        let cli = Cli::try_parse_from(["kylver-shell", "--no-watchers", "--offline-primary-bar"])
            .expect("offline primary bar");
        let (hub, guard) = build_service_hub(&cli).expect("offline hub");
        assert!(guard.is_none());
        assert_eq!(
            hub.reload_config().bar.display_mode,
            BarDisplayMode::Primary
        );
        let (default, _) = build_service_hub(&offline_cli(None)).expect("default offline hub");
        assert_eq!(
            default.snapshot().config.bar.display_mode,
            BarDisplayMode::All
        );
    }

    #[test]
    fn build_service_hub_honors_offline_and_floating_override() {
        let offline_cli = offline_cli(None);
        let (hub, guard) = build_service_hub(&offline_cli).expect("build offline hub");
        assert!(guard.is_none());
        assert!(!hub.snapshot().config.bar.floating);

        let floating_cli = Cli {
            floating: true,
            ..offline_cli
        };
        let (floating_hub, guard) =
            build_service_hub(&floating_cli).expect("build floating offline hub");
        let temp_path = guard
            .as_ref()
            .expect("floating override guard")
            .path()
            .to_path_buf();
        assert!(temp_path.is_file());
        assert!(floating_hub.snapshot().config.bar.floating);
        drop(floating_hub);
        drop(guard);
        assert!(!temp_path.exists());
    }

    #[test]
    fn build_shell_bundle_loads_extensions_and_isolates_broken_scripts() {
        let tmp = TempDir::new().expect("tempdir");

        // Good bar extension.
        let good_dir = tmp.path().join("good-clock");
        std::fs::create_dir_all(&good_dir).expect("mkdir good");
        std::fs::write(
            good_dir.join("manifest.toml"),
            r#"
id = "test.good"
name = "Good"
version = "0.1.0"
kinds = ["bar"]
"#,
        )
        .expect("write good manifest");
        std::fs::write(
            good_dir.join("init.luau"),
            r#"
local ext = {}
function ext.render_bar(_state, _ctx)
    return ui.text("OK")
end
return ext
"#,
        )
        .expect("write good script");

        // Broken extension with syntax error must be isolated without failing startup.
        let bad_dir = tmp.path().join("broken-ext");
        std::fs::create_dir_all(&bad_dir).expect("mkdir bad");
        std::fs::write(
            bad_dir.join("manifest.toml"),
            r#"
id = "test.broken"
name = "Broken"
version = "0.1.0"
kinds = ["bar"]
"#,
        )
        .expect("write bad manifest");
        std::fs::write(bad_dir.join("init.luau"), "this is not valid luau !!!").expect("bad");

        let cli = offline_cli(Some(tmp.path().to_path_buf()));
        let bundle = build_shell_bundle(&cli).expect("shell startup must survive broken extension");
        assert!(bundle.loaded_extension_count >= 1);
        assert!(bundle._ext_event_guard.is_some());
    }

    #[test]
    fn build_shell_bundle_attaches_bridge_before_init_so_startup_timers_use_host_runtime() {
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("init-timer");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "test.init-timer"
name = "Init Timer"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["timer", "fs"]
"#,
        )
        .expect("manifest");
        let marker_path = tmp.path().join("timer-id.txt");
        let marker_lua = marker_path.to_string_lossy().replace('\\', "/");
        std::fs::write(
            ext_dir.join("init.luau"),
            format!(
                r#"
local ext = {{}}
function ext.init()
    local tid = shell.timer.after_ms(50, "startup.tick")
    shell.fs.write_atomic("{marker_lua}", tid)
    return {{}}
end
return ext
"#
            ),
        )
        .expect("script");

        let cli = offline_cli(Some(tmp.path().to_path_buf()));
        let bundle = build_shell_bundle(&cli).expect("build bundle with init timer");
        assert_eq!(bundle.loaded_extension_count, 1);

        let timer_id = std::fs::read_to_string(&marker_path).expect("read recorded timer id");
        assert!(
            timer_id.starts_with("timer:test.init-timer:"),
            "init() timer must schedule on RealHostBridge, got `{timer_id}`"
        );
    }

    fn assert_common_builtin_panels(bundle: &ShellRuntimeBundle, label: &str) {
        for required in [
            TOOLTIP_SURFACE_ID,
            HDR_POPOVER_SURFACE_ID,
            OSD_HUD_SURFACE_ID,
            LUAU_MODAL_SURFACE_ID,
        ] {
            assert!(
                bundle.mounted_panel_ids.iter().any(|id| id == required),
                "{label} must mount `{required}`: {:?}",
                bundle.mounted_panel_ids
            );
        }
    }

    fn assert_default_panels(default_bundle: &ShellRuntimeBundle) {
        assert_common_builtin_panels(default_bundle, "default shell bundle");
        assert!(
            default_bundle
                .mounted_panel_ids
                .iter()
                .any(|id| id == LUAU_HUD_SURFACE_ID),
            "default shell bundle must mount `{LUAU_HUD_SURFACE_ID}`"
        );
        assert!(
            !default_bundle
                .mounted_panel_ids
                .iter()
                .any(|id| id == LUAU_PANEL_SURFACE_ID),
            "default shell bundle must not eagerly mount `{LUAU_PANEL_SURFACE_ID}` at startup"
        );
        assert!(
            default_bundle.host.has_luau_panel_factory(),
            "default shell bundle must register an ephemeral luau-panel factory"
        );
    }

    fn assert_bundled_extensions(default_bundle: &ShellRuntimeBundle) {
        assert!(
            default_bundle
                .loaded_extension_ids
                .iter()
                .any(|id| id == "kylver.menu-dialog"),
            "bundled `kylver.menu-dialog` must be discovered and active: {:?}",
            default_bundle.loaded_extension_ids
        );
    }

    fn assert_builtin_panels(no_ext_bundle: &ShellRuntimeBundle) {
        assert_common_builtin_panels(no_ext_bundle, "`--no-extensions` bundle");
        assert!(
            !no_ext_bundle
                .mounted_panel_ids
                .iter()
                .any(|id| id == LUAU_PANEL_SURFACE_ID || id == LUAU_HUD_SURFACE_ID),
            "`--no-extensions` bundle must not mount Luau panel/hud overlay surfaces"
        );
        assert!(
            !no_ext_bundle.host.has_luau_panel_factory(),
            "`--no-extensions` bundle must not register a luau-panel factory"
        );
    }

    #[test]
    fn build_shell_bundle_mounts_bar_tooltip_in_default_and_no_extensions_modes() {
        let bundled_extensions = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
        assert!(
            bundled_extensions.is_dir(),
            "expected bundled extensions directory at {}",
            bundled_extensions.display()
        );

        let default_cli = offline_cli(Some(bundled_extensions));
        let default_bundle =
            build_shell_bundle(&default_cli).expect("build default shell bundle with extensions");
        assert_default_panels(&default_bundle);
        assert_bundled_extensions(&default_bundle);
        assert!(!default_bundle.host.tooltips().is_visible());

        let no_ext_cli = offline_cli(None);
        let no_ext_bundle =
            build_shell_bundle(&no_ext_cli).expect("build --no-extensions shell bundle");
        assert_eq!(no_ext_bundle.loaded_extension_count, 0);
        assert!(no_ext_bundle.loaded_extension_ids.is_empty());
        assert_builtin_panels(&no_ext_bundle);
    }

    #[test]
    fn cli_parses_check_enabled_flag() {
        let cli =
            Cli::try_parse_from(["kylver-shell", "--check-enabled"]).expect("parse check-enabled");
        assert!(cli.check_enabled);
        assert!(!cli.locker);
    }

    #[test]
    fn startup_decision_resolves_check_enabled_and_daemon_modes() {
        let tmp = TempDir::new().expect("tempdir");
        let shell_toml = tmp.path().join("shell.toml");
        let kylver_toml = tmp.path().join("kylver.toml");
        let paths = [shell_toml.clone(), kylver_toml.clone()];

        let check_cli =
            Cli::try_parse_from(["kylver-shell", "--check-enabled"]).expect("parse check-enabled");
        let daemon_cli = Cli::try_parse_from(["kylver-shell"]).expect("parse daemon");

        assert_eq!(
            resolve_startup_decision_with(&check_cli, || resolve_shell_enabled(
                false, None, &paths
            )),
            StartupDecision::CheckEnabled { enabled: true }
        );
        assert_eq!(
            resolve_startup_decision_with(&daemon_cli, || resolve_shell_enabled(
                false, None, &paths
            )),
            StartupDecision::RunDaemon
        );

        std::fs::write(&shell_toml, "[shell]\nenabled = false\n").expect("write shell.toml");
        assert_eq!(
            resolve_startup_decision_with(&check_cli, || resolve_shell_enabled(
                false, None, &paths
            )),
            StartupDecision::CheckEnabled { enabled: false }
        );
        assert_eq!(
            resolve_startup_decision_with(&daemon_cli, || resolve_shell_enabled(
                false, None, &paths
            )),
            StartupDecision::ExitDisabled {
                reason: Some(ShellDisableReason::Config)
            }
        );

        std::fs::write(&kylver_toml, "[shell]\nenabled = true\n").expect("write kylver.toml");
        assert_eq!(
            resolve_startup_decision_with(&check_cli, || resolve_shell_enabled(
                false, None, &paths
            )),
            StartupDecision::CheckEnabled { enabled: true }
        );
        assert_eq!(
            resolve_startup_decision_with(&daemon_cli, || resolve_shell_enabled(
                false, None, &paths
            )),
            StartupDecision::RunDaemon
        );

        assert_eq!(
            resolve_startup_decision_with(&check_cli, || resolve_shell_enabled(
                false,
                Some("1"),
                &paths
            )),
            StartupDecision::CheckEnabled { enabled: false }
        );
        assert_eq!(
            resolve_startup_decision_with(&daemon_cli, || resolve_shell_enabled(
                false,
                Some("true"),
                &paths
            )),
            StartupDecision::ExitDisabled {
                reason: Some(ShellDisableReason::EnvVar)
            }
        );
    }

    #[test]
    fn startup_decision_locker_always_bypasses_config_and_env() {
        let locker_cli = Cli::try_parse_from(["kylver-shell", "--locker"]).expect("parse locker");
        let mut probed = false;
        let decision = resolve_startup_decision_with(&locker_cli, || {
            probed = true;
            (false, Some(ShellDisableReason::EnvVar))
        });
        assert_eq!(decision, StartupDecision::RunLocker);
        assert!(!probed, "--locker must bypass shell-enabled check entirely");

        let tmp = TempDir::new().expect("tempdir");
        let kylver_toml = tmp.path().join("kylver.toml");
        std::fs::write(&kylver_toml, "[shell]\nenabled = false\n").expect("write kylver.toml");
        let paths = [kylver_toml];
        assert_eq!(
            resolve_startup_decision_with(&locker_cli, || resolve_shell_enabled(
                false,
                Some("yes"),
                &paths
            )),
            StartupDecision::RunLocker
        );
    }

    #[test]
    fn disabled_startup_notifies_systemd_only_when_notify_socket_is_non_empty() {
        let mut sent = Vec::new();
        handle_disabled_startup(Some(ShellDisableReason::Config), None, |msg| {
            sent.push(msg.to_owned());
        });
        handle_disabled_startup(
            Some(ShellDisableReason::EnvVar),
            Some(OsStr::new("")),
            |msg| sent.push(msg.to_owned()),
        );
        assert!(sent.is_empty());

        handle_disabled_startup(
            Some(ShellDisableReason::Config),
            Some(OsStr::new("/run/user/1000/systemd/notify")),
            |msg| sent.push(msg.to_owned()),
        );
        assert_eq!(sent, vec!["kylver-shell disabled"]);
    }

    #[test]
    fn cli_parses_no_desktop_widgets_flag() {
        let parsed = Cli::try_parse_from(["kylver-shell", "--no-desktop-widgets"])
            .expect("parse --no-desktop-widgets");
        assert!(parsed.no_desktop_widgets);
        let default_cli = Cli::try_parse_from(["kylver-shell"]).expect("parse default cli");
        assert!(!default_cli.no_desktop_widgets);
    }
}
