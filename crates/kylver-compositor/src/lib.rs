//! Smithay Wayland/DRM/KMS/input compositor host wiring the pure reducer (`kylver-core`),
//! Luau layout plugins (`kylver-luau`), in-compositor Rune SSD (`kylver-ssd`), `kylver_shell_v1`
//! server (`kylver-protocol`), and the single-pass Vulkan/`wgpu` pipeline (`kylver-gpu`).

pub mod autostart;
pub mod backend;
pub mod capture;
pub mod ctm;
pub mod cursor_theme;
pub mod data_control;
pub mod dbus;
pub mod dpms;
pub mod edid;
pub mod focus;
pub mod foreign_toplevel;
pub mod frame_scheduling;
pub mod gamma_control;
pub mod idle;
pub mod image_capture;
pub mod ime;
pub mod input_config;
pub mod ipc;
pub mod keyring;
pub mod locker_supervisor;
pub mod logind;
pub mod monitors;
pub mod night_light;
pub mod output_management;
pub mod output_registry;
pub mod perf;
pub mod presentation;
pub mod rlimit;
pub mod rune_surface;
pub mod security_context;
pub mod session;
pub mod session_lock;
pub mod shell_protocol;
pub mod shell_supervisor;
pub mod signals;
pub mod ssd_input;
pub mod stash;
pub mod state;
pub mod syncobj;
pub mod theme_watch;
pub mod virtual_keyboard;
pub mod wallpaper;
pub mod xkb_state;
pub mod xwayland;

use std::{
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::Context;
use kylver_core::Size;
use smithay::reexports::wayland_server::DisplayHandle;
use tracing::{info, warn};

pub use backend::headless::{
    HeadlessHandle, HeadlessPanelInfo, HeadlessRuneSurfaceInfo, HeadlessWindowPose, spawn_headless,
};
pub use frame_scheduling::{FrameSchedulingConfig, FrameSchedulingMode};
pub use locker_supervisor::{
    LockerDecision, LockerPollOutcome, LockerSupervisor, LockerSupervisorPolicy,
    LockerSupervisorStatus, LockerSupervisorTracker,
};
pub use shell_supervisor::{
    ShellOwnershipMode, ShellSupervisor, SupervisorPolicy, SupervisorPollOutcome, SupervisorStatus,
};
pub use stash::{
    OverviewConfig, StashConfig, StashSuspendManager, StashWindowContext, UnitFreezer,
    WorkspaceConfig,
};

/// Compositor execution backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    /// Bare-metal Linux TTY backend (DRM/KMS + GBM + Vulkan/`wgpu` + Direct Scanout + `libseat`
    /// + `libinput`).
    Drm,
    /// Windowed nested dev backend (`winit` + `wgpu::Surface` Stage B Vulkan pipeline).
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
    /// Optional explicit per-user `theme.toml` override path (primarily for isolated tests; when
    /// `None`, loads from `/usr/share/kylver/theme.toml` and `~/.config/kylver/theme.toml`).
    pub user_theme_path: Option<PathBuf>,
    /// Optional explicit per-user `keybinds.toml` override path (primarily for isolated tests;
    /// when `None`, loads from `$XDG_CONFIG_HOME/kylver/keybinds.toml` /
    /// `~/.config/kylver/keybinds.toml`).
    pub keybinds_path: Option<PathBuf>,
    /// Optional explicit path for `kylver-settings`'s single-instance Unix socket (primarily for
    /// isolated tests; when `None`, uses `$XDG_RUNTIME_DIR/kylver-settings.sock`).
    pub settings_socket_path: Option<PathBuf>,
    /// Ownership and trust policy for the out-of-process `kylver-shell` daemon.
    pub shell_ownership: ShellOwnershipMode,
    /// Optional explicit path to the `kylver-shell` executable used for spawning
    /// ([`ShellOwnershipMode::CompositorOwned`]) and `SO_PEERCRED` canonical path verification
    /// ([`ShellOwnershipMode::ExternalSystemd`]).
    pub shell_binary: Option<PathBuf>,
    /// Whether `kylver` was launched as a full login session entrypoint (`--session`).
    pub session_mode: bool,
    /// Whether `systemd --user` supervision (`kylver-session.target`) may be used when
    /// [`Self::session_mode`] is `true`.
    pub allow_systemd_session: bool,
    /// Whether to run the native Freedesktop XDG autostart runner after readiness in non-headless
    /// standalone sessions (skipped automatically if `xdg-desktop-autostart.target` is active).
    pub enable_autostart: bool,
    /// Whether to probe/unlock `gnome-keyring-daemon` on startup and merge whitelisted environment
    /// variables (`GNOME_KEYRING_CONTROL`, `GNOME_KEYRING_PID`, `SSH_AUTH_SOCK`) into
    /// [`session::SessionEnv`].
    pub enable_keyring: bool,
    /// Optional explicit DRM frame scheduling mode override (`adaptive` or `immediate`). When
    /// `None`, loads from layered `shell.toml` / `kylver.toml` configuration (defaulting to
    /// [`FrameSchedulingMode::Adaptive`]).
    pub frame_scheduling: Option<FrameSchedulingMode>,
    /// Optional explicit DRM late-latch render margin override in microseconds (clamped to
    /// `500..=3000` µs). When `None`, loads from layered `shell.toml` / `kylver.toml`
    /// configuration (or uses the rolling per-output EMA when unset).
    pub render_margin_us: Option<u32>,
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
            user_theme_path: None,
            keybinds_path: None,
            settings_socket_path: None,
            shell_ownership: ShellOwnershipMode::Disabled,
            shell_binary: None,
            session_mode: false,
            allow_systemd_session: false,
            enable_autostart: false,
            enable_keyring: false,
            frame_scheduling: None,
            render_margin_us: None,
        }
    }
}

/// Runs the compositor on the current thread until shutdown.
///
/// When [`CompositorConfig::session_mode`] is `true`, delegates first to
/// [`session::run_session_entry`]: if `systemd --user` and `kylver.service` are available (and
/// [`CompositorConfig::allow_systemd_session`] is `true`), supervises `kylver-session.target`
/// until exit; otherwise falls through to standalone in-process execution with
/// [`ShellOwnershipMode::CompositorOwned`].
///
/// # Errors
/// Returns an error if session bootstrap or the selected backend fails to initialize or encounters
/// a fatal loop error.
pub fn run(mut config: CompositorConfig) -> anyhow::Result<()> {
    if config.session_mode {
        let signal_watcher = signals::ShutdownSignalWatcher::new()
            .context("failed to register POSIX shutdown signal watcher for session bootstrap")?;
        match session::run_session_entry(config.allow_systemd_session, Some(&signal_watcher))? {
            session::SessionEntryAction::ManagedSessionCompleted => return Ok(()),
            session::SessionEntryAction::RunInProcess => {
                if let Some(sig) = signal_watcher.drain_signal() {
                    info!(
                        signal = %sig,
                        "received shutdown signal during session bootstrap; exiting"
                    );
                    return Ok(());
                }
                // Drop bootstrap signal handlers before the backend registers its own watcher.
                drop(signal_watcher);
                if config.shell_ownership == ShellOwnershipMode::ExternalSystemd {
                    config.shell_ownership = ShellOwnershipMode::CompositorOwned;
                }
            }
        }
    }

    match config.backend {
        BackendKind::Drm => backend::drm::run(config),
        BackendKind::Nested => backend::nested::run(config),
        BackendKind::Headless => backend::headless::run(config),
    }
}

pub(crate) struct SdNotifyGuard;

impl SdNotifyGuard {
    pub(crate) fn notify_ready(status: &str) -> Self {
        kylver_protocol::ipc::sd_notify_ready(status);
        Self
    }
}

impl Drop for SdNotifyGuard {
    fn drop(&mut self) {
        kylver_protocol::ipc::sd_notify_stopping();
    }
}

pub(crate) fn write_ready_file(path: &Path, socket_name: &str) -> anyhow::Result<()> {
    std::fs::write(path, format!("{socket_name}\n"))
        .with_context(|| format!("failed to write ready file {}", path.display()))
}

pub(crate) fn build_session_env(
    socket_name: &str,
    control_socket: Option<&Path>,
    enable_keyring: bool,
) -> session::SessionEnv {
    let keyring_env = if enable_keyring {
        keyring::try_unlock_keyring_from_env()
    } else {
        Vec::new()
    };
    session::SessionEnv::for_compositor(
        socket_name,
        control_socket,
        cursor_theme::effective_cursor_theme_name(),
        cursor_theme::effective_cursor_size(),
        keyring_env,
    )
}

