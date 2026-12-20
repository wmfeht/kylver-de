// SPDX-License-Identifier: MIT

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

#[path = "hardware_keys_and_tooltips_e2e/two_process.rs"]
mod two_process;

use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use kylver_compositor::{
    focus::FocusTarget,
    state::{ClientState, KylverState},
};
use kylver_core::{Action, Size, WindowId};
use kylver_protocol::wayland::client::{
    kylver_shell_manager_v1::{
        self, KeyboardInteractivity, KylverShellManagerV1, PanelLayer, PanelRole,
    },
    kylver_shell_panel_v1::KylverShellPanelV1,
};
use kylver_tokens::ThemeStore;
use smithay::{
    backend::input::{KeyState, Keycode},
    reexports::wayland_server::{Client, Display},
    utils::{Logical, Point},
};
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::ObjectId,
    delegate_noop,
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_output::WlOutput,
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
    ext_session_lock_v1::{self, ExtSessionLockV1},
};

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

struct WaylandClient<D> {
    _registry: WlRegistry,
    events: D,
    qh: QueueHandle<D>,
    queue: EventQueue<D>,
    conn: Connection,
    _server: Client,
}

impl<D: Default + Dispatch<WlRegistry, ()> + 'static> WaylandClient<D> {
    fn connect(server: Client, conn: Connection) -> Self {
        let queue = conn.new_event_queue::<D>();
        let qh = queue.handle();
        let events = D::default();
        let registry = conn.display().get_registry(&qh, ());
        Self {
            _registry: registry,
            events,
            qh,
            queue,
            conn,
            _server: server,
        }
    }

    fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        for _ in 0..8 {
            let _ = self.conn.flush();
            display.dispatch_clients(state).expect("server dispatch");
            display.flush_clients().expect("server flush");
            let _ = self.queue.dispatch_pending(&mut self.events);
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.events);
        }
    }
}

