// SPDX-License-Identifier: MIT

//! Live shell process, isolated XDG environment and panel transitions.
use super::{
    EVDEV_KEY_6, EVDEV_KEY_B, EVDEV_KEY_ESC, EVDEV_KEY_LEFTMETA, EVDEV_KEY_LEFTSHIFT, EVDEV_KEY_P,
    EVDEV_KEY_SLASH,
};
use kylver_compositor::{
    BackendKind, CompositorConfig, HeadlessHandle, HeadlessPanelInfo, ShellOwnershipMode,
    shell_protocol::resolve_shell_binary, spawn_headless,
};
use kylver_core::Size;
use std::{
    os::fd::{AsFd, AsRawFd},
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

const POLL_TIMEOUT: Duration = Duration::from_secs(15);
const POLL_STEP: Duration = Duration::from_millis(20);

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
    control_sock: PathBuf,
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
            control_sock: root.join("runtime/kylver-wp078-control.sock"),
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
        .env("KYLVER_SOCKET", &dirs.control_sock)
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
    poll_until(label, || {
        let result = check();
        if result.is_none() {
            guard.assert_running(label);
        }
        result
    })
}

pub(super) fn run_shell_scenarios() {
    let shell_bin = resolve_or_build_shell_binary();
    let extensions_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
    assert!(
        extensions_dir.is_dir(),
        "expected bundled extensions at {}",
        extensions_dir.display()
    );

    let tmp = TempDir::new().expect("create isolated TempDir");
    let dirs = IsolatedEnvDirs::create_in(tmp.path());
    let handle = start_compositor(&dirs);

    let mut guard_default = spawn_isolated_trusted_shell(
        &handle,
        &shell_bin,
        &[
            "--no-watchers".to_owned(),
            "--extensions-dir".to_owned(),
            extensions_dir.to_string_lossy().into_owned(),
        ],
        &dirs,
    );
    assert_default_panels(&handle, &mut guard_default);
    exercise_workspace_and_bar(&handle, &mut guard_default);
    exercise_modals(&handle, &mut guard_default);
    guard_default.kill_and_wait();
    poll_until("first kylver-shell disconnects cleanly", || {
        let panels = handle.shell_panels().ok()?;
        panels.is_empty().then_some(())
    });

    let mut guard_no_ext = spawn_isolated_trusted_shell(
        &handle,
        &shell_bin,
        &["--no-watchers".to_owned(), "--no-extensions".to_owned()],
        &dirs,
    );
    assert_no_extension_panels(&handle, &mut guard_no_ext);
    guard_no_ext.kill_and_wait();
    handle.stop().expect("stop headless compositor");
}

fn start_compositor(dirs: &IsolatedEnvDirs) -> HeadlessHandle {
    let wayland_sock = dirs.runtime.join("kylver-wp078-wayland.sock");
    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let workflows_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");

    let config = CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(wayland_sock.to_string_lossy().into_owned()),
        initial_size: Size::new(1280, 720),
        layouts_dir: Some(layouts_dir),
        workflows_dir: Some(workflows_dir),
        control_socket: Some(dirs.control_sock.clone()),
        user_theme_path: Some(dirs.config.join("kylver/theme.toml")),
        keybinds_path: Some(dirs.config.join("kylver/keybinds.toml")),
        settings_socket_path: Some(dirs.runtime.join("kylver-settings.sock")),
        shell_ownership: ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    };
    spawn_headless(config).expect("spawn headless compositor")
}

fn send_mod_combo(handle: &HeadlessHandle, shift: bool, key: u32) {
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
}

fn bar_ready(p: &HeadlessPanelInfo) -> bool {
    p.panel_id.starts_with("bar:")
        && p.role == "bar"
        && p.visible
        && p.last_frame_seq.is_some_and(|seq| seq >= 1)
}

fn hidden_panel(panels: &[HeadlessPanelInfo], id: &str, role: &str) -> bool {
    panels
        .iter()
        .any(|p| p.panel_id == id && p.role == role && !p.visible)
}

