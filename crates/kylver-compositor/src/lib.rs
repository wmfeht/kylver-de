//! Smithay Wayland/DRM/KMS/input compositor host wiring the pure reducer (`kylver-core`),
//! Luau layout plugins (`kylver-luau`), in-compositor Rune SSD (`kylver-ssd`), `kylver_shell_v1`
//! server (`kylver-protocol`), and the single-pass Vulkan/`wgpu` pipeline (`kylver-gpu`).

pub mod backend;
pub mod state;

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::Context;
use kylver_core::Size;
use tracing::{info, warn};

pub use backend::headless::{HeadlessHandle, spawn_headless};

/// Compositor execution backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    /// Windowed nested dev backend (`winit` + `GlesRenderer`).
    Nested,
    /// Headless Wayland server backend (`calloop`, no GPU/display required).
    Headless,
}

/// Configuration for starting the `kylver` compositor.
#[derive(Debug, Clone)]
pub struct CompositorConfig {
    /// Execution backend to start.
    pub backend: BackendKind,
    /// Explicit Wayland socket name (`WAYLAND_DISPLAY`), or `None` to auto-assign.
    pub socket_name: Option<String>,
    /// Initial output dimensions in logical pixels.
    pub initial_size: Size,
    /// Optional command + arguments to spawn once the Wayland socket is listening.
    pub spawn_command: Vec<String>,
    /// Optional path where the bound `WAYLAND_DISPLAY` socket name is written on readiness.
    pub ready_file: Option<PathBuf>,
    /// Optional explicit directory searched for `.luau` layout plugins.
    pub layouts_dir: Option<PathBuf>,
    /// Optional explicit directory searched for `.luau` workflow/keybind plugins.
    pub workflows_dir: Option<PathBuf>,
    /// Active layout plugin ID (defaults to `"kylver.master"`).
    pub active_layout: Option<String>,
}

impl Default for CompositorConfig {
    fn default() -> Self {
        Self {
            backend: BackendKind::Nested,
            socket_name: None,
            initial_size: Size::new(1440, 900),
            spawn_command: Vec::new(),
            ready_file: None,
            layouts_dir: None,
            workflows_dir: None,
            active_layout: None,
        }
    }
}

/// Runs the compositor on the current thread until shutdown.
///
/// # Errors
/// Returns an error if the selected backend fails to initialize or encounters a fatal loop error.
pub fn run(config: CompositorConfig) -> anyhow::Result<()> {
    match config.backend {
        BackendKind::Nested => backend::nested::run(config),
        BackendKind::Headless => backend::headless::run(config),
    }
}

pub(crate) fn write_ready_file(path: &Path, socket_name: &str) -> anyhow::Result<()> {
    std::fs::write(path, format!("{socket_name}\n"))
        .with_context(|| format!("failed to write ready file {}", path.display()))
}

pub(crate) fn spawn_initial_command(cmd: &[String], socket_name: &str) {
    let Some((program, args)) = cmd.split_first() else {
        return;
    };
    info!(
        program,
        ?args,
        wayland_display = socket_name,
        "spawning startup command"
    );
    if let Err(err) = Command::new(program)
        .args(args)
        .env("WAYLAND_DISPLAY", socket_name)
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DISPLAY")
        .spawn()
    {
        warn!(program, error = %err, "failed to spawn startup command");
    }
}
