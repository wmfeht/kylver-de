//! Thin binary entrypoint for the GPU-free out-of-process `kylver-shell` daemon.
//!
//! Connects to `kylver` over `WAYLAND_SOCKET` (trusted pre-authenticated descriptor) or
//! `WAYLAND_DISPLAY`, runs CPU-only Rune layouts (`FontSmoothing::Off`), and commits 128-byte
//! draw instances plus incremental `R8` glyph atlas rows over double-buffered `memfd` rings
//! without opening any GPU, Vulkan, or EGL device.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use clap::Parser;
use kylver_services::{ServiceHub, ServicePaths, ShellConfig};
use kylver_shell_core::{DisplayCutouts, ShellHost};
use kylver_shell_ui::{StartMenu, status_bar_factory};
use tracing::info;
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
    /// filesystem watchers (ideal for isolated or headless test runs).
    #[arg(long, default_value_t = false)]
    no_watchers: bool,

    /// Explicit JSON file describing per-connector display cutouts / notches.
    #[arg(long, value_name = "PATH")]
    cutouts: Option<PathBuf>,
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

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(
            "kylver_shell=info,kylver_shell_core=info,kylver_shell_ui=info,kylver_services=info",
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
        }
        return Ok((hub, Some(guard)));
    }

    if cli.no_watchers {
        Ok((ServiceHub::offline(), None))
    } else {
        let hub = ServiceHub::new();
        hub.start_background_watchers();
        Ok((hub, None))
    }
}

fn main() -> Result<()> {
    init_tracing();

    let cli = Cli::parse();
    let (hub, _temp_cfg_guard) = build_service_hub(&cli)?;
    let cutouts = load_cutouts(cli.cutouts.as_deref(), cli.no_watchers)?;

    let launcher = StartMenu::new()
        .into_panel_driver()
        .context("failed to initialize Start Menu panel runtime")?;

    info!(
        floating = cli.floating,
        no_watchers = cli.no_watchers,
        cutout_count = cutouts.len(),
        "starting GPU-free kylver-shell daemon"
    );

    let host = ShellHost::new(hub.clone())
        .with_cutouts(cutouts.clone())
        .with_bar_factory(status_bar_factory(hub, cutouts))
        .with_panel(launcher);

    host.run()
        .context("kylver-shell event loop exited with error")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_default_and_explicit_daemon_flags() {
        let defaults = Cli::try_parse_from(["kylver-shell"]).expect("parse defaults");
        assert!(!defaults.floating);
        assert!(!defaults.no_watchers);
        assert_eq!(defaults.cutouts, None);

        let custom = Cli::try_parse_from([
            "kylver-shell",
            "--floating",
            "--no-watchers",
            "--cutouts",
            "/tmp/cutouts.json",
        ])
        .expect("parse custom flags");
        assert!(custom.floating);
        assert!(custom.no_watchers);
        assert_eq!(custom.cutouts, Some(PathBuf::from("/tmp/cutouts.json")));
    }

    #[test]
    fn build_service_hub_honors_offline_and_floating_override() {
        let offline_cli = Cli {
            floating: false,
            no_watchers: true,
            cutouts: None,
        };
        let (hub, guard) = build_service_hub(&offline_cli).expect("build offline hub");
        assert!(guard.is_none());
        assert!(!hub.snapshot().config.bar.floating);

        let floating_cli = Cli {
            floating: true,
            no_watchers: true,
            cutouts: None,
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
}
