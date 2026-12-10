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

#[cfg(test)]
mod tests {
    use kylver_core::{Action, CompositorState, Size, reduce};
    use kylver_gpu::RunePanelRenderer;
    use kylver_kit::top_bar::{BAR_HEIGHT, MIN_WORKSPACE_SLOTS, TopBarState, view};

    #[test]
    fn top_bar_workspace_click_drives_core_workspace_switch() {
        let mut core = CompositorState::new(Size::new(1000, 600));
        let _ = reduce(&mut core, Action::SetTopInset(BAR_HEIGHT as i32));
        let w1 = core.allocate_window_id();
        let _ = reduce(&mut core, Action::WindowAdded { id: w1 });

        let mut bar = RunePanelRenderer::new(TopBarState::default(), view, 1000, BAR_HEIGHT as u32);
        let summaries = core.workspace_summaries(MIN_WORKSPACE_SLOTS);
        bar.update_state(|s| s.sync_snapshot(summaries, "kylver.master", false));

        let rgba = bar.render_if_needed().expect("top bar initial render");
        assert_eq!(rgba.len(), 1000 * (BAR_HEIGHT as usize) * 4);
        assert!(rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 200));

        // Clicking workspace 3 via raw pointer_move/down/up must immediately trigger the switch
        // without needing a second click or waiting for a render pass.
        let (x3, y3) = bar
            .element_center("bar-ws-3")
            .expect("workspace 3 pill bounds");
        bar.pointer_move(x3, y3);
        bar.pointer_down(x3, y3);
        bar.pointer_up(x3, y3);
        let target_ws = bar
            .inspect_state(TopBarState::take_workspace_switch)
            .expect("pending workspace switch immediately after pointer_up");
        assert_eq!(target_ws, 3);

        let _ = reduce(&mut core, Action::SwitchWorkspace(target_ws));
        assert_eq!(core.active_workspace(), 3);
        assert!(core.windows_back_to_front().is_empty());
    }
}
