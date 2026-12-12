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
use kylver_services::{ServiceHub, ServicePaths, ShellConfig};
use kylver_shell_core::{
    CAPTURE_HUD_SURFACE_ID, ComponentPanelDriver, DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH,
    DisplayCutouts, ExtensionEventGuard, ExtensionHotReloadGuard, LUAU_HUD_SURFACE_ID,
    LUAU_MODAL_SURFACE_ID, LUAU_PANEL_SURFACE_ID, NOTIFICATION_TOAST_SURFACE_ID, RealHostBridge,
    ShellComponent, ShellDispatcher, ShellHost, SurfaceContext, discover_bundled_extensions_dir,
    discover_user_extensions_dir, spawn_extension_hot_reload_with_bridge, sync_extensions_config,
    wire_service_events_to_extensions,
};
use kylver_shell_ui::{
    CaptureHudSurface, CaptureOverlay, LuauBarExtensions, LuauHudSurface, LuauModalSurface,
    LuauPanelSurface, NotificationToastSurface, StartMenu, ZoneIndicatorsHook,
    status_bar_factory_with_zone_indicators,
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

    let launcher = StartMenu::new()
        .into_panel_driver()
        .context("failed to initialize Start Menu panel runtime")?;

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

    // Mount the interactive screen/video capture overlay and click-through recording border HUD.
    let capture_overlay = CaptureOverlay::new(dispatcher.clone())
        .context("failed to initialize capture overlay panel runtime")?;
    host.register_panel(Box::new(capture_overlay));
    mount_component(
        &mut host,
        Box::new(CaptureHudSurface::new()),
        CAPTURE_HUD_SURFACE_ID,
        &hub,
        &dispatcher,
    )?;

    let mut zone_indicators: Option<ZoneIndicatorsHook> = None;
    let mut ext_event_guard = None;
    let mut ext_hot_reload_guard = None;
    let mut loaded_extension_count = 0usize;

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
                let _ = sync_extensions_config(&mut mgr, &hub.snapshot().config.extensions);
                loaded_extension_count = mgr.list_extensions().len();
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
        }
    }

    let host = host.with_bar_factory(status_bar_factory_with_zone_indicators(
        hub,
        cutouts,
        zone_indicators,
    ));

    Ok(ShellRuntimeBundle {
        host,
        _temp_cfg_guard: temp_cfg_guard,
        _ext_event_guard: ext_event_guard,
        _ext_hot_reload_guard: ext_hot_reload_guard,
        loaded_extension_count,
    })
}

fn main() -> Result<()> {
    init_tracing();

    let cli = Cli::parse();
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
    fn build_service_hub_honors_offline_and_floating_override() {
        let offline_cli = Cli {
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
}
