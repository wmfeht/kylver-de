//! Thin binary entrypoint for the GPU-free out-of-process `kylver-shell` daemon.
//!
//! Connects to `kylver` over `WAYLAND_SOCKET` (trusted pre-authenticated descriptor) or
//! `WAYLAND_DISPLAY`, runs CPU-only Rune layouts (`FontSmoothing::Off`), and commits 128-byte
//! draw instances plus incremental `R8` glyph atlas rows over double-buffered `memfd` rings
//! without opening any GPU, Vulkan, or EGL device.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use clap::Parser;
use kylver_luau::{ExtensionManager, HostBridge};
use kylver_services::{
    BatterySnapshot, BatteryState, PamAuthenticator, ServiceHub, ServicePaths, ShellConfig,
    SystemPamAuthenticator, ThemeService,
};
#[cfg(test)]
use kylver_shell_core::PanelDriver;
use kylver_shell_core::{
    CAPTURE_HUD_SURFACE_ID, ComponentPanelDriver, DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH,
    DisplayCutouts, ExtensionEventGuard, ExtensionHotReloadGuard, LUAU_HUD_SURFACE_ID,
    LUAU_MODAL_SURFACE_ID, LUAU_PANEL_SURFACE_ID, LockRuntimeConfig, NOTIFICATION_TOAST_SURFACE_ID,
    NativeSessionLocker, RealHostBridge, ShellComponent, ShellDispatcher, ShellHost,
    SurfaceContext, TOOLTIP_SURFACE_ID, discover_bundled_extensions_dir,
    discover_user_extensions_dir, spawn_extension_hot_reload_with_bridge,
    sync_shell_config_to_extensions, wire_service_events_to_extensions,
};
use kylver_shell_ui::{
    CaptureHudSurface, CaptureOverlay, LuauBarExtensions, LuauHudSurface, LuauModalSurface,
    LuauPanelSurface, NotificationToastSurface, StartMenu, TooltipSurface, ZoneIndicatorsHook,
    lock_screen_font_setup, lock_screen_view, status_bar_factory_with_zone_indicators_and_anchors,
};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

static TEMP_CONFIG_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Command-line flags for the `kylver-shell` out-of-process desktop shell daemon.
#[derive(Debug, Clone, PartialEq, Eq, Parser)]
#[command(
    name = "kylver-shell",
    version,
    about = "Kylver out-of-process GPU-free desktop shell daemon"
)]
struct Cli {
    /// Run as the standalone GPU-free native Wayland `ext-session-lock-v1` + PAM screen locker
    /// without mounting desktop bars, launcher, or Luau extensions.
    #[arg(long, default_value_t = false)]
    locker: bool,

    /// Explicit Linux-PAM service name override used in `--locker` mode (defaults to
    /// `[lock].pam_service` from `shell.toml`, then `kylver-lock`, then `login`).
    #[arg(long, value_name = "SERVICE")]
    pam_service: Option<String>,

    /// Force floating status bar mode (inset from monitor edges without an exclusive zone).
    #[arg(long, default_value_t = false)]
    floating: bool,

    /// Run completely offline without reading host XDG config/app directories or spawning
    /// filesystem/D-Bus watchers (ideal for isolated or headless test runs).
    #[arg(long, default_value_t = false)]
    no_watchers: bool,

    /// Explicit JSON file describing per-connector display cutouts / notches.
    #[arg(long, value_name = "PATH")]
    cutouts: Option<PathBuf>,

    /// Explicit directory containing bundled Luau shell extensions (overrides discovery).
    #[arg(long, value_name = "PATH")]
    extensions_dir: Option<PathBuf>,

    /// Disable Luau shell extensions completely and render only built-in Rust chrome.
    #[arg(long, default_value_t = false)]
    no_extensions: bool,
}

/// RAII temporary `shell.toml` file used to apply a CLI `--floating` override without mutating
/// the user's real `~/.config/kylver/shell.toml`.
struct TempConfigGuard {
    path: PathBuf,
}

