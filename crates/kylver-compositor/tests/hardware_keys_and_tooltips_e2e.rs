//! End-to-end headless Wayland compositor + `kylver-shell` integration suite for Component 07:
//! 1. Hardware keys (`XF86AudioRaiseVolume`, `XF86AudioMute`, `XF86AudioMicMute`,
//!    `XF86AudioPlay`, `XF86MonBrightnessUp`), workspace bindings (`Mod+6`, `Mod+Shift+9`),
//!    modal/bar bindings (`Mod+Shift+P`, `Mod+Slash`, `Mod+Shift+B`), zero process spawns, and
//!    `ext-session-lock-v1` lock-screen allowlist gating (`XF86AudioRaiseVolume` allowed while
//!    `Mod+Return`, `Mod+Shift+V`, and `Mod+Shift+P` are strictly blocked).
//! 2. Compositor pointer hit-testing skipping `bar-tooltip` (`PanelRole::Hud`,
//!    `PanelLayer::Overlay`, `KeyboardInteractivity::None`) positioned overlapping a bar surface,
//!    preventing hover-oscillation flicker.
//! 3. Live two-process `kylver-compositor` (`spawn_headless`) + GPU-free `kylver-shell` verifying
//!    unconditional `bar-tooltip` mounting in both default and `--no-extensions` modes, startup
//!    OSD suppression (`luau-hud` initially hidden), `Mod+6` workspace switch, `Mod+Shift+B` bar
//!    toggle, and `Mod+Shift+P` / `Mod+Slash` opening `kylver.menu-dialog` in `power` and
//!    `keybindings` modes.

use std::fs::File;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use kylver_compositor::{
    BackendKind, CompositorConfig, HeadlessHandle, HeadlessPanelInfo, ShellOwnershipMode,
    focus::FocusTarget,
    shell_protocol::resolve_shell_binary,
    spawn_headless,
    state::{ClientState, KylverState},
};
use kylver_core::{Action, Size, WindowId};
use kylver_protocol::wayland::client::{
    kylver_shell_manager_v1::{
        self, KeyboardInteractivity, KylverShellManagerV1, PanelLayer, PanelRole,
    },
    kylver_shell_panel_v1::{self, KylverShellPanelV1},
};
use kylver_tokens::ThemeStore;
use smithay::{
    backend::input::{KeyState, Keycode},
    reexports::wayland_server::Display,
    utils::{Logical, Point},
};
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::ObjectId,
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_compositor::{self, WlCompositor},
        wl_output::{self, WlOutput},
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::{self, WlShm},
        wl_shm_pool::{self, WlShmPool},
        wl_surface::{self, WlSurface},
    },
};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::{self, ExtSessionLockManagerV1},
    ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
    ext_session_lock_v1::{self, ExtSessionLockV1},
};

const POLL_TIMEOUT: Duration = Duration::from_secs(15);
const POLL_STEP: Duration = Duration::from_millis(20);

// Linux evdev keycodes (before +8 XKB offset).
const EVDEV_KEY_ESC: u32 = 1;
const EVDEV_KEY_1: u32 = 2;
const EVDEV_KEY_6: u32 = 7;
const EVDEV_KEY_9: u32 = 10;
const EVDEV_KEY_P: u32 = 25;
const EVDEV_KEY_ENTER: u32 = 28;
const EVDEV_KEY_LEFTSHIFT: u32 = 42;
const EVDEV_KEY_V: u32 = 47;
const EVDEV_KEY_B: u32 = 48;
const EVDEV_KEY_SLASH: u32 = 53;
const EVDEV_KEY_MUTE: u32 = 113;
const EVDEV_KEY_VOLUMEUP: u32 = 115;
const EVDEV_KEY_LEFTMETA: u32 = 125;
const EVDEV_KEY_PLAYPAUSE: u32 = 164;
const EVDEV_KEY_BRIGHTNESSUP: u32 = 225;
const EVDEV_KEY_MICMUTE: u32 = 248;

fn xkb_keycode(evdev: u32) -> Keycode {
    Keycode::new(evdev.saturating_add(8))
}

static SHELL_BIN_PATH: OnceLock<PathBuf> = OnceLock::new();

fn resolve_or_build_shell_binary() -> PathBuf {
    SHELL_BIN_PATH
        .get_or_init(|| {
            let candidate = resolve_shell_binary(None);
            if candidate.is_file() {
                return candidate;
            }

            let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let mut cmd = Command::new(cargo);
            cmd.arg("build")
                .arg("--manifest-path")
                .arg(&manifest_path)
                .args(["-p", "kylver-shell"]);
            if !cfg!(debug_assertions) {
                cmd.arg("--release");
            }
            let status = cmd
                .status()
                .expect("failed to invoke cargo build -p kylver-shell");
            assert!(
                status.success(),
                "cargo build -p kylver-shell exited with {status}"
            );

            let built = resolve_shell_binary(None);
            assert!(
                built.is_file(),
                "expected built kylver-shell binary at {}",
                built.display()
            );
            built
        })
        .clone()
}

