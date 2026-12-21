// SPDX-License-Identifier: MIT

//! Thin binary entrypoint for the `kylver` Wayland compositor.

use std::path::PathBuf;

use clap::{Parser, ValueEnum};
use kylver_compositor::{BackendKind, CompositorConfig, FrameSchedulingMode, ShellOwnershipMode};
use kylver_core::Size;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliBackend {
    /// Auto-detect: `nested` if `WAYLAND_DISPLAY`/`DISPLAY` is set, otherwise bare-metal `drm`.
    Auto,
    /// Bare-metal Linux TTY backend (DRM/KMS + GBM + Vulkan/wgpu + Direct Scanout + libseat + libinput).
    Drm,
    /// Windowed nested development backend (winit + wgpu::Surface Stage B Vulkan pipeline).
    Nested,
    /// Headless Wayland server backend (no GPU or host display required).
    Headless,
}

impl From<CliBackend> for BackendKind {
    fn from(value: CliBackend) -> Self {
        match value {
            CliBackend::Auto => Self::detect_default(),
            CliBackend::Drm => Self::Drm,
            CliBackend::Nested => Self::Nested,
            CliBackend::Headless => Self::Headless,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliFrameScheduling {
    /// Late-latching VBlank-aligned frame scheduling (`next_vblank - render_margin`).
    Adaptive,
    /// Immediate frame submission without VBlank late-latch deferral.
    Immediate,
}

impl From<CliFrameScheduling> for FrameSchedulingMode {
    fn from(value: CliFrameScheduling) -> Self {
        match value {
            CliFrameScheduling::Adaptive => Self::Adaptive,
            CliFrameScheduling::Immediate => Self::Immediate,
        }
    }
}

#[derive(Debug, Parser)]
#[command(name = "kylver", version, about = "Kylver unified Wayland compositor")]
struct Cli {
    /// Execution backend to launch.
    #[arg(long, value_enum, default_value_t = CliBackend::Auto)]
    backend: CliBackend,

    /// Explicit WAYLAND_DISPLAY socket name (auto-assigned if omitted).
    #[arg(long)]
    socket: Option<String>,

    /// Initial logical output width in pixels.
    #[arg(long, default_value_t = 1440)]
    width: i32,

    /// Initial logical output height in pixels.
    #[arg(long, default_value_t = 900)]
    height: i32,

    /// Write the bound WAYLAND_DISPLAY socket name to this path once listening.
    #[arg(long)]
    ready_file: Option<PathBuf>,

    /// Explicit directory containing `.luau` layout plugins.
    #[arg(long)]
    layouts_dir: Option<PathBuf>,

    /// Explicit directory containing `.luau` workflow/keybind plugins.
    #[arg(long)]
    workflows_dir: Option<PathBuf>,

    /// Active layout plugin ID (defaults to `kylver.master`).
    #[arg(long)]
    layout: Option<String>,

    /// Explicit Unix domain socket path for `kylverctl` control IPC.
    #[arg(long)]
    control_socket: Option<PathBuf>,

    /// Disable automatic spawning of the out-of-process `kylver-shell` daemon.
    #[arg(long, default_value_t = false)]
    no_shell: bool,

    /// Run as a full login session entrypoint (display manager / TTY bootstrap via systemd or
    /// standalone in-process supervision).
    #[arg(long, default_value_t = false)]
    session: bool,

    /// Delegate `kylver-shell` lifecycle to `systemd --user` (`kylver-shell.service`) and
    /// authenticate external shell connections via `SO_PEERCRED` + `/proc/<pid>/exe`.
    #[arg(long, default_value_t = false, conflicts_with = "no_shell")]
    external_shell: bool,

    /// Explicit `kylver-shell` binary path used for both spawning and `SO_PEERCRED` canonical
    /// executable verification.
    #[arg(long)]
    shell_bin: Option<PathBuf>,

    #[arg(
        long,
        help = "Trusted executable for the dedicated broker readiness socket"
    )]
    broker_bin: Option<PathBuf>,

    /// Force standalone in-process session mode even when `systemd --user` is active.
    #[arg(long, default_value_t = false)]
    no_systemd: bool,

    /// Skip native Freedesktop XDG autostart execution during standalone `--session` startup.
    #[arg(long, default_value_t = false)]
    no_autostart: bool,

    /// Skip optional `gnome-keyring-daemon` unlock and environment probing during `--session`
    /// startup.
    #[arg(long, default_value_t = false)]
    no_keyring: bool,

    /// Override DRM frame scheduling mode (`adaptive` or `immediate`).
    #[arg(long, value_enum)]
    frame_scheduling: Option<CliFrameScheduling>,

    /// Override DRM late-latch render margin in microseconds (clamped to 500..=3000 µs).
    #[arg(long)]
    render_margin_us: Option<u32>,

    /// Publish session environment variables to the host's systemd and D-Bus activation
    /// environments in nested mode (restoring prior values on exit).
    #[arg(long, default_value_t = false)]
    publish_activation_env: bool,

    /// Optional command (and arguments) to spawn inside the compositor once ready.
    #[arg(last = true)]
    spawn: Vec<String>,
}

impl Cli {
    fn shell_ownership(&self) -> ShellOwnershipMode {
        if self.no_shell {
            ShellOwnershipMode::Disabled
        } else if self.external_shell {
            ShellOwnershipMode::ExternalSystemd
        } else {
            ShellOwnershipMode::CompositorOwned
        }
    }