fn assert_default_panels(handle: &HeadlessHandle, guard: &mut ShellChildGuard) {
    let panels: Vec<HeadlessPanelInfo> = poll_until_alive(
        "kylver-shell mounts bar:*, bar-tooltip, luau-modal, and hidden luau-hud",
        guard,
        || {
            let panels = handle.shell_panels().ok()?;
            let bar_ok = panels.iter().any(bar_ready);
            let tooltip_ok = hidden_panel(&panels, "bar-tooltip", "hud");
            let modal_ok = hidden_panel(&panels, "luau-modal", "modal");
            let hud_ok = hidden_panel(&panels, "luau-hud", "hud");
            (bar_ok && tooltip_ok && modal_ok && hud_ok).then_some(panels)
        },
    );
    assert!(
        panels.iter().any(|p| p.panel_id == "bar-tooltip"),
        "bar-tooltip must be mounted in default mode"
    );
}

fn exercise_workspace_and_bar(handle: &HeadlessHandle, guard: &mut ShellChildGuard) {
    send_mod_combo(handle, false, EVDEV_KEY_6);
    poll_until_alive("Mod+6 switches active workspace to 6", guard, || {
        let snap = handle.compositor_snapshot().ok()?;
        (snap.outputs.first()?.active_workspace == 6).then_some(())
    });

    // `Mod+Shift+B` -> hides status bar, second `Mod+Shift+B` restores it.
    send_mod_combo(handle, true, EVDEV_KEY_B);
    poll_until_alive("Mod+Shift+B hides bar:*", guard, || {
        let panels = handle.shell_panels().ok()?;
        panels
            .iter()
            .find(|p| p.panel_id.starts_with("bar:"))
            .and_then(|p| (!p.visible).then_some(()))
    });
    send_mod_combo(handle, true, EVDEV_KEY_B);
    poll_until_alive("second Mod+Shift+B restores bar:*", guard, || {
        let panels = handle.shell_panels().ok()?;
        panels
            .iter()
            .find(|p| p.panel_id.starts_with("bar:"))
            .and_then(|p| p.visible.then_some(()))
    });
}

fn exercise_modals(handle: &HeadlessHandle, guard: &mut ShellChildGuard) {
    send_mod_combo(handle, true, EVDEV_KEY_P);
    let power_frame_seq = poll_until_alive(
        "Mod+Shift+P opens luau-modal (kylver.menu-dialog power mode)",
        guard,
        || {
            let panels = handle.shell_panels().ok()?;
            panels
                .iter()
                .find(|p| p.panel_id == "luau-modal")
                .and_then(|p| p.last_frame_seq.filter(|&seq| p.visible && seq >= 1))
        },
    );

    dismiss_modal(handle, guard, "Escape dismisses power modal");

    // `Mod+Slash` -> opens `kylver.menu-dialog` in `keybindings` mode with a fresh Rune frame.
    send_mod_combo(handle, false, EVDEV_KEY_SLASH);
    let keybindings_frame_seq = poll_until_alive(
        "Mod+Slash opens luau-modal (kylver.menu-dialog keybindings mode)",
        guard,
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

    dismiss_modal(handle, guard, "Escape dismisses keybindings modal");
}

fn dismiss_modal(handle: &HeadlessHandle, guard: &mut ShellChildGuard, label: &str) {
    handle.send_key(EVDEV_KEY_ESC, true).expect("press Escape");
    handle
        .send_key(EVDEV_KEY_ESC, false)
        .expect("release Escape");
    poll_until_alive(label, guard, || {
        let panels = handle.shell_panels().ok()?;
        panels
            .iter()
            .find(|p| p.panel_id == "luau-modal")
            .and_then(|p| (!p.visible).then_some(()))
    });
}

fn assert_no_extension_panels(handle: &HeadlessHandle, guard: &mut ShellChildGuard) {
    let no_ext_panels = poll_until_alive(
        "kylver-shell --no-extensions mounts bar:* and bar-tooltip",
        guard,
        || {
            let panels = handle.shell_panels().ok()?;
            let bar_ok = panels.iter().any(bar_ready);
            let tooltip_ok = hidden_panel(&panels, "bar-tooltip", "hud");
            (bar_ok && tooltip_ok).then_some(panels)
        },
    );
    assert!(
        !no_ext_panels
            .iter()
            .any(|p| p.panel_id == "luau-modal" || p.panel_id == "luau-hud"),
        "--no-extensions must not mount Luau overlay surfaces"
    );
}