struct ShellChildGuard {
    child: Option<Child>,
}

impl ShellChildGuard {
    const fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn assert_running(&mut self, context: &str) {
        if let Some(child) = self.child.as_mut()
            && let Some(status) = child
                .try_wait()
                .expect("poll kylver-shell child status via try_wait")
        {
            self.child = None;
            panic!("kylver-shell exited unexpectedly ({status}) while waiting for: {context}");
        }
    }

    fn kill_and_wait(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ShellChildGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

struct IsolatedEnvDirs {
    runtime: PathBuf,
    config: PathBuf,
    state: PathBuf,
    cache: PathBuf,
    data: PathBuf,
    home: PathBuf,
}

impl IsolatedEnvDirs {
    fn create_in(root: &Path) -> Self {
        let dirs = Self {
            runtime: root.join("runtime"),
            config: root.join("config"),
            state: root.join("state"),
            cache: root.join("cache"),
            data: root.join("data"),
            home: root.join("home"),
        };
        for dir in [
            &dirs.runtime,
            &dirs.config,
            &dirs.config.join("kylver"),
            &dirs.state,
            &dirs.cache,
            &dirs.data,
            &dirs.home,
        ] {
            std::fs::create_dir_all(dir).expect("create isolated XDG test directory");
        }
        dirs
    }
}

fn spawn_isolated_trusted_shell(
    handle: &HeadlessHandle,
    shell_bin: &Path,
    args: &[String],
    dirs: &IsolatedEnvDirs,
    control_sock: &Path,
) -> ShellChildGuard {
    let stream = handle
        .connect_trusted_shell()
        .expect("connect trusted shell socketpair");
    rustix::io::fcntl_setfd(&stream, rustix::io::FdFlags::empty())
        .expect("clear FD_CLOEXEC on trusted WAYLAND_SOCKET");
    let raw_fd = stream.as_fd().as_raw_fd();

    let child = Command::new(shell_bin)
        .args(args)
        .env("WAYLAND_SOCKET", raw_fd.to_string())
        .env("WAYLAND_DISPLAY", handle.socket_name())
        .env("KYLVER_SOCKET", control_sock)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XDG_RUNTIME_DIR", &dirs.runtime)
        .env("XDG_CONFIG_HOME", &dirs.config)
        .env("XDG_STATE_HOME", &dirs.state)
        .env("XDG_CACHE_HOME", &dirs.cache)
        .env("XDG_DATA_HOME", &dirs.data)
        .env("HOME", &dirs.home)
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env_remove("DISPLAY")
        .spawn()
        .expect("spawn isolated kylver-shell");
    // Drop the parent's copy of the client end so compositor EOF detection works cleanly.
    drop(stream);
    ShellChildGuard::new(child)
}

fn poll_until<T>(label: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + POLL_TIMEOUT;
    loop {
        if let Some(val) = check() {
            return val;
        }
        assert!(
            Instant::now() < deadline,
            "timed out after {}s waiting for: {label}",
            POLL_TIMEOUT.as_secs()
        );
        thread::sleep(POLL_STEP);
    }
}

fn poll_until_alive<T>(
    label: &str,
    guard: &mut ShellChildGuard,
    mut check: impl FnMut() -> Option<T>,
) -> T {
    let deadline = Instant::now() + POLL_TIMEOUT;
    loop {
        if let Some(val) = check() {
            return val;
        }
        guard.assert_running(label);
        assert!(
            Instant::now() < deadline,
            "timed out after {}s waiting for: {label}",
            POLL_TIMEOUT.as_secs()
        );
        thread::sleep(POLL_STEP);
    }
}

fn create_isolated_state(
    tmp: &TempDir,
    socket_name: &str,
    output_size: Size,
) -> (Display<KylverState>, KylverState) {
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let dh = display.handle();

    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let workflows_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
    let theme_path = tmp.path().join("theme.toml");
    let keybinds_path = tmp.path().join("keybinds.toml");
    let settings_sock = tmp.path().join("kylver-settings.sock");

    let theme_store = ThemeStore::load_from_paths(None, Some(theme_path));
    let mut state = KylverState::new_with_config_paths(
        dh,
        socket_name.to_owned(),
        output_size,
        true,
        Some(&layouts_dir),
        Some(&workflows_dir),
        None,
        theme_store,
        Some(keybinds_path),
        Some(settings_sock),
    )
    .expect("initialize isolated KylverState");
    state.headless_mode = true;
    (display, state)
}

fn pump<D: 'static>(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<D>,
    data: &mut D,
) {
    for _ in 0..8 {
        let _ = conn.flush();
        display.dispatch_clients(state).expect("server dispatch");
        display.flush_clients().expect("server flush");
        let _ = queue.dispatch_pending(data);
        if let Some(guard) = queue.prepare_read() {
            let _ = guard.read();
        }
        let _ = queue.dispatch_pending(data);
    }
}

fn tap_key(state: &mut KylverState, evdev: u32, time: &mut u32) {
    *time += 10;
    state.handle_key_event(xkb_keycode(evdev), KeyState::Pressed, *time);
    *time += 10;
    state.handle_key_event(xkb_keycode(evdev), KeyState::Released, *time);
}

fn tap_mod_key(state: &mut KylverState, shift: bool, evdev: u32, time: &mut u32) {
    *time += 10;
    state.handle_key_event(xkb_keycode(EVDEV_KEY_LEFTMETA), KeyState::Pressed, *time);
    if shift {
        *time += 10;
        state.handle_key_event(xkb_keycode(EVDEV_KEY_LEFTSHIFT), KeyState::Pressed, *time);
    }
    tap_key(state, evdev, time);
    if shift {
        *time += 10;
        state.handle_key_event(xkb_keycode(EVDEV_KEY_LEFTSHIFT), KeyState::Released, *time);
    }
    *time += 10;
    state.handle_key_event(xkb_keycode(EVDEV_KEY_LEFTMETA), KeyState::Released, *time);
}

fn create_solid_shm_buffer<D>(
    shm: &WlShm,
    qh: &QueueHandle<D>,
    width: u32,
    height: u32,
    rgba: [u8; 4],
) -> (File, WlShmPool, WlBuffer)
where
    D: Dispatch<WlShmPool, ()> + Dispatch<WlBuffer, ()> + 'static,
{
    let stride = width * 4;
    let size = (stride * height) as usize;
    let mut file = tempfile::tempfile().expect("create shm tempfile");
    let bgra = [rgba[2], rgba[1], rgba[0], rgba[3]];
    let mut bytes = Vec::with_capacity(size);
    for _ in 0..(width * height) {
        bytes.extend_from_slice(&bgra);
    }
    file.write_all(&bytes).expect("write shm pixels");
    file.flush().expect("flush shm file");

    let pool = shm.create_pool(file.as_fd(), i32::try_from(size).expect("shm size"), qh, ());
    let buffer = pool.create_buffer(
        0,
        i32::try_from(width).expect("width"),
        i32::try_from(height).expect("height"),
        i32::try_from(stride).expect("stride"),
        wl_shm::Format::Argb8888,
        qh,
        (),
    );
    (file, pool, buffer)
}

// ---------------------------------------------------------------------------
// Trusted Shell Wayland Test Client (kylver_shell_manager_v1 + wl_pointer)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct TrustedShellTestClient {
    compositor: Option<WlCompositor>,
    seat: Option<WlSeat>,
    pointer: Option<WlPointer>,
    manager: Option<KylverShellManagerV1>,
    shell_commands: Vec<(u32, String, String, String)>,
    bar_commands: Vec<String>,
    pointer_enters: Vec<ObjectId>,
    pointer_leaves: Vec<ObjectId>,
    pointer_motions: Vec<(f64, f64)>,
}