    fn into_compositor_config(self) -> CompositorConfig {
        let shell_ownership = self.shell_ownership();
        CompositorConfig {
            backend: self.backend.into(),
            socket_name: self.socket,
            initial_size: Size::new(self.width, self.height),
            spawn_command: self.spawn,
            ready_file: self.ready_file,
            layouts_dir: self.layouts_dir,
            workflows_dir: self.workflows_dir,
            active_layout: self.layout,
            control_socket: self.control_socket,
            user_theme_path: None,
            keybinds_path: None,
            settings_socket_path: None,
            shell_ownership,
            shell_binary: self.shell_bin,
            broker_binary: self.broker_bin,
            session_mode: self.session,
            allow_systemd_session: !self.no_systemd,
            enable_autostart: self.session && !self.no_autostart,
            enable_keyring: self.session && !self.no_keyring,
            frame_scheduling: self.frame_scheduling.map(Into::into),
            render_margin_us: self.render_margin_us,
            publish_activation_env: self.publish_activation_env,
        }
    }
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| {
            EnvFilter::new("kylver=info,kylver_compositor=info,kylver_luau=info")
        }))
        .init();

    let cli = Cli::parse();
    kylver_compositor::rlimit::raise_nofile_rlimit();
    kylver_compositor::run(cli.into_compositor_config())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use clap::Parser;
    use kylver_compositor::{BackendKind, ShellOwnershipMode};

    use super::Cli;

    #[test]
    fn default_cli_uses_compositor_owned_shell_without_session_mode() {
        let cli = Cli::try_parse_from(["kylver", "--backend", "headless"])
            .expect("parse default CLI flags");
        let cfg = cli.into_compositor_config();
        assert_eq!(
            (
                cfg.backend,
                cfg.shell_ownership,
                cfg.shell_binary.as_deref(),
                cfg.session_mode,
                cfg.allow_systemd_session,
                cfg.enable_autostart,
                cfg.enable_keyring,
            ),
            (
                BackendKind::Headless,
                ShellOwnershipMode::CompositorOwned,
                None,
                false,
                true,
                false,
                false,
            )
        );
    }

    #[test]
    fn publish_activation_env_flag_opts_in_explicitly() {
        let default_headless = Cli::try_parse_from(["kylver", "--backend", "headless"])
            .expect("parse default headless CLI flags");
        assert!(
            !default_headless
                .into_compositor_config()
                .publish_activation_env
        );

        let default_nested = Cli::try_parse_from(["kylver", "--backend", "nested"])
            .expect("parse default nested CLI flags");
        assert!(
            !default_nested
                .into_compositor_config()
                .publish_activation_env
        );

        let opted_in =
            Cli::try_parse_from(["kylver", "--backend", "nested", "--publish-activation-env"])
                .expect("parse --publish-activation-env flag");
        assert!(opted_in.into_compositor_config().publish_activation_env);
    }

    #[test]
    fn external_shell_conflicts_with_no_shell() {
        let err = Cli::try_parse_from(["kylver", "--external-shell", "--no-shell"])
            .expect_err("--external-shell must conflict with --no-shell");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn external_shell_and_shell_bin_configure_external_systemd_mode() {
        let cli = Cli::try_parse_from([
            "kylver",
            "--backend",
            "headless",
            "--external-shell",
            "--shell-bin",
            "/usr/local/bin/kylver-shell",
        ])
        .expect("parse --external-shell and --shell-bin");
        let cfg = cli.into_compositor_config();
        assert_eq!(cfg.shell_ownership, ShellOwnershipMode::ExternalSystemd);
        assert_eq!(
            cfg.shell_binary,
            Some(PathBuf::from("/usr/local/bin/kylver-shell"))
        );
        assert!(!cfg.session_mode);
        assert!(!cfg.enable_autostart);
        assert!(!cfg.enable_keyring);
    }

    #[test]
    fn no_shell_sets_disabled_ownership() {
        let cli = Cli::try_parse_from(["kylver", "--backend", "headless", "--no-shell"])
            .expect("parse --no-shell");
        let cfg = cli.into_compositor_config();
        assert_eq!(cfg.shell_ownership, ShellOwnershipMode::Disabled);
    }

    #[test]
    fn session_flag_enables_session_defaults_and_honors_opt_out_flags() {
        let cli = Cli::try_parse_from(["kylver", "--session", "--backend", "headless"])
            .expect("parse --session defaults");
        let cfg = cli.into_compositor_config();
        assert!(cfg.session_mode);
        assert!(cfg.allow_systemd_session);
        assert!(cfg.enable_autostart);
        assert!(cfg.enable_keyring);
        assert_eq!(cfg.shell_ownership, ShellOwnershipMode::CompositorOwned);

        let standalone = Cli::try_parse_from([
            "kylver",
            "--session",
            "--backend",
            "headless",
            "--no-systemd",
            "--no-autostart",
            "--no-keyring",
        ])
        .expect("parse --session opt-out flags");
        let standalone_cfg = standalone.into_compositor_config();
        assert!(standalone_cfg.session_mode);
        assert!(!standalone_cfg.allow_systemd_session);
        assert!(!standalone_cfg.enable_autostart);
        assert!(!standalone_cfg.enable_keyring);
        assert_eq!(
            standalone_cfg.shell_ownership,
            ShellOwnershipMode::CompositorOwned
        );
    }

    #[test]
    fn frame_scheduling_cli_flags_populate_compositor_config_overrides() {
        let default_cli =
            Cli::try_parse_from(["kylver", "--backend", "drm"]).expect("parse default drm flags");
        let default_cfg = default_cli.into_compositor_config();
        assert_eq!(default_cfg.frame_scheduling, None);
        assert_eq!(default_cfg.render_margin_us, None);

        let explicit_cli = Cli::try_parse_from([
            "kylver",
            "--backend",
            "drm",
            "--frame-scheduling",
            "immediate",
            "--render-margin-us",
            "1200",
        ])
        .expect("parse explicit frame scheduling flags");
        let explicit_cfg = explicit_cli.into_compositor_config();
        assert_eq!(
            explicit_cfg.frame_scheduling,
            Some(kylver_compositor::FrameSchedulingMode::Immediate)
        );
        assert_eq!(explicit_cfg.render_margin_us, Some(1200));
    }
}
