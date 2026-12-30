// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use clap::{Parser, ValueEnum};
use kylver_compositor::{
    BackendKind, CompositorConfig, FrameSchedulingMode, NO_SHELL_ENV_VAR, ShellDisableReason,
    ShellOwnershipMode, default_shell_process_config_paths, resolve_shell_enabled,
};
use kylver_core::Size;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliBackend {
    Auto,
    Drm,
    Nested,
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
    Adaptive,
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
    #[arg(long, value_enum, default_value_t = CliBackend::Auto)]
    backend: CliBackend,

    #[arg(long)]
    socket: Option<String>,

    #[arg(long, default_value_t = 1440)]
    width: i32,

    #[arg(long, default_value_t = 900)]
    height: i32,

    #[arg(long)]
    ready_file: Option<PathBuf>,

    #[arg(long)]
    layouts_dir: Option<PathBuf>,

    #[arg(long)]
    workflows_dir: Option<PathBuf>,

    #[arg(long)]
    layout: Option<String>,

    #[arg(long)]
    control_socket: Option<PathBuf>,

    #[arg(long, default_value_t = false)]
    no_shell: bool,

    #[arg(long, default_value_t = false)]
    session: bool,

    #[arg(long, default_value_t = false, conflicts_with = "no_shell")]
    external_shell: bool,

    #[arg(long)]
    shell_bin: Option<PathBuf>,

    #[arg(
        long,
        help = "Trusted executable for the dedicated broker readiness socket"
    )]
    broker_bin: Option<PathBuf>,

    #[arg(long, default_value_t = false)]
    no_systemd: bool,

    #[arg(long, default_value_t = false)]
    no_autostart: bool,

    #[arg(long, default_value_t = false)]
    no_keyring: bool,

    #[arg(long, value_enum)]
    frame_scheduling: Option<CliFrameScheduling>,

    #[arg(long)]
    render_margin_us: Option<u32>,

    #[arg(long, default_value_t = false)]
    publish_activation_env: bool,

    #[arg(long)]
    primary_gpu: Option<String>,

    #[arg(long)]
    drm_devices: Vec<String>,

    #[arg(last = true)]
    spawn: Vec<String>,
}

impl Cli {
    fn resolve_shell_config(
        &self,
        env_no_shell: Option<&str>,
        config_paths: &[PathBuf],
    ) -> (
        ShellOwnershipMode,
        ShellOwnershipMode,
        Option<ShellDisableReason>,
    ) {
        let base_shell_ownership = if self.external_shell {
            ShellOwnershipMode::ExternalSystemd
        } else {
            ShellOwnershipMode::CompositorOwned
        };
        let (enabled, disable_reason) =
            resolve_shell_enabled(self.no_shell, env_no_shell, config_paths);
        let shell_ownership = if enabled {
            base_shell_ownership
        } else {
            ShellOwnershipMode::Disabled
        };
        (base_shell_ownership, shell_ownership, disable_reason)
    }

    fn into_compositor_config(self) -> CompositorConfig {
        let env_primary = std::env::var("KYLVER_PRIMARY_GPU").ok();
        let env_devices = std::env::var("KYLVER_DRM_DEVICES").ok();
        let env_no_shell = std::env::var(NO_SHELL_ENV_VAR).ok();
        let config_paths = default_shell_process_config_paths();
        self.into_compositor_config_with_inputs(
            env_primary.as_deref(),
            env_devices.as_deref(),
            env_no_shell.as_deref(),
            &config_paths,
        )
    }

    #[cfg(test)]
    fn into_compositor_config_with_env(
        self,
        env_primary_gpu: Option<&str>,
        env_drm_devices: Option<&str>,
    ) -> CompositorConfig {
        self.into_compositor_config_with_inputs(env_primary_gpu, env_drm_devices, None, &[])
    }

    fn into_compositor_config_with_inputs(
        self,
        env_primary_gpu: Option<&str>,
        env_drm_devices: Option<&str>,
        env_no_shell: Option<&str>,
        config_paths: &[PathBuf],
    ) -> CompositorConfig {
        let (base_shell_ownership, shell_ownership, shell_disable_reason) =
            self.resolve_shell_config(env_no_shell, config_paths);
        let primary_gpu = resolve_primary_gpu_override(self.primary_gpu, env_primary_gpu);
        let (drm_devices, env_drm_devices) =
            resolve_drm_devices_override(self.drm_devices, env_drm_devices);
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
            base_shell_ownership,
            shell_disable_reason,
            shell_binary: self.shell_bin,
            broker_binary: self.broker_bin,
            session_mode: self.session,
            allow_systemd_session: !self.no_systemd,
            enable_autostart: self.session && !self.no_autostart,
            enable_keyring: self.session && !self.no_keyring,
            frame_scheduling: self.frame_scheduling.map(Into::into),
            render_margin_us: self.render_margin_us,
            publish_activation_env: self.publish_activation_env,
            primary_gpu,
            drm_devices,
            env_drm_devices,
        }
    }
}