impl Dispatch<WlRegistry, ()> for TrustedShellTestClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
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
                "wl_seat" => {
                    let seat: WlSeat = registry.bind(name, version.min(7), qh, ());
                    state.pointer = Some(seat.get_pointer(qh, ()));
                    state.seat = Some(seat);
                }
                "kylver_shell_manager_v1" => {
                    state.manager = Some(registry.bind(name, version.min(4), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlCompositor, ()> for TrustedShellTestClient {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: wl_compositor::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSurface, ()> for TrustedShellTestClient {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, ()> for TrustedShellTestClient {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wl_seat::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlPointer, ()> for TrustedShellTestClient {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter { surface, .. } => {
                state.pointer_enters.push(surface.id());
            }
            wl_pointer::Event::Leave { surface, .. } => {
                state.pointer_leaves.push(surface.id());
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_motions.push((surface_x, surface_y));
            }
            _ => {}
        }
    }
}

impl Dispatch<KylverShellManagerV1, ()> for TrustedShellTestClient {
    fn event(
        state: &mut Self,
        _: &KylverShellManagerV1,
        event: kylver_shell_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            kylver_shell_manager_v1::Event::ShellCommand {
                seq,
                target,
                action,
                args_json,
            } => {
                state.shell_commands.push((seq, target, action, args_json));
            }
            kylver_shell_manager_v1::Event::BarCommand { action } => {
                state.bar_commands.push(action);
            }
            _ => {}
        }
    }
}

impl Dispatch<KylverShellPanelV1, ()> for TrustedShellTestClient {
    fn event(
        _: &mut Self,
        _: &KylverShellPanelV1,
        _: kylver_shell_panel_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

// ---------------------------------------------------------------------------
// ext-session-lock-v1 Client
// ---------------------------------------------------------------------------

#[derive(Default)]
struct LockTestClient {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    output: Option<WlOutput>,
    lock_manager: Option<ExtSessionLockManagerV1>,
    locked: bool,
    last_configure: Option<(u32, u32, u32)>,
}

impl Dispatch<WlRegistry, ()> for LockTestClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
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
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_output" if state.output.is_none() => {
                    state.output = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "ext_session_lock_manager_v1" => {
                    state.lock_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlCompositor, ()> for LockTestClient {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: wl_compositor::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlSurface, ()> for LockTestClient {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlShm, ()> for LockTestClient {
    fn event(
        _: &mut Self,
        _: &WlShm,
        _: wl_shm::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlShmPool, ()> for LockTestClient {
    fn event(
        _: &mut Self,
        _: &WlShmPool,
        _: wl_shm_pool::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlBuffer, ()> for LockTestClient {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        _: wl_buffer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlOutput, ()> for LockTestClient {
    fn event(
        _: &mut Self,
        _: &WlOutput,
        _: wl_output::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ExtSessionLockManagerV1, ()> for LockTestClient {
    fn event(
        _: &mut Self,
        _: &ExtSessionLockManagerV1,
        _: ext_session_lock_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ExtSessionLockV1, ()> for LockTestClient {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, ext_session_lock_v1::Event::Locked) {
            state.locked = true;
        }
    }
}
impl Dispatch<ExtSessionLockSurfaceV1, ()> for LockTestClient {
    fn event(
        state: &mut Self,
        surf: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            surf.ack_configure(serial);
            state.last_configure = Some((serial, width, height));
        }
    }
}

// ============================================================================
// Test 1: Hardware keys, workspaces, modals & ext-session-lock-v1 gating
// ============================================================================

#[test]
fn hardware_keys_workspaces_modals_and_lockscreen_gating_e2e() {
    let tmp = TempDir::new().expect("create isolated TempDir");
    let (mut display, mut state) =
        create_isolated_state(&tmp, "kylver-hw-e2e.sock", Size::new(1280, 720));

    // Connect trusted shell client over pre-authenticated UnixStream::pair().
    let (sh_srv, sh_cli) = UnixStream::pair().expect("shell socket pair");
    let _sh_handle = display
        .handle()
        .insert_client(sh_srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");
    let sh_conn = Connection::from_socket(sh_cli).expect("connect shell");
    let mut sh_queue = sh_conn.new_event_queue::<TrustedShellTestClient>();
    let sh_qh = sh_queue.handle();
    let mut shell = TrustedShellTestClient::default();
    let _sh_reg = sh_conn.display().get_registry(&sh_qh, ());
    pump(
        &mut display,
        &mut state,
        &sh_conn,
        &mut sh_queue,
        &mut shell,
    );
    assert!(
        shell.manager.is_some(),
        "trusted shell must bind kylver_shell_manager_v1"
    );

    // Point `terminal_cmd` at a marker script in our isolated TempDir so we can prove `Mod+Return`
    // NEVER spawns a process while the session is locked.
    let marker_file = tmp.path().join("terminal-spawned.marker");
    let probe_script = tmp.path().join("probe-terminal.sh");
    std::fs::write(
        &probe_script,
        format!("#!/bin/sh\necho spawned > '{}'\n", marker_file.display()),
    )
    .expect("write probe script");
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&probe_script)
            .expect("stat probe script")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&probe_script, perms).expect("chmod probe script");
    }
    state.terminal_cmd = probe_script.to_string_lossy().into_owned();

    // Add a managed window on workspace 1 so `Mod+Shift+9` moves it cleanly.
    let win_id = WindowId(77);
    state.dispatch(Action::WindowAdded { id: win_id });
    assert_eq!(state.core.active_workspace(), 1);

    shell.shell_commands.clear();
    shell.bar_commands.clear();
    let mut time = 100_u32;

    // 1. Hardware keys: volume up, mute, mic mute, media play/pause, display brightness up.
    tap_key(&mut state, EVDEV_KEY_VOLUMEUP, &mut time);
    tap_key(&mut state, EVDEV_KEY_MUTE, &mut time);
    tap_key(&mut state, EVDEV_KEY_MICMUTE, &mut time);
    tap_key(&mut state, EVDEV_KEY_PLAYPAUSE, &mut time);
    tap_key(&mut state, EVDEV_KEY_BRIGHTNESSUP, &mut time);

    // 2. Workspaces: `Mod+6`, back to `Mod+1`, then `Mod+Shift+9` to move focused window to ws 9.
    tap_mod_key(&mut state, false, EVDEV_KEY_6, &mut time);
    assert_eq!(state.core.active_workspace(), 6);
    tap_mod_key(&mut state, false, EVDEV_KEY_1, &mut time);
    assert_eq!(state.core.active_workspace(), 1);
    tap_mod_key(&mut state, true, EVDEV_KEY_9, &mut time);
    assert_eq!(state.core.workspace_window_order(9), vec![win_id]);

    // 3. Modals & bar toggle: `Mod+Shift+P` (power), `Mod+Slash` (keybindings), `Mod+Shift+B` (bar).
    tap_mod_key(&mut state, true, EVDEV_KEY_P, &mut time);
    tap_mod_key(&mut state, false, EVDEV_KEY_SLASH, &mut time);
    tap_mod_key(&mut state, true, EVDEV_KEY_B, &mut time);

    pump(
        &mut display,
        &mut state,
        &sh_conn,
        &mut sh_queue,
        &mut shell,
    );

    assert_eq!(shell.bar_commands, vec!["toggle".to_owned()]);
    assert_eq!(
        shell.shell_commands,
        vec![
            (
                0,
                "audio".to_owned(),
                "volume-step".to_owned(),
                "[5]".to_owned(),
            ),
            (
                0,
                "audio".to_owned(),
                "toggle-mute".to_owned(),
                "[]".to_owned(),
            ),
            (
                0,
                "audio".to_owned(),
                "toggle-mic-mute".to_owned(),
                "[]".to_owned(),
            ),
            (
                0,
                "media".to_owned(),
                "play-pause".to_owned(),
                "[]".to_owned(),
            ),
            (
                0,
                "brightness".to_owned(),
                "display-step".to_owned(),
                "[5]".to_owned(),
            ),
            (
                0,
                "luau-modal".to_owned(),
                "open".to_owned(),
                r#"["menu.power",{}]"#.to_owned(),
            ),
            (
                0,
                "luau-modal".to_owned(),
                "toggle".to_owned(),
                r#"["menu.keybindings"]"#.to_owned(),
            ),
        ]
    );

    // 4. Activate real `ext-session-lock-v1` session lock and verify lock-screen gating!
    let (lk_srv, lk_cli) = UnixStream::pair().expect("lock socket pair");
    let _lk_handle = display
        .handle()
        .insert_client(lk_srv, Arc::new(ClientState::default()))
        .expect("insert locker client");
    let lk_conn = Connection::from_socket(lk_cli).expect("connect locker");
    let mut lk_queue = lk_conn.new_event_queue::<LockTestClient>();
    let lk_qh = lk_queue.handle();
    let mut locker = LockTestClient::default();
    let _lk_reg = lk_conn.display().get_registry(&lk_qh, ());
    pump(
        &mut display,
        &mut state,
        &lk_conn,
        &mut lk_queue,
        &mut locker,
    );

    let lock_mgr = locker
        .lock_manager
        .clone()
        .expect("ext_session_lock_manager_v1 bound");
    let lock = lock_mgr.lock(&lk_qh, ());
    let lock_wl_surface = locker
        .compositor
        .as_ref()
        .expect("locker wl_compositor")
        .create_surface(&lk_qh, ());
    let output = locker.output.as_ref().expect("locker wl_output");
    let _lock_surface = lock.get_lock_surface(&lock_wl_surface, output, &lk_qh, ());
    pump(
        &mut display,
        &mut state,
        &lk_conn,
        &mut lk_queue,
        &mut locker,
    );

    let (_, cfg_w, cfg_h) = locker.last_configure.expect("lock surface configure");
    let (_shm_file, _shm_pool, shm_buf) = create_solid_shm_buffer(
        locker.shm.as_ref().expect("locker wl_shm"),
        &lk_qh,
        cfg_w,
        cfg_h,
        [10, 12, 16, 255],
    );
    lock_wl_surface.attach(Some(&shm_buf), 0, 0);
    lock_wl_surface.damage_buffer(0, 0, cfg_w as i32, cfg_h as i32);
    lock_wl_surface.commit();
    pump(
        &mut display,
        &mut state,
        &lk_conn,
        &mut lk_queue,
        &mut locker,
    );
    assert!(
        !locker.locked,
        "locker must not receive locked before locked frame presents"
    );
    assert!(state.mark_all_outputs_locked_frame_presented());
    pump(
        &mut display,
        &mut state,
        &lk_conn,
        &mut lk_queue,
        &mut locker,
    );

    assert!(
        locker.locked,
        "locker must receive ext_session_lock_v1.locked"
    );
    assert!(
        state.core.is_locked(),
        "compositor core must be in locked state"
    );

    shell.shell_commands.clear();
    let _ = state.session_lock.take_pending_media_keys();

    // Allowed while locked: `XF86AudioRaiseVolume`.
    tap_key(&mut state, EVDEV_KEY_VOLUMEUP, &mut time);

    // Strictly blocked while locked: `Mod+Return`, `Mod+Shift+V`, `Mod+Shift+P`.
    tap_mod_key(&mut state, false, EVDEV_KEY_ENTER, &mut time);
    tap_mod_key(&mut state, true, EVDEV_KEY_V, &mut time);
    tap_mod_key(&mut state, true, EVDEV_KEY_P, &mut time);

    pump(
        &mut display,
        &mut state,
        &sh_conn,
        &mut sh_queue,
        &mut shell,
    );

    assert_eq!(
        shell.shell_commands,
        vec![(
            0,
            "audio".to_owned(),
            "volume-step".to_owned(),
            "[5]".to_owned(),
        )],
        "only XF86AudioRaiseVolume may dispatch while locked; Mod+Return/Mod+Shift+V/Mod+Shift+P must be blocked"
    );
    assert!(
        !state.session_lock.take_pending_media_keys().is_empty(),
        "locked XF86AudioRaiseVolume must be recorded by session_lock runtime"
    );
    thread::sleep(Duration::from_millis(80));
    assert!(
        !marker_file.exists(),
        "Mod+Return must NOT spawn terminal while locked"
    );

    // Clean unlock.
    lock.unlock_and_destroy();
    pump(
        &mut display,
        &mut state,
        &lk_conn,
        &mut lk_queue,
        &mut locker,
    );
    assert!(!state.core.is_locked());
}

// ============================================================================
// Test 2: Compositor pointer hit-testing skips `bar-tooltip` (`PanelRole::Hud`)
// ============================================================================

#[test]
fn compositor_pointer_hit_testing_skips_bar_tooltip_hud_overlay() {
    let tmp = TempDir::new().expect("create isolated TempDir");
    let (mut display, mut state) =
        create_isolated_state(&tmp, "kylver-tooltip-hit-e2e.sock", Size::new(1280, 720));

    let (sh_srv, sh_cli) = UnixStream::pair().expect("shell socket pair");
    let _sh_handle = display
        .handle()
        .insert_client(sh_srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");
    let sh_conn = Connection::from_socket(sh_cli).expect("connect shell");
    let mut sh_queue = sh_conn.new_event_queue::<TrustedShellTestClient>();
    let sh_qh = sh_queue.handle();
    let mut shell = TrustedShellTestClient::default();
    let _sh_reg = sh_conn.display().get_registry(&sh_qh, ());
    pump(
        &mut display,
        &mut state,
        &sh_conn,
        &mut sh_queue,
        &mut shell,
    );

    let wl_comp = shell.compositor.clone().expect("wl_compositor");
    let mgr = shell.manager.clone().expect("kylver_shell_manager_v1");

    // Mount status bar on Top layer (0, 0, 1280, 30).
    let bar_surface = wl_comp.create_surface(&sh_qh, ());
    let bar_panel = mgr.create_panel(
        &bar_surface,
        None,
        PanelRole::Bar,
        PanelLayer::Top,
        "bar:HEADLESS-1".to_owned(),
        &sh_qh,
        (),
    );
    bar_panel.set_geometry(0, 0, 1280, 30);
    bar_panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    bar_panel.set_visible(1);
    bar_surface.commit();

    // Mount `bar-tooltip` on Overlay layer with `PanelRole::Hud`, deliberately overlapping the
    // bar surface at (40, 0, 200, 56) so any broken hit-test would steal pointer focus and cause
    // hover-oscillation flicker.
    let tooltip_surface = wl_comp.create_surface(&sh_qh, ());
    let tooltip_panel = mgr.create_panel(
        &tooltip_surface,
        None,
        PanelRole::Hud,
        PanelLayer::Overlay,
        "bar-tooltip".to_owned(),
        &sh_qh,
        (),
    );
    tooltip_panel.set_geometry(40, 0, 200, 56);
    tooltip_panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    tooltip_panel.set_visible(1);
    tooltip_surface.commit();

    pump(
        &mut display,
        &mut state,
        &sh_conn,
        &mut sh_queue,
        &mut shell,
    );

    let bar_id = bar_surface.id();
    let tooltip_id = tooltip_surface.id();

    // Sweep pointer across the bar + overlapping `bar-tooltip` region.
    for (idx, x) in [60.0_f64, 100.0, 150.0, 200.0].into_iter().enumerate() {
        let pos: Point<f64, Logical> = (x, 15.0).into();
        state.apply_pointer_motion(pos, 100 + (idx as u32) * 16);
        pump(
            &mut display,
            &mut state,
            &sh_conn,
            &mut sh_queue,
            &mut shell,
        );

        let hit = state.shell_panel_under_pointer();
        assert!(
            matches!(hit, Some((FocusTarget::ShellPanel(_), _))),
            "pointer at ({x}, 15) must hit bar surface underneath overlapping bar-tooltip"
        );
    }

    assert_eq!(
        shell.pointer_enters,
        vec![bar_id.clone()],
        "pointer must enter bar ONCE and NEVER enter bar-tooltip: {:?}",
        shell.pointer_enters
    );
    assert!(
        shell.pointer_leaves.is_empty(),
        "sweeping across overlapping bar-tooltip must emit ZERO Leave events (no hover flicker): {:?}",
        shell.pointer_leaves
    );
    assert!(
        !shell.pointer_enters.contains(&tooltip_id),
        "bar-tooltip (PanelRole::Hud) must never receive wl_pointer.enter"
    );

    // Move pointer into the part of `bar-tooltip` below the bar strip (y = 42.0): must leave the
    // bar and still NOT enter `bar-tooltip`.
    state.apply_pointer_motion((120.0, 42.0).into(), 300);
    pump(
        &mut display,
        &mut state,
        &sh_conn,
        &mut sh_queue,
        &mut shell,
    );

    assert!(
        state.shell_panel_under_pointer().is_none(),
        "hit-testing inside standalone bar-tooltip HUD area must return None"
    );
    assert_eq!(shell.pointer_leaves, vec![bar_id]);
    assert!(
        !shell.pointer_enters.contains(&tooltip_id),
        "bar-tooltip must remain strictly click-through"
    );
}

// ============================================================================
// Test 3: Real two-process `kylver-compositor` + `kylver-shell` E2E
// ============================================================================

#[test]
fn two_process_kylver_shell_mounts_bar_tooltip_and_dispatches_modals_workspaces_and_bar_toggle() {
    let shell_bin = resolve_or_build_shell_binary();
    let extensions_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
    assert!(
        extensions_dir.is_dir(),
        "expected bundled extensions at {}",
        extensions_dir.display()
    );

    let tmp = TempDir::new().expect("create isolated TempDir");
    let dirs = IsolatedEnvDirs::create_in(tmp.path());
    let wayland_sock = dirs.runtime.join("kylver-wp078-wayland.sock");
    let control_sock = dirs.runtime.join("kylver-wp078-control.sock");
    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let workflows_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");

    let config = CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(wayland_sock.to_string_lossy().into_owned()),
        initial_size: Size::new(1280, 720),
        layouts_dir: Some(layouts_dir),
        workflows_dir: Some(workflows_dir),
        control_socket: Some(control_sock.clone()),
        user_theme_path: Some(dirs.config.join("kylver/theme.toml")),
        keybinds_path: Some(dirs.config.join("kylver/keybinds.toml")),
        settings_socket_path: Some(dirs.runtime.join("kylver-settings.sock")),
        shell_ownership: ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    };
    let handle = spawn_headless(config).expect("spawn headless compositor");

    let send_mod_combo = |handle: &HeadlessHandle, shift: bool, key: u32| {
        handle
            .send_key(EVDEV_KEY_LEFTMETA, true)
            .expect("press Meta");
        if shift {
            handle
                .send_key(EVDEV_KEY_LEFTSHIFT, true)
                .expect("press Shift");
        }
        handle.send_key(key, true).expect("press key");
        handle.send_key(key, false).expect("release key");
        if shift {
            handle
                .send_key(EVDEV_KEY_LEFTSHIFT, false)
                .expect("release Shift");
        }
        handle
            .send_key(EVDEV_KEY_LEFTMETA, false)
            .expect("release Meta");
    };

    // --- Part A: Default mode with bundled extensions ---
    let mut guard_default = spawn_isolated_trusted_shell(
        &handle,
        &shell_bin,
        &[
            "--no-watchers".to_owned(),
            "--extensions-dir".to_owned(),
            extensions_dir.to_string_lossy().into_owned(),
        ],
        &dirs,
        &control_sock,
    );

    let panels: Vec<HeadlessPanelInfo> = poll_until_alive(
        "kylver-shell mounts bar:*, bar-tooltip, luau-modal, and hidden luau-hud",
        &mut guard_default,
        || {
            let panels = handle.shell_panels().ok()?;
            let bar_ok = panels.iter().any(|p| {
                p.panel_id.starts_with("bar:")
                    && p.role == "bar"
                    && p.visible
                    && p.last_frame_seq.is_some_and(|seq| seq >= 1)
            });
            let tooltip_ok = panels
                .iter()
                .any(|p| p.panel_id == "bar-tooltip" && p.role == "hud" && !p.visible);
            let modal_ok = panels
                .iter()
                .any(|p| p.panel_id == "luau-modal" && p.role == "modal" && !p.visible);
            let hud_ok = panels
                .iter()
                .any(|p| p.panel_id == "luau-hud" && p.role == "hud" && !p.visible);
            (bar_ok && tooltip_ok && modal_ok && hud_ok).then_some(panels)
        },
    );
    assert!(
        panels.iter().any(|p| p.panel_id == "bar-tooltip"),
        "bar-tooltip must be mounted in default mode"
    );

    // `Mod+6` -> switches active workspace to 6.
    send_mod_combo(&handle, false, EVDEV_KEY_6);
    poll_until_alive(
        "Mod+6 switches active workspace to 6",
        &mut guard_default,
        || {
            let snap = handle.compositor_snapshot().ok()?;
            (snap.active_workspace == 6).then_some(())
        },
    );

    // `Mod+Shift+B` -> hides status bar, second `Mod+Shift+B` restores it.
    send_mod_combo(&handle, true, EVDEV_KEY_B);
    poll_until_alive("Mod+Shift+B hides bar:*", &mut guard_default, || {
        let panels = handle.shell_panels().ok()?;
        panels
            .iter()
            .find(|p| p.panel_id.starts_with("bar:"))
            .and_then(|p| (!p.visible).then_some(()))
    });
    send_mod_combo(&handle, true, EVDEV_KEY_B);
    poll_until_alive(
        "second Mod+Shift+B restores bar:*",
        &mut guard_default,
        || {
            let panels = handle.shell_panels().ok()?;
            panels
                .iter()
                .find(|p| p.panel_id.starts_with("bar:"))
                .and_then(|p| p.visible.then_some(()))
        },
    );

    // `Mod+Shift+P` -> opens `kylver.menu-dialog` in `power` mode with committed Rune frame.
    send_mod_combo(&handle, true, EVDEV_KEY_P);
    let power_frame_seq = poll_until_alive(
        "Mod+Shift+P opens luau-modal (kylver.menu-dialog power mode)",
        &mut guard_default,
        || {
            let panels = handle.shell_panels().ok()?;
            panels
                .iter()
                .find(|p| p.panel_id == "luau-modal")
                .and_then(|p| p.last_frame_seq.filter(|&seq| p.visible && seq >= 1))
        },
    );

    // `Escape` dismisses `kylver.menu-dialog`.
    handle.send_key(EVDEV_KEY_ESC, true).expect("press Escape");
    handle
        .send_key(EVDEV_KEY_ESC, false)
        .expect("release Escape");
    poll_until_alive("Escape dismisses power modal", &mut guard_default, || {
        let panels = handle.shell_panels().ok()?;
        panels
            .iter()
            .find(|p| p.panel_id == "luau-modal")
            .and_then(|p| (!p.visible).then_some(()))
    });

    // `Mod+Slash` -> opens `kylver.menu-dialog` in `keybindings` mode with a fresh Rune frame.
    send_mod_combo(&handle, false, EVDEV_KEY_SLASH);
    let keybindings_frame_seq = poll_until_alive(
        "Mod+Slash opens luau-modal (kylver.menu-dialog keybindings mode)",
        &mut guard_default,
        || {
            let panels = handle.shell_panels().ok()?;
            panels
                .iter()
                .find(|p| p.panel_id == "luau-modal")
                .and_then(|p| {
                    p.last_frame_seq
                        .filter(|&seq| p.visible && seq > power_frame_seq)
                })
        },
    );
    assert!(
        keybindings_frame_seq > power_frame_seq,
        "keybindings modal must commit a fresh frame seq > power_frame_seq ({power_frame_seq})"
    );

    handle.send_key(EVDEV_KEY_ESC, true).expect("press Escape");
    handle
        .send_key(EVDEV_KEY_ESC, false)
        .expect("release Escape");
    poll_until_alive(
        "Escape dismisses keybindings modal",
        &mut guard_default,
        || {
            let panels = handle.shell_panels().ok()?;
            panels
                .iter()
                .find(|p| p.panel_id == "luau-modal")
                .and_then(|p| (!p.visible).then_some(()))
        },
    );

    guard_default.kill_and_wait();
    poll_until("first kylver-shell disconnects cleanly", || {
        let panels = handle.shell_panels().ok()?;
        panels.is_empty().then_some(())
    });

    // --- Part B: `--no-extensions` mode STILL mounts `bar-tooltip` alongside `bar:*` ---
    let mut guard_no_ext = spawn_isolated_trusted_shell(
        &handle,
        &shell_bin,
        &["--no-watchers".to_owned(), "--no-extensions".to_owned()],
        &dirs,
        &control_sock,
    );

    let no_ext_panels = poll_until_alive(
        "kylver-shell --no-extensions mounts bar:* and bar-tooltip",
        &mut guard_no_ext,
        || {
            let panels = handle.shell_panels().ok()?;
            let bar_ok = panels.iter().any(|p| {
                p.panel_id.starts_with("bar:")
                    && p.role == "bar"
                    && p.visible
                    && p.last_frame_seq.is_some_and(|seq| seq >= 1)
            });
            let tooltip_ok = panels
                .iter()
                .any(|p| p.panel_id == "bar-tooltip" && p.role == "hud" && !p.visible);
            (bar_ok && tooltip_ok).then_some(panels)
        },
    );
    assert!(
        !no_ext_panels
            .iter()
            .any(|p| p.panel_id == "luau-modal" || p.panel_id == "luau-hud"),
        "--no-extensions must not mount Luau overlay surfaces"
    );

    guard_no_ext.kill_and_wait();
    handle.stop().expect("stop headless compositor");
}