pub(crate) fn poll_shell_supervisor(
    supervisor: &mut ShellSupervisor,
    display_handle: &DisplayHandle,
    state: &mut state::KylverState,
    socket_name: &str,
    extra_env: &[(String, String)],
    notify_systemd: bool,
) -> bool {
    let now = Instant::now();
    let mut changed = false;

    if state.take_pending_shell_restart() {
        match supervisor.force_restart(display_handle, socket_name, extra_env, now) {
            Ok(()) => {
                info!("restarted supervised kylver-shell via control IPC");
            }
            Err(err) => {
                warn!(error = %err, "forced kylver-shell restart failed");
            }
        }
        changed = true;
    }

    let outcome = supervisor.poll(display_handle, socket_name, extra_env, now);
    if !matches!(outcome, SupervisorPollOutcome::Unchanged) {
        if notify_systemd
            && let SupervisorPollOutcome::CircuitOpened { crashes_in_window } = outcome
        {
            kylver_protocol::ipc::sd_notify_status(&format!(
                "kylver-shell circuit breaker open ({crashes_in_window} crashes); run `kylverctl shell restart`"
            ));
        }
        changed = true;
    }

    state.sync_shell_supervisor_telemetry(
        supervisor.mode(),
        supervisor.status(),
        supervisor.restart_count(),
    );
    if changed {
        state.push_shell_state_snapshot();
    }
    changed
}

pub(crate) fn spawn_initial_command(cmd: &[String], session_env: &session::SessionEnv) {
    let Some((program, args)) = cmd.split_first() else {
        return;
    };
    let wayland_display = session_env.get("WAYLAND_DISPLAY").unwrap_or("");
    info!(program, ?args, wayland_display, "spawning startup command");
    if let Err(err) = rlimit::command(program)
        .args(args)
        .envs(session_env.as_map())
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DISPLAY")
        .spawn()
    {
        warn!(program, error = %err, "failed to spawn startup command");
    }
}