fn connect_shell(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> WaylandClient<TrustedShellTestClient> {
    let (sh_srv, sh_cli) = UnixStream::pair().expect("shell socket pair");
    let server = display
        .handle()
        .insert_client(sh_srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");
    let conn = Connection::from_socket(sh_cli).expect("connect shell");
    let mut shell = WaylandClient::connect(server, conn);
    shell.pump(display, state);
    shell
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
    (width, height): (u32, u32),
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

delegate_noop!(TrustedShellTestClient: ignore WlCompositor);

delegate_noop!(TrustedShellTestClient: ignore WlSurface);

delegate_noop!(TrustedShellTestClient: ignore WlSeat);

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

delegate_noop!(TrustedShellTestClient: ignore KylverShellPanelV1);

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

delegate_noop!(LockTestClient: ignore WlCompositor);
delegate_noop!(LockTestClient: ignore WlSurface);
delegate_noop!(LockTestClient: ignore WlShm);
delegate_noop!(LockTestClient: ignore WlShmPool);
delegate_noop!(LockTestClient: ignore WlBuffer);
delegate_noop!(LockTestClient: ignore WlOutput);
delegate_noop!(LockTestClient: ignore ExtSessionLockManagerV1);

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
    let mut shell = connect_shell(&mut display, &mut state);
    assert!(
        shell.events.manager.is_some(),
        "trusted shell must bind kylver_shell_manager_v1"
    );

    let marker_file = install_terminal_probe(&tmp, &mut state);

    // Add a managed window on workspace 1 so `Mod+Shift+9` moves it cleanly.
    let win_id = WindowId(77);
    state.dispatch(Action::WindowAdded { id: win_id });
    assert_eq!(state.core.active_workspace(), 1);

    shell.events.shell_commands.clear();
    shell.events.bar_commands.clear();
    let mut time = 100_u32;

    exercise_unlocked_keys(&mut state, &mut time, win_id);

    shell.pump(&mut display, &mut state);

    assert_unlocked_commands(&shell.events);

    // 4. Activate real `ext-session-lock-v1` session lock and verify lock-screen gating!
    let (lk_srv, lk_cli) = UnixStream::pair().expect("lock socket pair");
    let lk_handle = display
        .handle()
        .insert_client(lk_srv, Arc::new(ClientState::default()))
        .expect("insert locker client");
    let lk_conn = Connection::from_socket(lk_cli).expect("connect locker");
    let mut locker = WaylandClient::<LockTestClient>::connect(lk_handle, lk_conn);
    locker.pump(&mut display, &mut state);

    let lock_mgr = locker
        .events
        .lock_manager
        .clone()
        .expect("ext_session_lock_manager_v1 bound");
    let lock = lock_mgr.lock(&locker.qh, ());
    let lock_wl_surface = locker
        .events
        .compositor
        .as_ref()
        .expect("locker wl_compositor")
        .create_surface(&locker.qh, ());
    let output = locker.events.output.as_ref().expect("locker wl_output");
    let _lock_surface = lock.get_lock_surface(&lock_wl_surface, output, &locker.qh, ());
    locker.pump(&mut display, &mut state);

    let _lock_buffer = commit_lock_frame(&locker, &lock_wl_surface);
    present_lock_frame(&mut display, &mut state, &mut locker);
    exercise_locked_keys(&mut display, &mut state, &mut shell, &mut time);
    thread::sleep(Duration::from_millis(80));
    assert!(
        !marker_file.exists(),
        "Mod+Return must NOT spawn terminal while locked"
    );

    // Clean unlock.
    lock.unlock_and_destroy();
    locker.pump(&mut display, &mut state);
    assert!(!state.core.is_locked());
}

fn install_terminal_probe(tmp: &TempDir, state: &mut KylverState) -> PathBuf {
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

    marker_file
}

fn exercise_unlocked_keys(state: &mut KylverState, time: &mut u32, win_id: WindowId) {
    // 1. Hardware keys: volume up, mute, mic mute, media play/pause, display brightness up.
    tap_key(state, EVDEV_KEY_VOLUMEUP, time);
    tap_key(state, EVDEV_KEY_MUTE, time);
    tap_key(state, EVDEV_KEY_MICMUTE, time);
    tap_key(state, EVDEV_KEY_PLAYPAUSE, time);
    tap_key(state, EVDEV_KEY_BRIGHTNESSUP, time);

    // 2. Workspaces: `Mod+6`, back to `Mod+1`, then `Mod+Shift+9` to move focused window to ws 9.
    tap_mod_key(state, false, EVDEV_KEY_6, time);
    assert_eq!(state.core.active_workspace(), 6);
    tap_mod_key(state, false, EVDEV_KEY_1, time);
    assert_eq!(state.core.active_workspace(), 1);
    tap_mod_key(state, true, EVDEV_KEY_9, time);
    assert_eq!(state.core.workspace_window_order(9), vec![win_id]);

    // 3. Modals & bar toggle: `Mod+Shift+P` (power), `Mod+Slash` (keybindings), `Mod+Shift+B` (bar).
    tap_mod_key(state, true, EVDEV_KEY_P, time);
    tap_mod_key(state, false, EVDEV_KEY_SLASH, time);
    tap_mod_key(state, true, EVDEV_KEY_B, time);
}

fn assert_unlocked_commands(shell: &TrustedShellTestClient) {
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
}

fn exercise_locked_keys(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    shell: &mut WaylandClient<TrustedShellTestClient>,
    time: &mut u32,
) {
    shell.events.shell_commands.clear();
    let _ = state.session_lock.take_pending_media_keys();

    // Allowed while locked: `XF86AudioRaiseVolume`.
    tap_key(state, EVDEV_KEY_VOLUMEUP, time);

    // Strictly blocked while locked: `Mod+Return`, `Mod+Shift+V`, `Mod+Shift+P`.
    tap_mod_key(state, false, EVDEV_KEY_ENTER, time);
    tap_mod_key(state, true, EVDEV_KEY_V, time);
    tap_mod_key(state, true, EVDEV_KEY_P, time);

    shell.pump(display, state);

    assert_eq!(
        shell.events.shell_commands,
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
}

fn commit_lock_frame(
    locker: &WaylandClient<LockTestClient>,
    lock_wl_surface: &WlSurface,
) -> (File, WlShmPool, WlBuffer) {
    let (_, cfg_w, cfg_h) = locker
        .events
        .last_configure
        .expect("lock surface configure");
    let (file, pool, shm_buf) = create_solid_shm_buffer(
        locker.events.shm.as_ref().expect("locker wl_shm"),
        &locker.qh,
        (cfg_w, cfg_h),
        [10, 12, 16, 255],
    );
    lock_wl_surface.attach(Some(&shm_buf), 0, 0);
    lock_wl_surface.damage_buffer(0, 0, cfg_w as i32, cfg_h as i32);
    lock_wl_surface.commit();
    (file, pool, shm_buf)
}

fn present_lock_frame(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    locker: &mut WaylandClient<LockTestClient>,
) {
    locker.pump(display, state);
    assert!(
        !locker.events.locked,
        "locker must not receive locked before locked frame presents"
    );
    assert!(state.mark_all_outputs_locked_frame_presented());
    locker.pump(display, state);

    assert!(
        locker.events.locked,
        "locker must receive ext_session_lock_v1.locked"
    );
    assert!(
        state.core.is_locked(),
        "compositor core must be in locked state"
    );
}

// ============================================================================
// Test 2: Compositor pointer hit-testing skips `bar-tooltip` (`PanelRole::Hud`)
// ============================================================================

#[test]
fn compositor_pointer_hit_testing_skips_bar_tooltip_hud_overlay() {
    let tmp = TempDir::new().expect("create isolated TempDir");
    let (mut display, mut state) =
        create_isolated_state(&tmp, "kylver-tooltip-hit-e2e.sock", Size::new(1280, 720));

    let mut shell = connect_shell(&mut display, &mut state);

    let wl_comp = shell.events.compositor.clone().expect("wl_compositor");
    let mgr = shell
        .events
        .manager
        .clone()
        .expect("kylver_shell_manager_v1");

    // Mount status bar on Top layer (0, 0, 1280, 30).
    let bar_surface = wl_comp.create_surface(&shell.qh, ());
    let bar_panel = mgr.create_panel(
        &bar_surface,
        None,
        PanelRole::Bar,
        PanelLayer::Top,
        "bar:HEADLESS-1".to_owned(),
        &shell.qh,
        (),
    );
    bar_panel.set_geometry(0, 0, 1280, 30);
    bar_panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    bar_panel.set_visible(1);
    bar_surface.commit();

    // Mount `bar-tooltip` on Overlay layer with `PanelRole::Hud`, deliberately overlapping the
    // bar surface at (40, 0, 200, 56) so any broken hit-test would steal pointer focus and cause
    // hover-oscillation flicker.
    let tooltip_surface = wl_comp.create_surface(&shell.qh, ());
    let tooltip_panel = mgr.create_panel(
        &tooltip_surface,
        None,
        PanelRole::Hud,
        PanelLayer::Overlay,
        "bar-tooltip".to_owned(),
        &shell.qh,
        (),
    );
    tooltip_panel.set_geometry(40, 0, 200, 56);
    tooltip_panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    tooltip_panel.set_visible(1);
    tooltip_surface.commit();

    shell.pump(&mut display, &mut state);

    let bar_id = bar_surface.id();
    let tooltip_id = tooltip_surface.id();

    sweep_bar(&mut display, &mut state, &mut shell);
    assert_bar_hover(&shell.events, &bar_id, &tooltip_id);
    // Below the bar, the tooltip alone must still be click-through.
    state.apply_pointer_motion((120.0, 42.0).into(), 300);
    shell.pump(&mut display, &mut state);
    assert_tooltip_click_through(&state, &shell.events, bar_id, &tooltip_id);
}

fn sweep_bar(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    shell: &mut WaylandClient<TrustedShellTestClient>,
) {
    // Sweep pointer across the bar + overlapping `bar-tooltip` region.
    for (idx, x) in [60.0_f64, 100.0, 150.0, 200.0].into_iter().enumerate() {
        let pos: Point<f64, Logical> = (x, 15.0).into();
        state.apply_pointer_motion(pos, 100 + (idx as u32) * 16);
        shell.pump(display, state);

        let hit = state.shell_panel_under_pointer();
        assert!(
            matches!(hit, Some((FocusTarget::ShellPanel(_), _))),
            "pointer at ({x}, 15) must hit bar surface underneath overlapping bar-tooltip"
        );
    }
}

fn assert_bar_hover(shell: &TrustedShellTestClient, bar_id: &ObjectId, tooltip_id: &ObjectId) {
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
        !shell.pointer_enters.contains(tooltip_id),
        "bar-tooltip (PanelRole::Hud) must never receive wl_pointer.enter"
    );
}

fn assert_tooltip_click_through(
    state: &KylverState,
    shell: &TrustedShellTestClient,
    bar_id: ObjectId,
    tooltip_id: &ObjectId,
) {
    assert!(
        state.shell_panel_under_pointer().is_none(),
        "hit-testing inside standalone bar-tooltip HUD area must return None"
    );
    assert_eq!(shell.pointer_leaves, vec![bar_id]);
    assert!(
        !shell.pointer_enters.contains(tooltip_id),
        "bar-tooltip must remain strictly click-through"
    );
}

// ============================================================================
// Test 3: Real two-process `kylver-compositor` + `kylver-shell` E2E
// ============================================================================

#[test]
fn two_process_kylver_shell_mounts_bar_tooltip_and_dispatches_modals_workspaces_and_bar_toggle() {
    two_process::run_shell_scenarios();
}
