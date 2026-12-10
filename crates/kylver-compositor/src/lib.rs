//! Smithay Wayland/DRM/KMS/input compositor host wiring the pure reducer (`kylver-core`),
//! Luau layout plugins (`kylver-luau`), in-compositor Rune SSD (`kylver-ssd`), `kylver_shell_v1`
//! server (`kylver-protocol`), and the single-pass Vulkan/`wgpu` pipeline (`kylver-gpu`).

pub mod backend;
pub mod focus;
pub mod ipc;
pub mod shell_protocol;
pub mod state;
pub mod xwayland;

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
    /// Bare-metal Linux TTY backend (DRM/KMS + GBM + EGL/GLES + `libseat` + `libinput`).
    Drm,
    /// Windowed nested dev backend (`winit` + `GlesRenderer`).
    Nested,
    /// Headless Wayland server backend (`calloop`, no GPU/display required).
    Headless,
}

impl BackendKind {
    /// Automatically chooses [`Self::Nested`] when launched inside an existing Wayland or X11
    /// session (`WAYLAND_DISPLAY` or `DISPLAY` is set), and [`Self::Drm`] when launched directly
    /// from a bare Linux TTY.
    #[must_use]
    pub fn detect_default() -> Self {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").filter(|v| !v.is_empty());
        let x11 = std::env::var_os("DISPLAY").filter(|v| !v.is_empty());
        Self::detect_default_from_env(wayland.is_some(), x11.is_some())
    }

    /// Pure environment helper backing [`Self::detect_default`].
    #[must_use]
    pub const fn detect_default_from_env(has_wayland: bool, has_x11: bool) -> Self {
        if has_wayland || has_x11 {
            Self::Nested
        } else {
            Self::Drm
        }
    }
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
    /// Optional explicit Unix domain socket path for `kylverctl` control IPC.
    pub control_socket: Option<PathBuf>,
    /// Whether to automatically spawn the trusted out-of-process `kylver-shell` daemon on startup.
    pub spawn_shell: bool,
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
            control_socket: None,
            spawn_shell: false,
        }
    }
}