#[cfg(test)]
mod tests {
    use kylver_core::Size;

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
        use crate::backend::scene::{
            CURSOR_HEIGHT, CURSOR_WIDTH, default_cursor_rgba, rasterize_cursor_rgba,
        };
        let default_rgba = default_cursor_rgba();
        let rgba = rasterize_cursor_rgba(&[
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
        assert_eq!(default_rgba, rgba);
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

        use crate::backend::scene::compute_pad_strips;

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

        use crate::backend::scene::crossfade_old_alpha;

        let dur = Duration::from_millis(120);
        assert!((crossfade_old_alpha(Duration::ZERO, dur) - 1.0).abs() < 1e-6);
        let mid = crossfade_old_alpha(Duration::from_millis(60), dur);
        assert!((mid - 0.25).abs() < 1e-5);
        assert_eq!(crossfade_old_alpha(dur, dur), 0.0);
        assert_eq!(crossfade_old_alpha(Duration::from_millis(200), dur), 0.0);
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

    #[test]
    fn committed_size_honors_viewport_and_xdg_geometry_over_single_pixel_buffer() {
        use std::{os::unix::net::UnixStream, sync::Arc};

        use smithay::reexports::wayland_server::Display;
        use wayland_client::{
            Connection, Dispatch, QueueHandle,
            protocol::{
                wl_buffer, wl_callback, wl_compositor, wl_registry, wl_subcompositor,
                wl_subsurface, wl_surface,
            },
        };
        use wayland_protocols::wp::{
            single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1,
            viewporter::client::{wp_viewport, wp_viewporter},
        };
        use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

        use crate::state::{ClientState, KylverState};

        #[derive(Default)]
        struct MiniClient {
            compositor: Option<wl_compositor::WlCompositor>,
            subcompositor: Option<wl_subcompositor::WlSubcompositor>,
            wm_base: Option<xdg_wm_base::XdgWmBase>,
            viewporter: Option<wp_viewporter::WpViewporter>,
            spb: Option<wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1>,
            last_configure_serial: Option<u32>,
            frame_done_count: usize,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for MiniClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                        }
                        "wl_subcompositor" => {
                            state.subcompositor = Some(registry.bind(name, version.min(1), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                        }
                        "wp_viewporter" => {
                            state.viewporter = Some(registry.bind(name, version.min(1), qh, ()));
                        }
                        "wp_single_pixel_buffer_manager_v1" => {
                            state.spb = Some(registry.bind(name, version.min(1), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<wl_compositor::WlCompositor, ()> for MiniClient {
            fn event(
                _: &mut Self,
                _: &wl_compositor::WlCompositor,
                _: wl_compositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_subcompositor::WlSubcompositor, ()> for MiniClient {
            fn event(
                _: &mut Self,
                _: &wl_subcompositor::WlSubcompositor,
                _: wl_subcompositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_surface::WlSurface, ()> for MiniClient {
            fn event(
                _: &mut Self,
                _: &wl_surface::WlSurface,
                _: wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_subsurface::WlSubsurface, ()> for MiniClient {
            fn event(
                _: &mut Self,
                _: &wl_subsurface::WlSubsurface,
                _: wl_subsurface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<xdg_wm_base::XdgWmBase, ()> for MiniClient {
            fn event(
                _: &mut Self,
                wm_base: &xdg_wm_base::XdgWmBase,
                event: xdg_wm_base::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = event {
                    wm_base.pong(serial);
                }
            }
        }
        impl Dispatch<xdg_surface::XdgSurface, ()> for MiniClient {
            fn event(
                state: &mut Self,
                xdg_surf: &xdg_surface::XdgSurface,
                event: xdg_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    xdg_surf.ack_configure(serial);
                    state.last_configure_serial = Some(serial);
                }
            }
        }
        impl Dispatch<xdg_toplevel::XdgToplevel, ()> for MiniClient {
            fn event(
                _: &mut Self,
                _: &xdg_toplevel::XdgToplevel,
                _: xdg_toplevel::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wp_viewporter::WpViewporter, ()> for MiniClient {
            fn event(
                _: &mut Self,
                _: &wp_viewporter::WpViewporter,
                _: wp_viewporter::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wp_viewport::WpViewport, ()> for MiniClient {
            fn event(
                _: &mut Self,
                _: &wp_viewport::WpViewport,
                _: wp_viewport::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1, ()> for MiniClient {
            fn event(
                _: &mut Self,
                _: &wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1,
                _: wp_single_pixel_buffer_manager_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_buffer::WlBuffer, ()> for MiniClient {
            fn event(
                _: &mut Self,
                _: &wl_buffer::WlBuffer,
                _: wl_buffer::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_callback::WlCallback, ()> for MiniClient {
            fn event(
                state: &mut Self,
                _: &wl_callback::WlCallback,
                event: wl_callback::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if matches!(event, wl_callback::Event::Done { .. }) {
                    state.frame_done_count += 1;
                }
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-viewport-committed-size-test".to_owned(),
            Size::new(3840, 2160),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");

        let conn = Connection::from_socket(client_sock).expect("connect client");
        let mut queue = conn.new_event_queue::<MiniClient>();
        let qh = queue.handle();
        let mut client = MiniClient::default();

        let _registry = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<MiniClient>,
                    client: &mut MiniClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("dispatch server");
                display.flush_clients().expect("flush server");
                if let Some(guard) = queue.prepare_read() {
                    let _ = guard.read();
                }
                queue.dispatch_pending(client).expect("dispatch client");
            }
        };

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor bound");
        let subcompositor = client
            .subcompositor
            .clone()
            .expect("wl_subcompositor bound");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base bound");
        let viewporter = client.viewporter.clone().expect("wp_viewporter bound");
        let spb = client
            .spb
            .clone()
            .expect("wp_single_pixel_buffer_manager_v1 bound");

        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let _toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            client.last_configure_serial.is_some(),
            "initial xdg_surface configure must be sent"
        );

        // Simulate Chromium delegated overlay mode: attach a 1x1 `wp_single_pixel_buffer_v1`
        // stretched to 1920x1080 via `wp_viewport.set_destination`.
        let viewport = viewporter.get_viewport(&surface, &qh, ());
        viewport.set_destination(1920, 1080);
        let one_px = spb.create_u32_rgba_buffer(0, 0, 0, u32::MAX, &qh, ());
        surface.attach(Some(&one_px), 0, 0);
        surface.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let win_id = *state.windows.keys().next().expect("toplevel registered");
        assert_eq!(
            state
                .core
                .window(win_id)
                .expect("core window")
                .committed_size,
            Size::new(1920, 1080),
            "committed_size must use wp_viewport destination size instead of 1x1 raw buffer size"
        );

        // When `xdg_surface.set_window_geometry` is set, it takes precedence even with a 1x1 buffer.
        xdg_surface.set_window_geometry(10, 10, 1600, 900);
        surface.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(
            state
                .core
                .window(win_id)
                .expect("core window")
                .committed_size,
            Size::new(1600, 900),
            "committed_size must honor xdg_surface.set_window_geometry"
        );

        // Verify `has_pending_frame_callbacks` detects callbacks on child subsurfaces too.
        assert!(!state.has_pending_frame_callbacks());
        let child_surface = compositor.create_surface(&qh, ());
        let _subsurface = subcompositor.get_subsurface(&child_surface, &surface, &qh, ());
        let _cb = child_surface.frame(&qh, ());
        child_surface.commit();
        surface.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        assert!(
            state.has_pending_frame_callbacks(),
            "has_pending_frame_callbacks must detect pending callbacks on child subsurfaces"
        );
        state.send_frame_callbacks();
        assert!(
            !state.has_pending_frame_callbacks(),
            "has_pending_frame_callbacks must clear once send_frame_callbacks drains them"
        );
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(client.frame_done_count, 1);
    }

    #[test]
    fn touchpad_gestures_mod_wheel_and_overview_pointer_controls_work_end_to_end() {
        use std::path::Path;

        use kylver_core::{Action, WindowId};
        use smithay::{
            backend::input::{
                Axis, AxisRelativeDirection, AxisSource, ButtonState, Device, DeviceCapability,
                Event, GestureBeginEvent, GestureEndEvent, GestureSwipeBeginEvent,
                GestureSwipeEndEvent, GestureSwipeUpdateEvent, InputBackend, InputEvent, KeyState,
                Keycode, PointerAxisEvent, UnusedEvent,
            },
            reexports::wayland_server::Display,
        };

        use crate::state::KylverState;

        #[derive(PartialEq, Eq, Hash)]
        struct TestDevice;
        impl Device for TestDevice {
            fn id(&self) -> String {
                "test-touchpad".to_owned()
            }
            fn name(&self) -> String {
                "Test Touchpad".to_owned()
            }
            fn has_capability(&self, _cap: DeviceCapability) -> bool {
                true
            }
            fn usb_id(&self) -> Option<(u32, u32)> {
                None
            }
            fn syspath(&self) -> Option<std::path::PathBuf> {
                None
            }
        }

        struct TestAxis {
            dx: f64,
            dy: f64,
            time: u32,
        }
        impl Event<TestBackend> for TestAxis {
            fn time(&self) -> u64 {
                u64::from(self.time) * 1000
            }
            fn device(&self) -> TestDevice {
                TestDevice
            }
        }
        impl PointerAxisEvent<TestBackend> for TestAxis {
            fn amount(&self, axis: Axis) -> Option<f64> {
                match axis {
                    Axis::Horizontal => Some(self.dx),
                    Axis::Vertical => Some(self.dy),
                }
            }
            fn amount_v120(&self, _axis: Axis) -> Option<f64> {
                None
            }
            fn source(&self) -> AxisSource {
                AxisSource::Wheel
            }
            fn relative_direction(&self, _axis: Axis) -> AxisRelativeDirection {
                AxisRelativeDirection::Identical
            }
        }

        struct TestSwipeBegin {
            fingers: u32,
            time: u32,
        }
        impl Event<TestBackend> for TestSwipeBegin {
            fn time(&self) -> u64 {
                u64::from(self.time) * 1000
            }
            fn device(&self) -> TestDevice {
                TestDevice
            }
        }
        impl GestureBeginEvent<TestBackend> for TestSwipeBegin {
            fn fingers(&self) -> u32 {
                self.fingers
            }
        }
        impl GestureSwipeBeginEvent<TestBackend> for TestSwipeBegin {}

        struct TestSwipeUpdate {
            dx: f64,
            dy: f64,
            time: u32,
        }
        impl Event<TestBackend> for TestSwipeUpdate {
            fn time(&self) -> u64 {
                u64::from(self.time) * 1000
            }
            fn device(&self) -> TestDevice {
                TestDevice
            }
        }
        impl GestureSwipeUpdateEvent<TestBackend> for TestSwipeUpdate {
            fn delta_x(&self) -> f64 {
                self.dx
            }
            fn delta_y(&self) -> f64 {
                self.dy
            }
        }

        struct TestSwipeEnd {
            cancelled: bool,
            time: u32,
        }
        impl Event<TestBackend> for TestSwipeEnd {
            fn time(&self) -> u64 {
                u64::from(self.time) * 1000
            }
            fn device(&self) -> TestDevice {
                TestDevice
            }
        }
        impl GestureEndEvent<TestBackend> for TestSwipeEnd {
            fn cancelled(&self) -> bool {
                self.cancelled
            }
        }
        impl GestureSwipeEndEvent<TestBackend> for TestSwipeEnd {}

        struct TestBackend;
        impl InputBackend for TestBackend {
            type Device = TestDevice;
            type KeyboardKeyEvent = UnusedEvent;
            type PointerAxisEvent = TestAxis;
            type PointerButtonEvent = UnusedEvent;
            type PointerMotionEvent = UnusedEvent;
            type PointerMotionAbsoluteEvent = UnusedEvent;
            type GestureSwipeBeginEvent = TestSwipeBegin;
            type GestureSwipeUpdateEvent = TestSwipeUpdate;
            type GestureSwipeEndEvent = TestSwipeEnd;
            type GesturePinchBeginEvent = UnusedEvent;
            type GesturePinchUpdateEvent = UnusedEvent;
            type GesturePinchEndEvent = UnusedEvent;
            type GestureHoldBeginEvent = UnusedEvent;
            type GestureHoldEndEvent = UnusedEvent;
            type TouchDownEvent = UnusedEvent;
            type TouchUpEvent = UnusedEvent;
            type TouchMotionEvent = UnusedEvent;
            type TouchCancelEvent = UnusedEvent;
            type TouchFrameEvent = UnusedEvent;
            type TabletToolAxisEvent = UnusedEvent;
            type TabletToolProximityEvent = UnusedEvent;
            type TabletToolTipEvent = UnusedEvent;
            type TabletToolButtonEvent = UnusedEvent;
            type SwitchToggleEvent = UnusedEvent;
            type SpecialEvent = UnusedEvent;
        }

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let workflows_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-gestures-unit-test".to_owned(),
            Size::new(1280, 720),
            false,
            Some(&layouts_dir),
            Some(&workflows_dir),
            Some("kylver.scroll"),
        )
        .expect("init KylverState with kylver.scroll");

        let w1 = state.core.allocate_window_id();
        let w2 = state.core.allocate_window_id();
        let w3 = state.core.allocate_window_id();
        let w4 = state.core.allocate_window_id();
        let w5 = state.core.allocate_window_id();
        for id in [w1, w2, w3, w4, w5] {
            state.dispatch(Action::WindowAdded { id });
            state.dispatch(Action::WindowMetadataChanged {
                id,
                app_id: "foot".to_owned(),
                title: format!("Term {}", id.0),
            });
        }
        assert_eq!(state.core.focused_window(), Some(w5));

        // 1. Mod+Wheel left/up switches focused column left (`w5` -> `w4` -> `w3`).
        state.modifiers.logo = true;
        state.handle_input_event::<TestBackend>(InputEvent::PointerAxis {
            event: TestAxis {
                dx: 0.0,
                dy: -15.0,
                time: 100,
            },
        });
        assert_eq!(
            state.core.focused_window(),
            Some(w4),
            "Mod+Wheel negative delta must focus column left"
        );
        state.handle_input_event::<TestBackend>(InputEvent::PointerAxis {
            event: TestAxis {
                dx: 0.0,
                dy: -15.0,
                time: 110,
            },
        });
        assert_eq!(state.core.focused_window(), Some(w3));
        state.modifiers.logo = false;

        // 2. 4-finger swipe up (`accum_dy < -40.0`) opens overview!
        state.handle_input_event::<TestBackend>(InputEvent::GestureSwipeBegin {
            event: TestSwipeBegin {
                fingers: 4,
                time: 200,
            },
        });
        state.handle_input_event::<TestBackend>(InputEvent::GestureSwipeUpdate {
            event: TestSwipeUpdate {
                dx: 0.0,
                dy: -60.0,
                time: 220,
            },
        });
        state.handle_input_event::<TestBackend>(InputEvent::GestureSwipeEnd {
            event: TestSwipeEnd {
                cancelled: false,
                time: 240,
            },
        });
        assert!(
            state.core.is_overview_active(),
            "4-finger swipe up must open overview"
        );

        // 3. Home / End / Ctrl+1..9 keys inside overview select first / last / indexed windows.
        //    KEY_HOME = 102, KEY_END = 107, KEY_LEFTCTRL = 29, KEY_3 = 4 (evdev + 8 for XKB).
        state.handle_key_event(Keycode::new(102 + 8), KeyState::Pressed, 250);
        assert_eq!(state.core.overview().selected, Some(w1));
        state.handle_key_event(Keycode::new(107 + 8), KeyState::Pressed, 260);
        assert_eq!(state.core.overview().selected, Some(w5));
        state.handle_key_event(Keycode::new(29 + 8), KeyState::Pressed, 265);
        state.handle_key_event(Keycode::new(4 + 8), KeyState::Pressed, 270);
        state.handle_key_event(Keycode::new(29 + 8), KeyState::Released, 275);
        assert_eq!(state.core.overview().selected, Some(w3));

        // 4. Right-drag pan in filtered overview shifts `camera_x` on an overflowing 5-card
        //    single centered row and stops panning cleanly after `BTN_RIGHT` release.
        state.dispatch(Action::OverviewSetFilter("foot".to_owned()));
        state.dispatch(Action::OverviewSelectWindow(w3));
        let cam_before = state.core.overview().camera_x;
        state.apply_pointer_motion((500.0, 360.0).into(), 280);
        state.apply_pointer_button(0x111, ButtonState::Pressed, 285);
        state.apply_pointer_motion((420.0, 360.0).into(), 295);
        assert!(state.core.overview().manual_pan);
        let cam_after_drag = state.core.overview().camera_x;
        assert!(
            cam_after_drag > cam_before + 10.0,
            "right-drag left must increase overview camera_x ({cam_before} -> {cam_after_drag})"
        );
        state.apply_pointer_button(0x111, ButtonState::Released, 300);
        state.apply_pointer_motion((300.0, 360.0).into(), 305);
        assert_eq!(
            state.core.overview().camera_x,
            cam_after_drag,
            "pointer motion after BTN_RIGHT release must not continue panning overview camera"
        );

        // Dominant-axis wheel selection in overview: small horizontal noise must not beat vertical.
        state.handle_input_event::<TestBackend>(InputEvent::PointerAxis {
            event: TestAxis {
                dx: 2.0,
                dy: -30.0,
                time: 308,
            },
        });
        assert!(
            state.core.overview().camera_x < cam_after_drag,
            "dominant vertical negative wheel must pan overview camera left"
        );
        state.dispatch(Action::OverviewFilterClear);
        state.dispatch(Action::OverviewSelectWindow(w3));

        // 5. 4-finger swipe down (`accum_dy > 40.0`) confirms and closes overview!
        state.handle_input_event::<TestBackend>(InputEvent::GestureSwipeBegin {
            event: TestSwipeBegin {
                fingers: 4,
                time: 310,
            },
        });
        state.handle_input_event::<TestBackend>(InputEvent::GestureSwipeUpdate {
            event: TestSwipeUpdate {
                dx: 0.0,
                dy: 65.0,
                time: 330,
            },
        });
        state.handle_input_event::<TestBackend>(InputEvent::GestureSwipeEnd {
            event: TestSwipeEnd {
                cancelled: false,
                time: 350,
            },
        });
        assert!(
            !state.core.is_overview_active(),
            "4-finger swipe down must confirm and close overview"
        );
        assert_eq!(state.core.focused_window(), Some(w3));

        // 6. Clicking empty backdrop in overview cancels back to origin window.
        state.dispatch(Action::OpenOverview);
        assert!(state.core.is_overview_active());
        state.dispatch(Action::OverviewSelectWindow(w1));
        for _ in 0..80 {
            let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }
        state.apply_pointer_motion((5.0, 5.0).into(), 400);
        assert_eq!(state.overview_window_at(5.0, 5.0), None);
        state.apply_pointer_button(0x110, ButtonState::Pressed, 405);
        assert!(
            !state.core.is_overview_active(),
            "clicking empty overview backdrop must cancel overview"
        );
        assert_eq!(
            state.core.focused_window(),
            Some(w3),
            "empty backdrop cancel must restore origin focused window"
        );

        // 7. 3-finger swipe RIGHT (`delta.x > 0`) moves windows right, revealing & focusing a
        //    column to the LEFT of `w3` (`w1` or `w2`); 3-finger swipe LEFT (`delta.x < 0`) moves
        //    windows left, advancing focus back RIGHT!
        let w3_x_before = state.core.window(w3).expect("w3").desired_pose.rect.x;
        state.handle_input_event::<TestBackend>(InputEvent::GestureSwipeBegin {
            event: TestSwipeBegin {
                fingers: 3,
                time: 500,
            },
        });
        assert!(state.core.snap_tiled_springs());
        state.handle_input_event::<TestBackend>(InputEvent::GestureSwipeUpdate {
            event: TestSwipeUpdate {
                dx: 280.0,
                dy: 0.0,
                time: 540,
            },
        });
        let w3_x_mid = state.core.window(w3).expect("w3").desired_pose.rect.x;
        assert!(
            w3_x_mid > w3_x_before,
            "swiping 3 fingers right must move windows right ({w3_x_before} -> {w3_x_mid})"
        );
        state.handle_input_event::<TestBackend>(InputEvent::GestureSwipeEnd {
            event: TestSwipeEnd {
                cancelled: false,
                time: 560,
            },
        });
        assert!(!state.core.snap_tiled_springs());
        let focused_after_right = state
            .core
            .focused_window()
            .expect("focused after right swipe");
        assert!(
            focused_after_right.0 < w3.0,
            "swiping 3 fingers right from w3 must focus a column to the left, got {focused_after_right:?}"
        );

        // Swipe LEFT (`delta.x < 0`) to move back to a column to the right.
        state.handle_input_event::<TestBackend>(InputEvent::GestureSwipeBegin {
            event: TestSwipeBegin {
                fingers: 3,
                time: 600,
            },
        });
        state.handle_input_event::<TestBackend>(InputEvent::GestureSwipeUpdate {
            event: TestSwipeUpdate {
                dx: -320.0,
                dy: 0.0,
                time: 640,
            },
        });
        state.handle_input_event::<TestBackend>(InputEvent::GestureSwipeEnd {
            event: TestSwipeEnd {
                cancelled: false,
                time: 660,
            },
        });
        let focused_after_left = state
            .core
            .focused_window()
            .expect("focused after left swipe");
        assert!(
            focused_after_left.0 > focused_after_right.0,
            "swiping 3 fingers left from {focused_after_right:?} must focus a column to the right, got {focused_after_left:?}"
        );

        // 8. Entering overview mid-3-finger-swipe cancels the active swipe cleanly so subsequent
        //    updates do not pan overview and closing overview does not leave snap_tiled_springs set.
        state.handle_input_event::<TestBackend>(InputEvent::GestureSwipeBegin {
            event: TestSwipeBegin {
                fingers: 3,
                time: 700,
            },
        });
        state.handle_input_event::<TestBackend>(InputEvent::GestureSwipeUpdate {
            event: TestSwipeUpdate {
                dx: 120.0,
                dy: 0.0,
                time: 720,
            },
        });
        assert!(state.core.snap_tiled_springs());
        state.dispatch(Action::OpenOverview);
        assert!(state.core.is_overview_active());
        assert!(!state.core.snap_tiled_springs());
        let ov_cam_before_stray = state.core.overview().camera_x;
        state.handle_input_event::<TestBackend>(InputEvent::GestureSwipeUpdate {
            event: TestSwipeUpdate {
                dx: -150.0,
                dy: 0.0,
                time: 740,
            },
        });
        assert_eq!(
            state.core.overview().camera_x,
            ov_cam_before_stray,
            "stray update from pre-overview swipe must be ignored after overview transition"
        );
        state.handle_input_event::<TestBackend>(InputEvent::GestureSwipeEnd {
            event: TestSwipeEnd {
                cancelled: false,
                time: 760,
            },
        });
        state.dispatch(Action::CloseOverview {
            mode: kylver_core::CloseOverviewMode::Cancel,
        });
        assert!(!state.core.snap_tiled_springs());

        // 9. Higher-z floating window covering a tabbed column's tab strip blocks tab click-through.
        state.dispatch(Action::FocusWindow { id: w5 });
        state.dispatch(Action::LayoutCommand {
            command: "consume_or_expel_left".to_owned(),
            args: std::collections::BTreeMap::new(),
        });
        state.dispatch(Action::LayoutCommand {
            command: "toggle_column_tabbed_display".to_owned(),
            args: std::collections::BTreeMap::new(),
        });
        for _ in 0..80 {
            let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }
        let w5_pose = state.visual_pose(w5).expect("w5 pose");
        let tab_spec = state
            .core
            .window(w5)
            .expect("w5")
            .desired_pose
            .tab_strip
            .clone()
            .expect("w5 must expose tab_strip");
        let compiled_tab = state
            .ssd_engine
            .compile_tab_indicator(
                &tab_spec,
                w5_pose.rect.width.round().max(1.0) as u32,
                w5_pose.rect.height.round().max(1.0) as u32,
                &state.theme_store.snapshot().tokens,
                0,
            )
            .expect("compile tab strip");
        let w4_seg = compiled_tab
            .segments
            .iter()
            .find(|(id, _)| *id == w4)
            .expect("w4 tab segment")
            .1;
        let seg_x = f64::from(w5_pose.rect.x + w4_seg.x + w4_seg.width * 0.5);
        let seg_y = f64::from(w5_pose.rect.y + w4_seg.y + w4_seg.height * 0.5);

        // Place floating `w1` over the tab strip region -> click must hit `w1`, NOT hidden tab `w4`!
        state.dispatch(Action::SetFloatingRect {
            id: w1,
            rect: kylver_core::Rect::new(0.0, 0.0, 1280.0, 720.0),
        });
        state.dispatch(Action::FocusWindow { id: w5 });
        for _ in 0..80 {
            let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }
        state.apply_pointer_motion((seg_x, seg_y).into(), 800);
        state.apply_pointer_button(0x110, ButtonState::Pressed, 805);
        assert_eq!(
            state.core.focused_window(),
            Some(w1),
            "floating window covering a lower-z tab strip must occlude tab clicks"
        );
        let _ = WindowId(0);
    }

    #[test]
    fn overview_xkb_type_to_filter_two_stage_escape_and_hit_testing() {
        use crate::state::KylverState;
        use kylver_core::{Action, KeyChord, KeyModifiers, Size};
        use smithay::{
            backend::input::KeyState, input::keyboard::Keycode, reexports::wayland_server::Display,
        };

        const EV_ESC: u32 = 1;
        const EV_1: u32 = 2;
        const EV_2: u32 = 3;
        const EV_BACKSPACE: u32 = 14;
        const EV_W: u32 = 17;
        const EV_E: u32 = 18;
        const EV_U: u32 = 22;
        const EV_O: u32 = 24;
        const EV_P: u32 = 25;
        const EV_ENTER: u32 = 28;
        const EV_LEFTCTRL: u32 = 29;
        const EV_S: u32 = 31;
        const EV_D: u32 = 32;
        const EV_H: u32 = 35;
        const EV_L: u32 = 38;
        const EV_Z: u32 = 44;
        const EV_C: u32 = 46;
        const EV_N: u32 = 49;
        const EV_SPACE: u32 = 57;
        const EV_LEFTMETA: u32 = 125;

        let press = |state: &mut KylverState, evdev: u32, t: u32| {
            state.handle_key_event(Keycode::new(evdev + 8), KeyState::Pressed, t);
            state.handle_key_event(Keycode::new(evdev + 8), KeyState::Released, t + 1);
        };
        let press_mod = |state: &mut KylverState, modifier: u32, evdev: u32, t: u32| {
            state.handle_key_event(Keycode::new(modifier + 8), KeyState::Pressed, t);
            state.handle_key_event(Keycode::new(evdev + 8), KeyState::Pressed, t + 1);
            state.handle_key_event(Keycode::new(evdev + 8), KeyState::Released, t + 2);
            state.handle_key_event(Keycode::new(modifier + 8), KeyState::Released, t + 3);
        };

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-overview-filter-xkb-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let w_firefox = state.core.allocate_window_id();
        let w_code = state.core.allocate_window_id();
        let w_term = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w_firefox });
        state.dispatch(Action::WindowMetadataChanged {
            id: w_firefox,
            app_id: "org.mozilla.firefox".to_owned(),
            title: "Firefox Browser".to_owned(),
        });
        state.dispatch(Action::WindowAdded { id: w_code });
        state.dispatch(Action::WindowMetadataChanged {
            id: w_code,
            app_id: "code-oss".to_owned(),
            title: "kylver-de — Code".to_owned(),
        });
        state.dispatch(Action::WindowAdded { id: w_term });
        state.dispatch(Action::WindowMetadataChanged {
            id: w_term,
            app_id: "com.mitchellh.ghostty".to_owned(),
            title: "Ghostty Terminal".to_owned(),
        });

        state.dispatch(Action::OpenOverview);
        assert!(state.core.is_overview_active());
        assert_eq!(state.core.overview().items, vec![w_firefox, w_code, w_term]);
        assert_eq!(state.core.overview().selected, Some(w_term));

        // Settle overview poses so cards have non-zero opacity for hit-testing.
        for _ in 0..80 {
            let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }
        let firefox_pose = state.visual_pose(w_firefox).expect("firefox pose");
        let firefox_cx = firefox_pose.rect.x + firefox_pose.rect.width * 0.5;
        let firefox_cy = firefox_pose.rect.y + firefox_pose.rect.height * 0.5;
        assert_eq!(
            state.overview_window_at(firefox_cx, firefox_cy),
            Some(w_firefox)
        );

        // Space when filter_query is empty must be swallowed (no exit, no leading space).
        press(&mut state, EV_SPACE, 100);
        assert!(state.core.is_overview_active());
        assert!(state.core.overview().filter_query.is_empty());

        // Ctrl+H / Ctrl+L / Ctrl+P / Ctrl+N / Ctrl+1 navigate cards without typing into filter.
        press_mod(&mut state, EV_LEFTCTRL, EV_H, 110);
        assert_eq!(state.core.overview().selected, Some(w_code));
        press_mod(&mut state, EV_LEFTCTRL, EV_P, 120);
        assert_eq!(state.core.overview().selected, Some(w_firefox));
        press_mod(&mut state, EV_LEFTCTRL, EV_L, 130);
        assert_eq!(state.core.overview().selected, Some(w_code));
        press_mod(&mut state, EV_LEFTCTRL, EV_N, 140);
        assert_eq!(state.core.overview().selected, Some(w_term));
        press_mod(&mut state, EV_LEFTCTRL, EV_1, 150);
        assert_eq!(state.core.overview().selected, Some(w_firefox));
        assert!(state.core.overview().filter_query.is_empty());

        // Type "code oss" via raw XKB key events; Space now appends once query is non-empty!
        for (idx, ev) in [EV_C, EV_O, EV_D, EV_E, EV_SPACE, EV_O, EV_S, EV_S]
            .into_iter()
            .enumerate()
        {
            press(&mut state, ev, 200 + idx as u32 * 5);
        }
        assert_eq!(state.core.overview().filter_query, "code oss");
        assert_eq!(state.core.overview().items, vec![w_code]);
        assert_eq!(state.core.overview().selected, Some(w_code));

        // Filtered-out `w_firefox` must immediately stop matching `overview_window_at` even before
        // its fade-out spring finishes!
        assert_eq!(
            state.overview_window_at(firefox_cx, firefox_cy),
            None,
            "filtered-out window must never be hit-testable in overview_window_at"
        );
        for _ in 0..80 {
            let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }
        let code_pose = state.visual_pose(w_code).expect("code pose");
        let code_cx = code_pose.rect.x + code_pose.rect.width * 0.5;
        let code_cy = code_pose.rect.y + code_pose.rect.height * 0.5;
        assert_eq!(state.overview_window_at(code_cx, code_cy), Some(w_code));

        // BackSpace pops one char; Ctrl+W pops the trailing word; Ctrl+U clears the query.
        press(&mut state, EV_BACKSPACE, 300);
        assert_eq!(state.core.overview().filter_query, "code os");
        press_mod(&mut state, EV_LEFTCTRL, EV_W, 310);
        assert_eq!(state.core.overview().filter_query, "code ");
        press_mod(&mut state, EV_LEFTCTRL, EV_U, 320);
        assert!(state.core.overview().filter_query.is_empty());
        assert_eq!(state.core.overview().items, vec![w_firefox, w_code, w_term]);

        // Type non-matching query "zzz": 0 matches -> Return is swallowed and stays in overview.
        for (idx, ev) in [EV_Z, EV_Z, EV_Z].into_iter().enumerate() {
            press(&mut state, ev, 350 + idx as u32 * 5);
        }
        assert_eq!(state.core.overview().filter_query, "zzz");
        assert!(state.core.overview().items.is_empty());
        assert_eq!(state.core.overview().selected, None);
        press(&mut state, EV_ENTER, 370);
        assert!(
            state.core.is_overview_active(),
            "Return with 0 matches must stay in overview"
        );

        // Two-stage Escape: first Escape clears filter while staying in overview; second cancels!
        press(&mut state, EV_ESC, 380);
        assert!(state.core.is_overview_active());
        assert!(state.core.overview().filter_query.is_empty());
        assert_eq!(state.core.overview().items, vec![w_firefox, w_code, w_term]);

        press(&mut state, EV_ESC, 390);
        assert!(!state.core.is_overview_active());
        assert_eq!(state.core.focused_window(), Some(w_term));

        // Re-open, type via trigger_key_chord parity + Mod+2 / Ctrl+K / Ctrl+J workspace switch,
        // then filter and confirm via Return.
        state.dispatch(Action::OpenOverview);
        assert!(state.trigger_key_chord(&KeyChord::new(KeyModifiers::default(), "f")));
        assert!(state.trigger_key_chord(&KeyChord::new(KeyModifiers::default(), "i")));
        assert_eq!(state.core.overview().filter_query, "fi");
        assert_eq!(state.core.overview().items, vec![w_firefox]);

        // Mod+2 switches to WS 2 while staying in overview (and clears active filter);
        // Ctrl+J / Ctrl+K navigate 2D rows/sections cleanly inside global overview.
        press_mod(&mut state, EV_LEFTMETA, EV_2, 410);
        assert!(state.core.is_overview_active());
        assert_eq!(state.core.active_workspace(), 2);
        assert!(state.core.overview().filter_query.is_empty());

        // Mod+1 returns to WS 1 while staying in overview.
        press_mod(&mut state, EV_LEFTMETA, EV_1, 420);
        assert_eq!(state.core.active_workspace(), 1);

        // Ctrl+H / Ctrl+L step selection horizontally across cards in global overview.
        state.dispatch(Action::OverviewSelectWindow(w_firefox));
        press_mod(&mut state, EV_LEFTCTRL, EV_L, 430);
        assert_eq!(state.core.overview().selected, Some(w_code));
        press_mod(&mut state, EV_LEFTCTRL, EV_H, 440);
        assert_eq!(state.core.overview().selected, Some(w_firefox));

        // Type "code" and press Return -> closes overview and focuses `w_code`!
        for (idx, ev) in [EV_C, EV_O, EV_D, EV_E].into_iter().enumerate() {
            press(&mut state, ev, 460 + idx as u32 * 5);
        }
        assert_eq!(state.core.overview().selected, Some(w_code));
        press(&mut state, EV_ENTER, 490);
        assert!(!state.core.is_overview_active());
        assert_eq!(state.core.focused_window(), Some(w_code));
    }

    #[test]
    fn overview_three_finger_vertical_swipe_switches_workspaces() {
        use crate::state::KylverState;
        use kylver_core::{Action, Size};
        use smithay::{
            backend::input::{
                AbsolutePositionEvent, Axis, AxisSource, ButtonState, Device, DeviceCapability,
                Event, GestureBeginEvent, GestureEndEvent, GestureSwipeBeginEvent,
                GestureSwipeEndEvent, GestureSwipeUpdateEvent, InputBackend, InputEvent, KeyState,
                KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
                ProximityState, TabletToolButtonEvent, TabletToolEvent, TabletToolProximityEvent,
                TabletToolTipEvent, TabletToolTipState, TouchEvent, UnusedEvent,
            },
            input::keyboard::Keycode,
            reexports::wayland_server::Display,
            utils::{Logical, Point},
        };

        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        struct SwipeDev;
        impl Device for SwipeDev {
            fn id(&self) -> String {
                "swipe-dev".to_owned()
            }
            fn name(&self) -> String {
                "SwipeDev".to_owned()
            }
            fn has_capability(&self, _cap: DeviceCapability) -> bool {
                true
            }
            fn usb_id(&self) -> Option<(u32, u32)> {
                None
            }
            fn syspath(&self) -> Option<std::path::PathBuf> {
                None
            }
        }

        struct SwipeBegin {
            fingers: u32,
            time: u32,
        }
        impl Event<SwipeBackend> for SwipeBegin {
            fn time(&self) -> u64 {
                u64::from(self.time) * 1000
            }
            fn device(&self) -> SwipeDev {
                SwipeDev
            }
        }
        impl GestureBeginEvent<SwipeBackend> for SwipeBegin {
            fn fingers(&self) -> u32 {
                self.fingers
            }
        }
        impl GestureSwipeBeginEvent<SwipeBackend> for SwipeBegin {}

        struct SwipeUpdate {
            dx: f64,
            dy: f64,
            time: u32,
        }
        impl Event<SwipeBackend> for SwipeUpdate {
            fn time(&self) -> u64 {
                u64::from(self.time) * 1000
            }
            fn device(&self) -> SwipeDev {
                SwipeDev
            }
        }
        impl GestureSwipeUpdateEvent<SwipeBackend> for SwipeUpdate {
            fn delta_x(&self) -> f64 {
                self.dx
            }
            fn delta_y(&self) -> f64 {
                self.dy
            }
        }

        struct SwipeEnd {
            cancelled: bool,
            time: u32,
        }
        impl Event<SwipeBackend> for SwipeEnd {
            fn time(&self) -> u64 {
                u64::from(self.time) * 1000
            }
            fn device(&self) -> SwipeDev {
                SwipeDev
            }
        }
        impl GestureEndEvent<SwipeBackend> for SwipeEnd {
            fn cancelled(&self) -> bool {
                self.cancelled
            }
        }
        impl GestureSwipeEndEvent<SwipeBackend> for SwipeEnd {}

        struct SwipeBackend;
        impl InputBackend for SwipeBackend {
            type Device = SwipeDev;
            type KeyboardKeyEvent = UnusedEvent;
            type PointerAxisEvent = UnusedEvent;
            type PointerButtonEvent = UnusedEvent;
            type PointerMotionEvent = UnusedEvent;
            type PointerMotionAbsoluteEvent = UnusedEvent;
            type GestureSwipeBeginEvent = SwipeBegin;
            type GestureSwipeUpdateEvent = SwipeUpdate;
            type GestureSwipeEndEvent = SwipeEnd;
            type GesturePinchBeginEvent = UnusedEvent;
            type GesturePinchUpdateEvent = UnusedEvent;
            type GesturePinchEndEvent = UnusedEvent;
            type GestureHoldBeginEvent = UnusedEvent;
            type GestureHoldEndEvent = UnusedEvent;
            type TouchDownEvent = UnusedEvent;
            type TouchUpEvent = UnusedEvent;
            type TouchMotionEvent = UnusedEvent;
            type TouchCancelEvent = UnusedEvent;
            type TouchFrameEvent = UnusedEvent;
            type TabletToolAxisEvent = UnusedEvent;
            type TabletToolProximityEvent = UnusedEvent;
            type TabletToolTipEvent = UnusedEvent;
            type TabletToolButtonEvent = UnusedEvent;
            type SwitchToggleEvent = UnusedEvent;
            type SpecialEvent = UnusedEvent;
        }
        let _ = (
            std::marker::PhantomData::<(
                Axis,
                AxisSource,
                ButtonState,
                KeyState,
                Keycode,
                Point<f64, Logical>,
                ProximityState,
                TabletToolTipState,
            )>,
            std::marker::PhantomData::<(
                &dyn AbsolutePositionEvent<SwipeBackend>,
                &dyn KeyboardKeyEvent<SwipeBackend>,
                &dyn PointerAxisEvent<SwipeBackend>,
                &dyn PointerButtonEvent<SwipeBackend>,
                &dyn PointerMotionEvent<SwipeBackend>,
                &dyn TabletToolButtonEvent<SwipeBackend>,
                &dyn TabletToolEvent<SwipeBackend>,
                &dyn TabletToolProximityEvent<SwipeBackend>,
                &dyn TabletToolTipEvent<SwipeBackend>,
                &dyn TouchEvent<SwipeBackend>,
            )>,
        );

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let layouts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-overview-vswipe-test".to_owned(),
            Size::new(1280, 720),
            false,
            Some(&layouts_dir),
            None,
            Some("kylver.scroll"),
        )
        .expect("init KylverState with kylver.scroll");

        let mut ws1_wins = Vec::new();
        for i in 0..3 {
            let id = state.core.allocate_window_id();
            state.dispatch(Action::WindowAdded { id });
            state.dispatch(Action::WindowMetadataChanged {
                id,
                app_id: "foot".to_owned(),
                title: format!("Term {i}"),
            });
            ws1_wins.push(id);
        }
        state.dispatch(Action::SwitchWorkspace(2));
        let mut ws2_wins = Vec::new();
        for i in 3..5 {
            let id = state.core.allocate_window_id();
            state.dispatch(Action::WindowAdded { id });
            state.dispatch(Action::WindowMetadataChanged {
                id,
                app_id: "foot".to_owned(),
                title: format!("Term {i}"),
            });
            ws2_wins.push(id);
        }
        state.dispatch(Action::SwitchWorkspace(1));

        state.dispatch(Action::OpenOverview);
        state.dispatch(Action::OverviewSelectWindow(ws1_wins[0]));
        assert_eq!(state.core.overview().selected, Some(ws1_wins[0]));

        // 1. Dominant vertical 3-finger swipe UP (`accum_dy < -40.0`) must NOT pan camera_x and
        //    must jump selection to the next workspace section (WS 2) while staying in overview.
        let cam_before = state.core.overview().camera_x;
        let cam_y_ws1 = state.core.overview().camera_y;
        state.handle_input_event::<SwipeBackend>(InputEvent::GestureSwipeBegin {
            event: SwipeBegin {
                fingers: 3,
                time: 10,
            },
        });
        state.handle_input_event::<SwipeBackend>(InputEvent::GestureSwipeUpdate {
            event: SwipeUpdate {
                dx: 5.0,
                dy: -65.0,
                time: 30,
            },
        });
        assert_eq!(
            state.core.overview().camera_x,
            cam_before,
            "vertical-dominant 3-finger swipe must not pan horizontal overview camera"
        );
        state.handle_input_event::<SwipeBackend>(InputEvent::GestureSwipeEnd {
            event: SwipeEnd {
                cancelled: false,
                time: 50,
            },
        });
        assert!(state.core.is_overview_active());
        assert_eq!(state.core.overview().selected, Some(ws2_wins[0]));
        assert!(
            state.core.overview().camera_y > cam_y_ws1,
            "jumping down to WS 2 section must advance overview camera_y"
        );

        // 2. Cancelled vertical 3-finger swipe must not change section selection.
        state.handle_input_event::<SwipeBackend>(InputEvent::GestureSwipeBegin {
            event: SwipeBegin {
                fingers: 3,
                time: 100,
            },
        });
        state.handle_input_event::<SwipeBackend>(InputEvent::GestureSwipeUpdate {
            event: SwipeUpdate {
                dx: 0.0,
                dy: 70.0,
                time: 120,
            },
        });
        state.handle_input_event::<SwipeBackend>(InputEvent::GestureSwipeEnd {
            event: SwipeEnd {
                cancelled: true,
                time: 140,
            },
        });
        assert_eq!(state.core.overview().selected, Some(ws2_wins[0]));

        // 3. Dominant vertical 3-finger swipe DOWN (`accum_dy > 40.0`) jumps back to WS 1 section.
        state.handle_input_event::<SwipeBackend>(InputEvent::GestureSwipeBegin {
            event: SwipeBegin {
                fingers: 3,
                time: 200,
            },
        });
        state.handle_input_event::<SwipeBackend>(InputEvent::GestureSwipeUpdate {
            event: SwipeUpdate {
                dx: 2.0,
                dy: 70.0,
                time: 220,
            },
        });
        state.handle_input_event::<SwipeBackend>(InputEvent::GestureSwipeEnd {
            event: SwipeEnd {
                cancelled: false,
                time: 240,
            },
        });
        assert!(state.core.is_overview_active());
        assert_eq!(state.core.overview().selected, Some(ws1_wins[0]));

        // 4. Dominant horizontal 3-finger swipe pans `camera_x` on an overflowing filtered row
        //    and does NOT switch workspace, even if the gesture later drifts vertically past 40px
        //    after latching horizontal!
        state.dispatch(Action::OverviewSetFilter("foot".to_owned()));
        state.dispatch(Action::OverviewSelectIndex(0));
        let cam_h_before = state.core.overview().camera_x;
        state.handle_input_event::<SwipeBackend>(InputEvent::GestureSwipeBegin {
            event: SwipeBegin {
                fingers: 3,
                time: 300,
            },
        });
        state.handle_input_event::<SwipeBackend>(InputEvent::GestureSwipeUpdate {
            event: SwipeUpdate {
                dx: -30.0,
                dy: -2.0,
                time: 320,
            },
        });
        assert!(
            state.core.overview().camera_x > cam_h_before,
            "horizontal-dominant 3-finger swipe must pan overview camera ({cam_h_before} -> {})",
            state.core.overview().camera_x
        );
        // Subsequent large vertical drift must remain locked to horizontal and NOT switch WS.
        state.handle_input_event::<SwipeBackend>(InputEvent::GestureSwipeUpdate {
            event: SwipeUpdate {
                dx: -5.0,
                dy: -85.0,
                time: 340,
            },
        });
        state.handle_input_event::<SwipeBackend>(InputEvent::GestureSwipeEnd {
            event: SwipeEnd {
                cancelled: false,
                time: 360,
            },
        });
        assert_eq!(
            state.core.active_workspace(),
            1,
            "horizontally-locked pan that later drifts vertically must not switch workspaces"
        );
        state.dispatch(Action::OverviewFilterClear);

        // 5. Initial small horizontal jitter (< 8px deadzone) followed by a vertical swipe must
        //    latch Vertical without panning `camera_x` or setting `manual_pan`, then switch WS!
        state.dispatch(Action::OverviewSelectIndex(0));
        assert!(!state.core.overview().manual_pan);
        let cam_jitter_before = state.core.overview().camera_x;
        state.handle_input_event::<SwipeBackend>(InputEvent::GestureSwipeBegin {
            event: SwipeBegin {
                fingers: 3,
                time: 400,
            },
        });
        state.handle_input_event::<SwipeBackend>(InputEvent::GestureSwipeUpdate {
            event: SwipeUpdate {
                dx: -4.0,
                dy: 0.0,
                time: 410,
            },
        });
        assert_eq!(
            state.core.overview().camera_x,
            cam_jitter_before,
            "sub-deadzone horizontal jitter (< 8px) must not pan camera_x"
        );
        assert!(
            !state.core.overview().manual_pan,
            "sub-deadzone horizontal jitter must not set manual_pan"
        );
        state.handle_input_event::<SwipeBackend>(InputEvent::GestureSwipeUpdate {
            event: SwipeUpdate {
                dx: 0.0,
                dy: -60.0,
                time: 430,
            },
        });
        assert_eq!(state.core.overview().camera_x, cam_jitter_before);
        assert!(!state.core.overview().manual_pan);
        state.handle_input_event::<SwipeBackend>(InputEvent::GestureSwipeEnd {
            event: SwipeEnd {
                cancelled: false,
                time: 450,
            },
        });
        assert!(state.core.is_overview_active());
        assert_eq!(
            state.core.overview().selected,
            Some(ws2_wins[0]),
            "vertical swipe after sub-deadzone horizontal jitter must jump to the next section"
        );
    }

    #[test]
    fn workspace_slide_visible_windows_motion_gap_and_reduced_motion() {
        use crate::state::KylverState;
        use kylver_core::{Action, Size};
        use kylver_tokens::ThemeStore;
        use smithay::reexports::wayland_server::Display;

        let tmp = std::env::temp_dir().join(format!("kylver-ws-slide-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp theme dir");
        let theme_path = tmp.join("theme.toml");
        std::fs::write(
            &theme_path,
            "[motion]\nanimations_enabled = true\nworkspace_slide_gap = 48.0\n",
        )
        .expect("write initial theme.toml");

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-ws-slide-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
            ThemeStore::load_from_paths(None, Some(theme_path.clone())),
        )
        .expect("init KylverState with custom theme");

        assert!(
            (state.reconciler.config().workspace_slide_gap - 48.0).abs() < 1e-4,
            "initial motion.workspace_slide_gap must sync into SpringConfig"
        );

        let w1 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w1 });
        for _ in 0..80 {
            let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }

        // Switch to WS 2, add w2, settle, then switch back to WS 1 and settle.
        state.dispatch(Action::SwitchWorkspace(2));
        let w2 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w2 });
        for _ in 0..100 {
            let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }
        state.dispatch(Action::SwitchWorkspace(1));
        for _ in 0..100 {
            let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }
        assert!(!state.reconciler.is_workspace_sliding());

        let w1_rest_y = state.visual_pose(w1).expect("w1 rest pose").rect.y;
        let w2_desired_y = state.core.window(w2).expect("w2").desired_pose.rect.y;

        // 1. Normal mode vertical slide WS 1 -> WS 2 with custom stride = 720 + 48 = 768.
        state.dispatch(Action::SwitchWorkspace(2));
        assert!(state.reconciler.is_workspace_sliding());
        let initial_vis = state.reconciler.visible_windows(&state.core);
        let vis_w1 = initial_vis
            .iter()
            .find(|e| e.id == w1)
            .expect("w1 outgoing");
        let vis_w2 = initial_vis
            .iter()
            .find(|e| e.id == w2)
            .expect("w2 incoming");
        assert!(vis_w1.outgoing && !vis_w1.in_overview);
        assert!(!vis_w2.outgoing && !vis_w2.in_overview);
        assert!(
            (vis_w2.pose.rect.y - (w2_desired_y + 768.0)).abs() < 1.0,
            "incoming workspace must start at +stride (720 + 48 = 768), got {}",
            vis_w2.pose.rect.y - w2_desired_y
        );

        // Step mid-flight and run update_window_decorations across both slots.
        let animating = state
            .reconciler
            .reconcile_with_animations(&state.core, 0.04, true);
        assert!(animating);
        let _ = state.update_window_decorations(0.04);
        let mid_vis = state.reconciler.visible_windows(&state.core);
        let mid_w1 = mid_vis.iter().find(|e| e.id == w1).expect("mid w1");
        let mid_w2 = mid_vis.iter().find(|e| e.id == w2).expect("mid w2");
        assert!(
            mid_w1.pose.rect.y < w1_rest_y,
            "outgoing WS 1 slides UP (-Y)"
        );
        assert!(
            mid_w2.pose.rect.y > w2_desired_y && mid_w2.pose.rect.y < w2_desired_y + 768.0,
            "incoming WS 2 slides UP toward target y"
        );

        // Settle to idle.
        for _ in 0..120 {
            let _ = state
                .reconciler
                .reconcile_with_animations(&state.core, 1.0 / 60.0, true);
        }
        assert!(!state.reconciler.is_workspace_sliding());
        let settled = state.reconciler.visible_windows(&state.core);
        assert_eq!(settled.len(), 1);
        assert_eq!(settled[0].id, w2);

        // 2. Global overview shows BOTH WS 1 and WS 2 simultaneously with smooth vertical scroll,
        //    and confirming a window on WS 1 from origin WS 2 exits via a workspace slide!
        state.dispatch(Action::OpenOverview);
        for _ in 0..80 {
            let _ = state
                .reconciler
                .reconcile_with_animations(&state.core, 1.0 / 60.0, true);
        }
        let scroll_y_ws2 = state.reconciler.overview_scroll_offset().1;
        state.dispatch(Action::OverviewJumpSection(-1));
        assert!(state.core.is_overview_active());
        assert_eq!(state.core.overview().selected, Some(w1));
        assert!(!state.reconciler.is_workspace_sliding());
        let _ = state
            .reconciler
            .reconcile_with_animations(&state.core, 0.04, true);
        let ov_vis = state.reconciler.visible_windows(&state.core);
        let ov_w2 = ov_vis.iter().find(|e| e.id == w2).expect("global ov w2");
        let ov_w1 = ov_vis.iter().find(|e| e.id == w1).expect("global ov w1");
        assert!(!ov_w2.outgoing && ov_w2.in_overview);
        assert!(!ov_w1.outgoing && ov_w1.in_overview);
        assert!(
            state.reconciler.overview_scroll_offset().1 < scroll_y_ws2,
            "jumping up to WS 1 must glide overview_scroll_y upward"
        );

        // Settle overview scroll on WS 1, then confirm w1 (WS 1) from origin WS 2 -> workspace slide!
        for _ in 0..120 {
            let _ = state
                .reconciler
                .reconcile_with_animations(&state.core, 1.0 / 60.0, true);
        }
        state.dispatch(Action::CloseOverview {
            mode: kylver_core::CloseOverviewMode::Confirm,
        });
        assert!(!state.core.is_overview_active());
        assert_eq!(state.core.active_workspace(), 1);
        assert!(state.reconciler.is_workspace_sliding());
        let confirm_vis = state.reconciler.visible_windows(&state.core);
        let confirm_w2 = confirm_vis
            .iter()
            .find(|e| e.id == w2)
            .expect("outgoing overview w2");
        let confirm_w1 = confirm_vis
            .iter()
            .find(|e| e.id == w1)
            .expect("incoming desktop w1");
        assert!(confirm_w2.outgoing && confirm_w2.in_overview);
        assert!(!confirm_w1.outgoing && !confirm_w1.in_overview);
        for _ in 0..120 {
            let _ = state
                .reconciler
                .reconcile_with_animations(&state.core, 1.0 / 60.0, true);
        }
        // Return to WS 2 for subsequent reduced-motion check.
        state.dispatch(Action::SwitchWorkspace(2));

        // 3. Theme hot-reload updates `workspace_slide_gap` and reduced-motion snaps immediately.
        std::fs::write(
            &theme_path,
            "[motion]\nanimations_enabled = false\nworkspace_slide_gap = 96.0\n",
        )
        .expect("update theme.toml");
        let _ = state.reload_theme();
        assert!(
            (state.reconciler.config().workspace_slide_gap - 96.0).abs() < 1e-4,
            "reload_theme must sync updated motion.workspace_slide_gap into SpringConfig"
        );

        state.dispatch(Action::SwitchWorkspace(1));
        assert!(
            !state.reconciler.is_workspace_sliding(),
            "reduced-motion must snap workspace switch immediately without sliding"
        );
        let snapped = state.reconciler.visible_windows(&state.core);
        assert_eq!(snapped.len(), 1);
        assert_eq!(snapped[0].id, w1);
        assert!(!snapped[0].outgoing);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn window_gaps_startup_sync_and_live_theme_reload_reflows_tiled_windows() {
        use crate::state::KylverState;
        use kylver_core::{Action, Size};
        use kylver_tokens::ThemeStore;
        use smithay::reexports::wayland_server::Display;

        let tmp = tempfile::tempdir().expect("tempdir");
        let theme_path = tmp.path().join("theme.toml");
        std::fs::write(&theme_path, "[space]\ninner_gap = 4\nouter_gap = 8\n")
            .expect("write initial theme.toml");

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-window-gaps-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
            ThemeStore::load_from_paths(None, Some(theme_path.clone())),
        )
        .expect("init KylverState with custom window gaps");

        assert_eq!(state.core.inner_gap(), 4);
        assert_eq!(state.core.outer_gap(), 8);

        let w1 = state.core.allocate_window_id();
        let w2 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w1 });
        state.dispatch(Action::WindowAdded { id: w2 });

        let r1_init = state.core.window(w1).expect("w1").desired_pose.rect;
        let r2_init = state.core.window(w2).expect("w2").desired_pose.rect;
        assert_eq!(r1_init.x, 8.0);
        assert_eq!(r1_init.y, 8.0);
        assert_eq!(r1_init.height, 704.0);
        assert_eq!(r2_init.x, r1_init.x + r1_init.width + 4.0);
        assert_eq!(r2_init.x + r2_init.width, 1272.0);

        // Live reload (same path as IPC ThemeCommand::Reload) to 0 px gapless tiling.
        state.needs_redraw = false;
        std::fs::write(&theme_path, "[space]\ninner_gap = 0\nouter_gap = 0\n")
            .expect("write gapless theme.toml");
        let snap = state.reload_theme();
        assert_eq!(snap.tokens.space.inner_gap_px(), 0);
        assert_eq!(snap.tokens.space.outer_gap_px(), 0);
        assert_eq!(state.core.inner_gap(), 0);
        assert_eq!(state.core.outer_gap(), 0);
        assert!(state.needs_redraw);

        let r1_zero = state.core.window(w1).expect("w1").desired_pose.rect;
        let r2_zero = state.core.window(w2).expect("w2").desired_pose.rect;
        assert_eq!(r1_zero.x, 0.0);
        assert_eq!(r1_zero.y, 0.0);
        assert_eq!(r1_zero.height, 720.0);
        assert_eq!(r2_zero.x, r1_zero.width);
        assert_eq!(r1_zero.width + r2_zero.width, 1280.0);

        // Out-of-bounds values clamp cleanly to 0..=64 and reflow live.
        std::fs::write(&theme_path, "[space]\ninner_gap = 200\nouter_gap = -10\n")
            .expect("write clamped theme.toml");
        let _ = state.reload_theme();
        assert_eq!(state.core.inner_gap(), 64);
        assert_eq!(state.core.outer_gap(), 0);
        let r1_clamped = state.core.window(w1).expect("w1").desired_pose.rect;
        let r2_clamped = state.core.window(w2).expect("w2").desired_pose.rect;
        assert_eq!(r1_clamped.x, 0.0);
        assert_eq!(r2_clamped.x, r1_clamped.width + 64.0);
        assert_eq!(r2_clamped.x + r2_clamped.width, 1280.0);
    }
}