impl TempConfigGuard {
    fn write_floating_override(no_watchers: bool) -> Result<Self> {
        let mut cfg = if no_watchers {
            ShellConfig::default()
        } else {
            ShellConfig::load_default()
        };
        cfg.bar.floating = true;

        let seq = TEMP_CONFIG_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "kylver-shell-floating-{}-{seq}.toml",
            std::process::id()
        ));
        cfg.save_atomic(&path).with_context(|| {
            format!(
                "failed to write temporary floating shell config at {}",
                path.display()
            )
        })?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempConfigGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Keeps shell host, service hub, temp config, and Luau extension lifecycle guards alive together.
struct ShellRuntimeBundle {
    host: ShellHost,
    _temp_cfg_guard: Option<TempConfigGuard>,
    _ext_event_guard: Option<ExtensionEventGuard>,
    _ext_hot_reload_guard: Option<ExtensionHotReloadGuard>,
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

fn build_service_hub(cli: &Cli) -> Result<(ServiceHub, Option<TempConfigGuard>)> {
    if cli.floating {
        let guard = TempConfigGuard::write_floating_override(cli.no_watchers)?;
        let mut paths = if cli.no_watchers {
            ServicePaths::offline()
        } else {
            ServicePaths::live()
        };
        paths.shell_config = Some(guard.path().to_path_buf());
        let hub = ServiceHub::with_paths(paths);
        if !cli.no_watchers {
            hub.start_background_watchers();
            hub.start_session_services();
        }
        return Ok((hub, Some(guard)));
    }

    if cli.no_watchers {
        Ok((ServiceHub::offline(), None))
    } else {
        let hub = ServiceHub::new();
        hub.start_background_watchers();
        hub.start_session_services();
        Ok((hub, None))
    }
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

fn mount_component(
    host: &mut ShellHost,
    component: Box<dyn ShellComponent>,
    panel_id: &str,
    hub: &ServiceHub,
    dispatcher: &ShellDispatcher,
) -> Result<()> {
    let ctx = overlay_surface_context(panel_id, hub, component.spec().initially_visible);
    let driver = ComponentPanelDriver::new(component, ctx, dispatcher.clone())
        .with_context(|| format!("failed to initialize `{panel_id}` panel runtime"))?;
    host.register_panel(Box::new(driver));
    Ok(())
}

fn build_shell_bundle(cli: &Cli) -> Result<ShellRuntimeBundle> {
    let (hub, temp_cfg_guard) = build_service_hub(cli)?;
    let cutouts = load_cutouts(cli.cutouts.as_deref(), cli.no_watchers)?;

    let launcher = StartMenu::from_snapshot(&hub.snapshot())
        .into_panel_driver()
        .context("failed to initialize Start Menu panel runtime")?;
    #[cfg(test)]
    let mut mounted_panel_ids = vec![launcher.spec().panel_id.clone()];

    let mut host = ShellHost::new(hub.clone())
        .with_cutouts(cutouts.clone())
        .with_panel(launcher);

    let dispatcher = host.dispatcher();

    // Always mount the live notification toast overlay alongside built-in shell surfaces.
    mount_component(
        &mut host,
        Box::new(NotificationToastSurface::new(hub.clone())),
        NOTIFICATION_TOAST_SURFACE_ID,
        &hub,
        &dispatcher,
    )?;
    #[cfg(test)]
    mounted_panel_ids.push(NOTIFICATION_TOAST_SURFACE_ID.to_owned());

    // Mount the interactive screen/video capture overlay and click-through recording border HUD.
    let capture_overlay = CaptureOverlay::new(dispatcher.clone())
        .context("failed to initialize capture overlay panel runtime")?;
    #[cfg(test)]
    mounted_panel_ids.push(capture_overlay.spec().panel_id.clone());
    host.register_panel(Box::new(capture_overlay));
    mount_component(
        &mut host,
        Box::new(CaptureHudSurface::new()),
        CAPTURE_HUD_SURFACE_ID,
        &hub,
        &dispatcher,
    )?;
    #[cfg(test)]
    mounted_panel_ids.push(CAPTURE_HUD_SURFACE_ID.to_owned());

    // Always mount the click-through floating tooltip surface outside `--no-extensions` so
    // built-in StatusBar buttons always have live floating tooltips.
    let tooltips = host.tooltips();
    mount_component(
        &mut host,
        Box::new(TooltipSurface::new(tooltips)),
        TOOLTIP_SURFACE_ID,
        &hub,
        &dispatcher,
    )?;
    #[cfg(test)]
    mounted_panel_ids.push(TOOLTIP_SURFACE_ID.to_owned());

    let mut zone_indicators: Option<ZoneIndicatorsHook> = None;
    let mut ext_event_guard = None;
    let mut ext_hot_reload_guard = None;
    let mut loaded_extension_count = 0usize;
    #[cfg(test)]
    let mut loaded_extension_ids: Vec<String> = Vec::new();

    if !cli.no_extensions {
        let bundled_dir = cli
            .extensions_dir
            .clone()
            .filter(|p| p.is_dir())
            .or_else(|| {
                if cli.extensions_dir.is_some() {
                    None
                } else {
                    discover_bundled_extensions_dir()
                }
            });
        let user_dir = if cli.no_watchers {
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

        if bundled_dir.is_some() || user_dir.is_some() {
            let bridge = Arc::new(
                RealHostBridge::new(hub.clone(), dispatcher.clone(), host.popups())
                    .with_active_modal(host.active_modal())
                    .with_bar_anchors(host.bar_anchors())
                    .with_offline_io_sandbox(cli.no_watchers),
            );

            let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
                Arc::clone(&bridge) as Arc<dyn HostBridge>,
                bundled_dir.clone(),
                user_dir.clone(),
            )));
            // Attach ExtensionManager BEFORE discover_and_load so extension `init()` callbacks
            // that schedule host timers (e.g. `shell.timer.*`) or inspect modal specs see a live
            // bridge rather than falling back to the un-ticked local queue.
            bridge.attach_extensions(&ext_mgr);

            {
                let mut mgr = ext_mgr
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let load_errors = mgr.discover_and_load();
                for err in load_errors {
                    warn!(error = %err, "isolated Luau extension load error");
                }
                let _ = sync_shell_config_to_extensions(&mut mgr, &hub.snapshot().config);
                let loaded = mgr.list_extensions();
                loaded_extension_count = loaded.len();
                #[cfg(test)]
                {
                    loaded_extension_ids = loaded
                        .into_iter()
                        .filter(|ext| ext.status == kylver_luau::ExtensionStatus::Active)
                        .map(|ext| ext.id)
                        .collect();
                }
                bridge.refresh_modal_cache_from(&mgr);
            }

            host.set_extensions(Arc::clone(&ext_mgr));
            host.attach_polkit_auto_modal();
            host.attach_portal_picker_auto_modal();

            ext_event_guard = Some(wire_service_events_to_extensions(
                &hub,
                Arc::clone(&ext_mgr),
                dispatcher.clone(),
            ));

            if !cli.no_watchers {
                let mut watch_roots = Vec::new();
                if let Some(dir) = bundled_dir {
                    watch_roots.push(dir);
                }
                if let Some(dir) = user_dir {
                    watch_roots.push(dir);
                }
                if !watch_roots.is_empty() {
                    match spawn_extension_hot_reload_with_bridge(
                        Arc::clone(&ext_mgr),
                        watch_roots,
                        dispatcher.clone(),
                        Some(Arc::clone(&bridge)),
                    ) {
                        Ok(guard) => ext_hot_reload_guard = Some(guard),
                        Err(err) => {
                            warn!(error = %err, "failed to start Luau extension hot-reload watcher");
                        }
                    }
                }
            }

            let popups = host.popups();
            let bar_anchors = host.bar_anchors();
            let active_modal = host.active_modal();
            let bar_exts = LuauBarExtensions::new(
                Arc::clone(&ext_mgr),
                Arc::clone(&bar_anchors),
                dispatcher.clone(),
            );
            zone_indicators = Some(bar_exts.zone_indicators_hook());

            mount_component(
                &mut host,
                Box::new(LuauPanelSurface::new(
                    Arc::clone(&ext_mgr),
                    popups,
                    bar_anchors,
                    dispatcher.clone(),
                )),
                LUAU_PANEL_SURFACE_ID,
                &hub,
                &dispatcher,
            )?;
            #[cfg(test)]
            mounted_panel_ids.push(LUAU_PANEL_SURFACE_ID.to_owned());
            mount_component(
                &mut host,
                Box::new(LuauModalSurface::new(
                    Arc::clone(&ext_mgr),
                    active_modal,
                    dispatcher.clone(),
                )),
                LUAU_MODAL_SURFACE_ID,
                &hub,
                &dispatcher,
            )?;
            #[cfg(test)]
            mounted_panel_ids.push(LUAU_MODAL_SURFACE_ID.to_owned());
            mount_component(
                &mut host,
                Box::new(LuauHudSurface::new(
                    Arc::clone(&ext_mgr),
                    dispatcher.clone(),
                )),
                LUAU_HUD_SURFACE_ID,
                &hub,
                &dispatcher,
            )?;
            #[cfg(test)]
            mounted_panel_ids.push(LUAU_HUD_SURFACE_ID.to_owned());
        }
    }