/// Runs the compositor on the current thread until shutdown.
///
/// # Errors
/// Returns an error if the selected backend fails to initialize or encounters a fatal loop error.
pub fn run(config: CompositorConfig) -> anyhow::Result<()> {
    match config.backend {
        BackendKind::Drm => backend::drm::run(config),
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
        .env("XDG_SESSION_TYPE", "wayland")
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
        bar.update_state(|s| {
            s.sync_snapshot(summaries, "kylver.master", Some("layout-master"), false)
        });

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

        // Switching to the already-active workspace cycles its layout icon in the top bar.
        let summaries = core.workspace_summaries(MIN_WORKSPACE_SLOTS);
        bar.update_state(|s| {
            s.sync_snapshot(summaries, "kylver.dwindle", Some("layout-dwindle"), false)
        });
        assert!(bar.render_if_needed().is_some());
        assert!(
            bar.element_center("bar-icon-dwindle").is_some(),
            "active workspace pill must render the active layout's icon"
        );

        let summaries = core.workspace_summaries(MIN_WORKSPACE_SLOTS);
        bar.update_state(|s| {
            s.sync_snapshot(summaries, "kylver.scroll", Some("layout-scroll"), false)
        });
        assert!(bar.render_if_needed().is_some());
        assert!(
            bar.element_center("bar-icon-scroll").is_some(),
            "active workspace pill must swap to the scroll layout icon"
        );

        let summaries = core.workspace_summaries(MIN_WORKSPACE_SLOTS);
        bar.update_state(|s| {
            s.sync_snapshot(summaries, "kylver.floating", Some("layout-floating"), false)
        });
        assert!(bar.render_if_needed().is_some());
        assert!(
            bar.element_center("bar-icon-floating").is_some(),
            "active workspace pill must swap to the floating layout icon"
        );
    }

    #[test]
    fn backend_auto_detection_prefers_drm_on_bare_tty() {
        use crate::BackendKind;
        assert_eq!(
            BackendKind::detect_default_from_env(false, false),
            BackendKind::Drm
        );
        assert_eq!(
            BackendKind::detect_default_from_env(true, false),
            BackendKind::Nested
        );
        assert_eq!(
            BackendKind::detect_default_from_env(false, true),
            BackendKind::Nested
        );
    }

    #[test]
    fn vt_switch_keysym_decoding_maps_f1_through_f12() {
        use crate::state::vt_switch_target;
        assert_eq!(vt_switch_target(0x1008_fe01), Some(1));
        assert_eq!(vt_switch_target(0x1008_fe02), Some(2));
        assert_eq!(vt_switch_target(0x1008_fe0c), Some(12));
        assert_eq!(vt_switch_target(0x1008_fe00), None);
        assert_eq!(vt_switch_target(0x0061), None);
    }

    #[test]
    fn software_cursor_sprite_has_opaque_outline_and_white_fill() {
        use crate::backend::render::{CURSOR_HEIGHT, CURSOR_WIDTH, create_cursor_buffer};
        let buf = create_cursor_buffer();
        let _ = buf;
        let rgba = crate::backend::render::rasterize_cursor_rgba(&[
            "X...............",
            "XX..............",
            "X.X.............",
            "X..X............",
            "X...X...........",
            "X....X..........",
            "X.....X.........",
            "X......X........",
            "X.......X.......",
            "X........X......",
            "X.........X.....",
            "X..........X....",
            "X......XXXXX....",
            "X...X..X........",
            "X..X.X..X.......",
            "X.X..X..X.......",
            "XX....X..X......",
            "X.....X..X......",
            ".......X..X.....",
            ".......X..X.....",
            "........XX......",
            "................",
        ]);
        assert_eq!(rgba.len(), (CURSOR_WIDTH * CURSOR_HEIGHT * 4) as usize);
        // Hotspot (0, 0) is dark opaque outline.
        assert_eq!(&rgba[0..4], &[11, 14, 20, 255]);
        // Interior pixel at (1, 2) is bright opaque fill.
        let idx = (2 * (CURSOR_WIDTH as usize) + 1) * 4;
        assert_eq!(&rgba[idx..idx + 4], &[244, 247, 252, 255]);
    }

    #[test]
    fn pad_strips_cover_only_exposed_growing_edges_and_skip_shrinking() {
        use smithay::utils::{Physical, Rectangle};

        use crate::backend::render::compute_pad_strips;

        let clip = Rectangle::<i32, Physical>::new((100, 40).into(), (600, 400).into());

        // Shrinking (committed larger than animated clip): zero pad strips, pure 1:1 crop.
        assert_eq!(
            compute_pad_strips(clip, Size::new(800, 500), 1.0),
            [None, None]
        );

        // Growing in both axes: right strip covers full height; bottom strip covers committed width.
        let [right, bottom] = compute_pad_strips(clip, Size::new(500, 320), 1.0);
        assert_eq!(
            right,
            Some(Rectangle::<i32, Physical>::new(
                (600, 40).into(),
                (100, 400).into()
            ))
        );
        assert_eq!(
            bottom,
            Some(Rectangle::<i32, Physical>::new(
                (100, 360).into(),
                (500, 80).into()
            ))
        );

        // Before first client commit: full animated rect padded seamlessly.
        assert_eq!(
            compute_pad_strips(clip, Size::new(0, 0), 1.0),
            [Some(clip), None]
        );
    }

    #[test]
    fn resize_crossfade_eases_out_monotonically_to_zero() {
        use std::time::Duration;

        use crate::backend::render::crossfade_old_alpha;

        let dur = Duration::from_millis(120);
        assert!((crossfade_old_alpha(Duration::ZERO, dur) - 1.0).abs() < 1e-6);
        let mid = crossfade_old_alpha(Duration::from_millis(60), dur);
        assert!((mid - 0.25).abs() < 1e-5);
        assert_eq!(crossfade_old_alpha(dur, dur), 0.0);
        assert_eq!(crossfade_old_alpha(Duration::from_millis(200), dur), 0.0);
    }

    #[test]
    fn start_menu_renders_offscreen_and_launches_on_click() {
        use kylver_kit::start_menu::{
            AppBadge, DesktopApp, START_MENU_HEIGHT, START_MENU_WIDTH, StartMenuState,
            view as start_menu_view,
        };

        let apps = vec![
            DesktopApp {
                id: "foot".to_owned(),
                name: "Foot".to_owned(),
                description: "Wayland terminal".to_owned(),
                exec_program: "foot".to_owned(),
                exec_args: Vec::new(),
                terminal: false,
                badge: AppBadge::None,
                keywords: vec!["terminal".to_owned()],
            },
            DesktopApp {
                id: "chromium".to_owned(),
                name: "Chromium".to_owned(),
                description: "Web Browser".to_owned(),
                exec_program: "chromium".to_owned(),
                exec_args: Vec::new(),
                terminal: false,
                badge: AppBadge::None,
                keywords: vec!["browser".to_owned()],
            },
        ];

        let mut panel = RunePanelRenderer::new(
            StartMenuState::from_apps(apps),
            start_menu_view,
            START_MENU_WIDTH as u32,
            START_MENU_HEIGHT as u32,
        );
        let rgba = panel.render_if_needed().expect("start menu initial render");
        assert_eq!(
            rgba.len(),
            (START_MENU_WIDTH as usize) * (START_MENU_HEIGHT as usize) * 4
        );

        let (px, py) = panel
            .element_center("startmenu-pin-chromium")
            .expect("pinned chromium tile bounds");
        panel.pointer_move(px, py);
        panel.pointer_down(px, py);
        panel.pointer_up(px, py);

        let launched = panel
            .inspect_state(StartMenuState::take_launch)
            .expect("clicked pinned tile must queue immediate launch");
        assert_eq!(launched.id, "chromium");
    }

    #[test]
    fn xwayland_host_starts_x11wm_when_xwayland_is_installed() {
        use std::time::{Duration, Instant};

        use smithay::reexports::wayland_server::Display;

        use crate::{state::KylverState, xwayland::XWaylandHost};

        if !std::path::Path::new("/usr/bin/Xwayland").exists() {
            return;
        }

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-xwayland-unit-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let mut xwayland = XWaylandHost::start(&mut state).expect("spawn XWaylandHost");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && state.xwayland_display.is_none() {
            display
                .dispatch_clients(&mut state)
                .expect("dispatch Wayland clients");
            xwayland.dispatch(&mut state);
            display.flush_clients().expect("flush Wayland clients");
            std::thread::sleep(Duration::from_millis(10));
        }

        assert!(
            state.xwm.is_some(),
            "X11Wm must initialize once XWayland reports Ready"
        );
        let disp = state
            .xwayland_display
            .as_deref()
            .expect("XWayland DISPLAY must be assigned");
        assert!(
            disp.starts_with(':'),
            "expected X11 DISPLAY like `:1`, got `{disp}`"
        );
    }
}
