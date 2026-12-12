//! Thin binary entrypoint for the `kylver` Wayland compositor.

use std::path::PathBuf;

use clap::{Parser, ValueEnum};
use kylver_compositor::{BackendKind, CompositorConfig};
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

    /// Optional command (and arguments) to spawn inside the compositor once ready.
    #[arg(last = true)]
    spawn: Vec<String>,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| {
            EnvFilter::new("kylver=info,kylver_compositor=info,kylver_luau=info")
        }))
        .init();

    let cli = Cli::parse();
    let config = CompositorConfig {
        backend: cli.backend.into(),
        socket_name: cli.socket,
        initial_size: Size::new(cli.width, cli.height),
        spawn_command: cli.spawn,
        ready_file: cli.ready_file,
        layouts_dir: cli.layouts_dir,
        workflows_dir: cli.workflows_dir,
        active_layout: cli.layout,
        control_socket: cli.control_socket,
        user_theme_path: None,
        keybinds_path: None,
        settings_socket_path: None,
        spawn_shell: !cli.no_shell,
    };

    kylver_compositor::run(config)
}