    let bar_anchors = host.bar_anchors();
    let host = host.with_bar_factory(status_bar_factory_with_zone_indicators_and_anchors(
        hub,
        cutouts,
        zone_indicators,
        Some(bar_anchors),
    ));

    Ok(ShellRuntimeBundle {
        host,
        _temp_cfg_guard: temp_cfg_guard,
        _ext_event_guard: ext_event_guard,
        _ext_hot_reload_guard: ext_hot_reload_guard,
        loaded_extension_count,
        #[cfg(test)]
        mounted_panel_ids,
        #[cfg(test)]
        loaded_extension_ids,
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

fn build_native_locker(cli: &Cli) -> (NativeSessionLocker, String) {
    let shell_cfg = if cli.no_watchers {
        ShellConfig::default()
    } else {
        ShellConfig::load_default()
    };
    let theme_tokens = if cli.no_watchers {
        ThemeService::offline().snapshot().tokens
    } else {
        ThemeService::load_default().snapshot().tokens
    };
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

    let runtime_cfg = LockRuntimeConfig::from_system(theme_tokens, shell_cfg.lock, battery, None)
        .with_decoration(decoration);
    let locker = NativeSessionLocker::with_authenticator(authenticator, runtime_cfg)
        .with_view(lock_screen_view)
        .with_font_setup(lock_screen_font_setup());

    (locker, resolved_pam)
}

fn main() -> Result<()> {
    init_tracing();

    let cli = Cli::parse();
    if cli.locker {
        let (locker, pam_service) = build_native_locker(&cli);
        info!(
            pam_service = %pam_service,
            no_watchers = cli.no_watchers,
            "starting GPU-free kylver-shell --locker"
        );
        return locker
            .run()
            .context("kylver-shell --locker exited with error");
    }

    let bundle = build_shell_bundle(&cli)?;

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
        ..
    } = bundle;

    host.run()
        .context("kylver-shell event loop exited with error")
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn cli_parses_default_and_explicit_daemon_flags() {
        let defaults = Cli::try_parse_from(["kylver-shell"]).expect("parse defaults");
        assert!(!defaults.locker);
        assert_eq!(defaults.pam_service, None);
        assert!(!defaults.floating);
        assert!(!defaults.no_watchers);
        assert_eq!(defaults.cutouts, None);
        assert_eq!(defaults.extensions_dir, None);
        assert!(!defaults.no_extensions);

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
        assert_eq!(custom.cutouts, Some(PathBuf::from("/tmp/cutouts.json")));
        assert_eq!(
            custom.extensions_dir,
            Some(PathBuf::from("/tmp/kylver-ext"))
        );
        assert!(custom.no_extensions);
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

        assert_eq!(
            resolve_locker_pam_override(Some("  custom-pam  "), Some("cfg-pam")),
            Some("custom-pam")
        );
        assert_eq!(
            resolve_locker_pam_override(Some("   "), Some("cfg-pam")),
            Some("cfg-pam")
        );
        assert_eq!(resolve_locker_pam_override(None, None), None);

        let (locker, resolved) = build_native_locker(&locker_cli);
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
    fn build_service_hub_honors_offline_and_floating_override() {
        let offline_cli = Cli {
            locker: false,
            pam_service: None,
            floating: false,
            no_watchers: true,
            cutouts: None,
            extensions_dir: None,
            no_extensions: true,
        };
        let (hub, guard) = build_service_hub(&offline_cli).expect("build offline hub");
        assert!(guard.is_none());
        assert!(!hub.snapshot().config.bar.floating);

        let floating_cli = Cli {
            locker: false,
            pam_service: None,
            floating: true,
            no_watchers: true,
            cutouts: None,
            extensions_dir: None,
            no_extensions: true,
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

        let cli = Cli {
            locker: false,
            pam_service: None,
            floating: false,
            no_watchers: true,
            cutouts: None,
            extensions_dir: Some(tmp.path().to_path_buf()),
            no_extensions: false,
        };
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

        let cli = Cli {
            locker: false,
            pam_service: None,
            floating: false,
            no_watchers: true,
            cutouts: None,
            extensions_dir: Some(tmp.path().to_path_buf()),
            no_extensions: false,
        };
        let bundle = build_shell_bundle(&cli).expect("build bundle with init timer");
        assert_eq!(bundle.loaded_extension_count, 1);

        let timer_id = std::fs::read_to_string(&marker_path).expect("read recorded timer id");
        assert!(
            timer_id.starts_with("timer:test.init-timer:"),
            "init() timer must schedule on RealHostBridge, got `{timer_id}`"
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

        let default_cli = Cli {
            locker: false,
            pam_service: None,
            floating: false,
            no_watchers: true,
            cutouts: None,
            extensions_dir: Some(bundled_extensions),
            no_extensions: false,
        };
        let default_bundle =
            build_shell_bundle(&default_cli).expect("build default shell bundle with extensions");
        assert!(
            default_bundle
                .mounted_panel_ids
                .iter()
                .any(|id| id == TOOLTIP_SURFACE_ID),
            "default shell bundle must mount `{TOOLTIP_SURFACE_ID}`: {:?}",
            default_bundle.mounted_panel_ids
        );
        assert!(
            default_bundle
                .mounted_panel_ids
                .iter()
                .any(|id| id == LUAU_MODAL_SURFACE_ID),
            "default shell bundle must mount `{LUAU_MODAL_SURFACE_ID}`"
        );
        assert!(
            default_bundle
                .mounted_panel_ids
                .iter()
                .any(|id| id == LUAU_HUD_SURFACE_ID),
            "default shell bundle must mount `{LUAU_HUD_SURFACE_ID}`"
        );
        assert!(
            default_bundle
                .loaded_extension_ids
                .iter()
                .any(|id| id == "kylver.menu-dialog"),
            "bundled `kylver.menu-dialog` must be discovered and active: {:?}",
            default_bundle.loaded_extension_ids
        );
        assert!(
            default_bundle
                .loaded_extension_ids
                .iter()
                .any(|id| id == "kylver.osd"),
            "bundled `kylver.osd` must be discovered and active: {:?}",
            default_bundle.loaded_extension_ids
        );
        assert!(!default_bundle.host.tooltips().is_visible());

        let no_ext_cli = Cli {
            locker: false,
            pam_service: None,
            floating: false,
            no_watchers: true,
            cutouts: None,
            extensions_dir: None,
            no_extensions: true,
        };
        let no_ext_bundle =
            build_shell_bundle(&no_ext_cli).expect("build --no-extensions shell bundle");
        assert_eq!(no_ext_bundle.loaded_extension_count, 0);
        assert!(no_ext_bundle.loaded_extension_ids.is_empty());
        assert!(
            no_ext_bundle
                .mounted_panel_ids
                .iter()
                .any(|id| id == TOOLTIP_SURFACE_ID),
            "`--no-extensions` bundle must STILL mount `{TOOLTIP_SURFACE_ID}`: {:?}",
            no_ext_bundle.mounted_panel_ids
        );
        assert!(
            !no_ext_bundle
                .mounted_panel_ids
                .iter()
                .any(|id| id == LUAU_MODAL_SURFACE_ID || id == LUAU_HUD_SURFACE_ID),
            "`--no-extensions` bundle must not mount Luau overlay surfaces"
        );
    }
}