fn resolve_primary_gpu_override(cli: Option<String>, env_val: Option<&str>) -> Option<String> {
    let from_cli = cli.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    if from_cli.is_some() {
        return from_cli;
    }
    env_val
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn resolve_drm_devices_override(
    cli: Vec<String>,
    env_val: Option<&str>,
) -> (Vec<String>, Option<String>) {
    let from_cli: Vec<String> = cli
        .into_iter()
        .flat_map(|s| kylver_core::parse_drm_devices_env(&s))
        .collect();
    if !from_cli.is_empty() {
        return (from_cli, None);
    }
    let from_env = env_val
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    (Vec::new(), from_env)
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
        let cfg = cli.into_compositor_config_with_inputs(None, None, None, &[]);
        assert_eq!(cfg.shell_ownership, ShellOwnershipMode::Disabled);
        assert_eq!(
            cfg.base_shell_ownership,
            ShellOwnershipMode::CompositorOwned
        );
        assert_eq!(
            cfg.shell_disable_reason,
            Some(kylver_compositor::ShellDisableReason::CliFlag)
        );
    }

    #[test]
    fn shell_ownership_precedence_preserves_base_and_reason() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("kylver-cli-prec-{unique}"));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let shell_toml = dir.join("shell.toml");
        let kylver_toml = dir.join("kylver.toml");
        let paths = [shell_toml.clone(), kylver_toml.clone()];

        std::fs::write(&shell_toml, "[shell]\nenabled = false\n").expect("write shell.toml");
        let cfg_over_ext = Cli::try_parse_from(["kylver", "--external-shell"])
            .expect("parse")
            .into_compositor_config_with_inputs(None, None, None, &paths);
        assert_eq!(cfg_over_ext.shell_ownership, ShellOwnershipMode::Disabled);
        assert_eq!(
            cfg_over_ext.base_shell_ownership,
            ShellOwnershipMode::ExternalSystemd
        );
        assert_eq!(
            cfg_over_ext.shell_disable_reason,
            Some(kylver_compositor::ShellDisableReason::Config)
        );

        std::fs::write(&kylver_toml, "[shell]\nenabled = true\n").expect("write kylver.toml");
        let kylver_reenables = Cli::try_parse_from(["kylver", "--external-shell"])
            .expect("parse")
            .into_compositor_config_with_inputs(None, None, None, &paths);
        assert_eq!(
            kylver_reenables.shell_ownership,
            ShellOwnershipMode::ExternalSystemd
        );
        assert_eq!(
            kylver_reenables.base_shell_ownership,
            ShellOwnershipMode::ExternalSystemd
        );
        assert_eq!(kylver_reenables.shell_disable_reason, None);

        let env_wins = Cli::try_parse_from(["kylver", "--external-shell"])
            .expect("parse")
            .into_compositor_config_with_inputs(None, None, Some("true"), &paths);
        assert_eq!(env_wins.shell_ownership, ShellOwnershipMode::Disabled);
        assert_eq!(
            env_wins.base_shell_ownership,
            ShellOwnershipMode::ExternalSystemd
        );
        assert_eq!(
            env_wins.shell_disable_reason,
            Some(kylver_compositor::ShellDisableReason::EnvVar)
        );

        std::fs::write(&kylver_toml, "[shell]\nenabled = false\n").expect("write kylver.toml");
        let cli_wins = Cli::try_parse_from(["kylver", "--no-shell"])
            .expect("parse")
            .into_compositor_config_with_inputs(None, None, Some("1"), &paths);
        assert_eq!(cli_wins.shell_ownership, ShellOwnershipMode::Disabled);
        assert_eq!(
            cli_wins.base_shell_ownership,
            ShellOwnershipMode::CompositorOwned
        );
        assert_eq!(
            cli_wins.shell_disable_reason,
            Some(kylver_compositor::ShellDisableReason::CliFlag)
        );

        let _ = std::fs::remove_dir_all(&dir);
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

    #[test]
    fn gpu_cli_flags_take_precedence_over_env_vars() {
        let env_only = Cli::try_parse_from(["kylver", "--backend", "drm"])
            .expect("parse default drm")
            .into_compositor_config_with_env(
                Some("0000:01:00.0"),
                Some(
                    "/dev/dri/by-path/pci-0000:01:00.0-card:/dev/dri/by-path/pci-0000:00:02.0-card",
                ),
            );
        assert_eq!(env_only.primary_gpu.as_deref(), Some("0000:01:00.0"));
        assert!(env_only.drm_devices.is_empty());
        assert_eq!(
            env_only.env_drm_devices.as_deref(),
            Some("/dev/dri/by-path/pci-0000:01:00.0-card:/dev/dri/by-path/pci-0000:00:02.0-card")
        );

        let cli_wins = Cli::try_parse_from([
            "kylver",
            "--backend",
            "drm",
            "--primary-gpu",
            "igpu",
            "--drm-devices",
            "/dev/dri/card0:/dev/dri/card1",
        ])
        .expect("parse gpu flags")
        .into_compositor_config_with_env(Some("dgpu"), Some("/dev/dri/card9"));
        assert_eq!(cli_wins.primary_gpu.as_deref(), Some("igpu"));
        assert_eq!(
            cli_wins.drm_devices,
            vec!["/dev/dri/card0", "/dev/dri/card1"]
        );
        assert_eq!(cli_wins.env_drm_devices, None);
    }
}
