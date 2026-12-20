// SPDX-License-Identifier: MIT

//! Real two-process headless end-to-end integration tests:
//! `kylver-compositor` (`spawn_headless`) + standalone GPU-free `kylver-settings` binary
//! rendering over `kylver_rune_surface_v1` `memfd` bridge, exercising single-instance navigation,
//! `ControlRequest::Settings`, `ControlRequest::WorkflowReload`, and clean `xdg_toplevel::close`
//! shutdown without touching the host display, D-Bus, or `$HOME`.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use kylver_compositor::{BackendKind, CompositorConfig, spawn_headless};
use kylver_core::Size;
use kylver_protocol::ipc::{ControlRequest, ControlResponse, WindowSummary, send_request};
use tempfile::TempDir;

const POLL_TIMEOUT: Duration = Duration::from_secs(15);
const POLL_STEP: Duration = Duration::from_millis(25);
const SETTINGS_APP_ID: &str = "org.kylver.Settings";

static SETTINGS_BIN_PATH: OnceLock<PathBuf> = OnceLock::new();
static SHELL_BIN_PATH: OnceLock<PathBuf> = OnceLock::new();

fn resolve_or_build_shell_binary() -> PathBuf {
    SHELL_BIN_PATH
        .get_or_init(|| {
            let candidate = kylver_compositor::shell_protocol::resolve_shell_binary(None);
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
            let built = kylver_compositor::shell_protocol::resolve_shell_binary(None);
            assert!(
                built.is_file(),
                "expected built kylver-shell binary at {}",
                built.display()
            );
            built
        })
        .clone()
}

fn find_settings_binary() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    for ancestor in dir.ancestors().take(6) {
        let candidate = ancestor.join("kylver-settings");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let workspace_bin = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .join(profile)
        .join("kylver-settings");
    workspace_bin.is_file().then_some(workspace_bin)
}

fn resolve_or_build_settings_binary() -> PathBuf {
    SETTINGS_BIN_PATH
        .get_or_init(|| {
            if let Some(found) = find_settings_binary() {
                return found;
            }

            let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let mut cmd = Command::new(cargo);
            cmd.arg("build")
                .arg("--manifest-path")
                .arg(&manifest_path)
                .args(["-p", "kylver-settings"]);
            if !cfg!(debug_assertions) {
                cmd.arg("--release");
            }
            let status = cmd
                .status()
                .expect("failed to invoke cargo build -p kylver-settings");
            assert!(
                status.success(),
                "cargo build -p kylver-settings exited with {status}"
            );

            find_settings_binary().expect("expected built kylver-settings binary in target dir")
        })
        .clone()
}

struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    const fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn try_wait_exit(&mut self) -> Option<std::process::ExitStatus> {
        let child = self.child.as_mut()?;
        child.try_wait().ok().flatten()
    }

    fn kill_and_wait(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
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

fn ipc_ok(socket: &Path, req: &ControlRequest) -> (String, Option<serde_json::Value>) {
    let resp = send_request(socket, req).expect("send control IPC request");
    match resp {
        ControlResponse::Ok { message, data } => (message.unwrap_or_default(), data),
        ControlResponse::Err { message } => {
            panic!("expected Ok response for {req:?}, got Err({message})");
        }
    }
}

fn window_list(socket: &Path) -> Vec<WindowSummary> {
    let (_, data) = ipc_ok(socket, &ControlRequest::WindowList);
    serde_json::from_value(data.expect("WindowList must include data"))
        .expect("deserialize Vec<WindowSummary>")
}

struct SettingsSession {
    handle: kylver_compositor::HeadlessHandle,
    settings_bin: PathBuf,
    runtime_dir: PathBuf,
    config_dir: PathBuf,
    home_dir: PathBuf,
    control_sock: PathBuf,
    keybinds_path: PathBuf,
    _tmp: TempDir,
}

impl SettingsSession {
    fn start(settings_bin: PathBuf, wayland: &str, control: &str) -> Self {
        let tmp = TempDir::new().expect("create isolated TempDir");
        let runtime_dir = tmp.path().join("runtime");
        let config_dir = tmp.path().join("config");
        let home_dir = tmp.path().join("home");
        fs::create_dir_all(&runtime_dir).expect("create runtime dir");
        fs::create_dir_all(&config_dir).expect("create config dir");
        fs::create_dir_all(&home_dir).expect("create home dir");

        let wayland_sock = runtime_dir.join(wayland);
        let control_sock = runtime_dir.join(control);
        let settings_sock = runtime_dir.join("kylver-settings.sock");
        let keybinds_path = config_dir.join("kylver/keybinds.toml");
        let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let workflows_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");

        let config = CompositorConfig {
            backend: BackendKind::Headless,
            socket_name: Some(wayland_sock.to_string_lossy().into_owned()),
            initial_size: Size::new(1280, 800),
            layouts_dir: Some(layouts_dir),
            workflows_dir: Some(workflows_dir),
            control_socket: Some(control_sock.clone()),
            user_theme_path: Some(config_dir.join("kylver/theme.toml")),
            keybinds_path: Some(keybinds_path.clone()),
            settings_socket_path: Some(settings_sock),
            shell_ownership: kylver_compositor::ShellOwnershipMode::Disabled,
            ..CompositorConfig::default()
        };
        let handle = spawn_headless(config).expect("spawn headless compositor");
        Self {
            handle,
            settings_bin,
            runtime_dir,
            config_dir,
            home_dir,
            control_sock,
            keybinds_path,
            _tmp: tmp,
        }
    }

    fn command(&self, page: Option<&str>) -> Command {
        let mut cmd = Command::new(&self.settings_bin);
        if let Some(slug) = page {
            cmd.arg(slug);
        }
        cmd.env("WAYLAND_DISPLAY", self.handle.socket_path())
            .env("KYLVER_SOCKET", &self.control_sock)
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env("XDG_CONFIG_HOME", &self.config_dir)
            .env("XDG_STATE_HOME", self.home_dir.join(".local/state"))
            .env("XDG_CACHE_HOME", self.home_dir.join(".cache"))
            .env("HOME", &self.home_dir)
            .env_remove("DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("WAYLAND_SOCKET")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd
    }

    fn first_frame(&self, label: &str) -> u32 {
        poll_until(label, || {
            let surfaces = self.handle.rune_surfaces().ok()?;
            surfaces
                .into_iter()
                .find(|s| s.has_ring && s.logical_width > 0 && s.logical_height > 0)
                .and_then(|s| s.last_frame_seq)
                .filter(|&seq| seq >= 1)
        })
    }

    fn next_frame(&self, label: &str, previous: u32) -> u32 {
        poll_until(label, || {
            let surfaces = self.handle.rune_surfaces().ok()?;
            surfaces
                .into_iter()
                .find(|s| s.has_ring)
                .and_then(|s| s.last_frame_seq)
                .filter(|&seq| seq > previous)
        })
    }

    fn navigate_to_keybinds(&self, first_seq: u32) -> u32 {
        // 3. Single-instance handoff: launching `kylver-settings keybinds` reuses the running window
        //    over `$XDG_RUNTIME_DIR/kylver-settings.sock`, exits 0, and triggers a fresh frame.
        let second_status = self
            .command(Some("keybinds"))
            .status()
            .expect("run second kylver-settings single-instance invocation");
        assert!(
            second_status.success(),
            "second kylver-settings invocation must exit 0 after signaling running instance"
        );

        let navigated_seq = self.next_frame(
            "running kylver-settings advances frame_seq on navigation",
            first_seq,
        );
        assert!(navigated_seq > first_seq);

        // Confirm there is still only ONE `org.kylver.Settings` window.
        let settings_windows: Vec<_> = window_list(&self.control_sock)
            .into_iter()
            .filter(|w| w.app_id == SETTINGS_APP_ID)
            .collect();
        assert_eq!(settings_windows.len(), 1);
        navigated_seq
    }

    fn navigate_to_system(&self, settings_win: &WindowSummary, navigated_seq: u32) {
        // 4. Verify `ControlRequest::Settings` focuses the running `org.kylver.Settings` window
        //    AND delivers the navigation message over the isolated single-instance Unix socket so
        //    the running child advances its committed `frame_seq`.
        let (settings_msg, settings_data) = ipc_ok(
            &self.control_sock,
            &ControlRequest::Settings {
                page: Some("system".to_owned()),
            },
        );
        assert_eq!(settings_msg, "Focused Kylver Settings");
        let settings_payload = settings_data.expect("Settings response payload");
        assert_eq!(settings_payload["focused"], serde_json::json!(true));
        assert_eq!(
            settings_payload["window_id"],
            serde_json::json!(settings_win.id)
        );
        assert_eq!(settings_payload["page"], serde_json::json!("system"));

        let ipc_navigated_seq = self.next_frame(
        "ControlRequest::Settings reaches isolated kylver-settings child and commits fresh frame",
navigated_seq);
        assert!(ipc_navigated_seq > navigated_seq);
    }

    fn reload_keybinds(&self) {
        // 5. Write a keybind override into the isolated TempDir `keybinds.toml` and verify
        //    `ControlRequest::WorkflowReload` picks it up without touching host `$HOME`.
        fs::create_dir_all(self.keybinds_path.parent().expect("keybinds parent"))
            .expect("create kylver dir");
        fs::write(
            &self.keybinds_path,
            "[bindings]\nlauncher_toggle = \"Mod+D\"\n",
        )
        .expect("write isolated keybinds.toml");

        let (wf_msg, wf_data) = ipc_ok(&self.control_sock, &ControlRequest::WorkflowReload);
        assert_eq!(wf_msg, "Workflows reloaded");
        let wf_payload = wf_data.expect("WorkflowReload must include payload");
        assert!(
            wf_payload
                .get("workflows")
                .and_then(serde_json::Value::as_array)
                .is_some(),
            "WorkflowReload must report loaded workflows"
        );
        assert_eq!(
            wf_payload["override_count"],
            serde_json::json!(1),
            "WorkflowReload must load the isolated TempDir keybinds.toml override"
        );
    }

    fn close(&self, settings_win: &WindowSummary, guard: &mut ChildGuard) {
        // 6. Send `ControlRequest::WindowClose` (`xdg_toplevel::close`) and verify clean exit `0`
        //    plus full compositor window & rune-surface cleanup.
        let _ = ipc_ok(
            &self.control_sock,
            &ControlRequest::WindowClose {
                id: Some(settings_win.id),
            },
        );

        let exit_status = poll_until("kylver-settings exits cleanly after WindowClose", || {
            guard.try_wait_exit()
        });
        assert!(
            exit_status.success(),
            "kylver-settings must exit 0 after xdg_toplevel::close, got {exit_status}"
        );
        // Clear guard handle now that child exited cleanly.
        guard.child = None;

        poll_until(
            "compositor removes closed settings window and rune surface",
            || {
                let no_win = window_list(&self.control_sock).is_empty();
                let no_surf = self.handle.rune_surfaces().ok()?.is_empty();
                (no_win && no_surf).then_some(())
            },
        );
    }

    fn launch_from_menu(&self) -> ChildGuard {
        // 2. Open Start Menu, then launch kylver-settings (mirroring Start Menu launch).
        let _ = ipc_ok(
            &self.control_sock,
            &ControlRequest::Launcher {
                action: kylver_protocol::ipc::LauncherAction::Show,
                route: None,
                item_id: None,
            },
        );
        let _ = poll_until("launcher opens", || {
            let panels = self.handle.shell_panels().ok()?;
            panels
                .into_iter()
                .find(|p| p.panel_id == "launcher" && p.visible)
        });

        let settings_child = self.command(None).spawn().expect("spawn kylver-settings");
        let mut settings_guard = ChildGuard::new(settings_child);

        let _ = ipc_ok(
            &self.control_sock,
            &ControlRequest::Launcher {
                action: kylver_protocol::ipc::LauncherAction::Close,
                route: None,
                item_id: None,
            },
        );

        let _settings_win = poll_until("kylver-settings window maps", || {
            assert!(
                settings_guard.try_wait_exit().is_none(),
                "kylver-settings exited prematurely"
            );
            window_list(&self.control_sock)
                .into_iter()
                .find(|w| w.app_id == SETTINGS_APP_ID)
        });
        self.first_frame("kylver-settings commits memfd frame");
        settings_guard
    }

    fn check_extension_catalog(&self, shell_guard: &mut ChildGuard) {
        // Also explicitly verify large `list-extensions` (>4 KiB) streams cleanly over `shell_reply_fd`
        // without disconnecting `kylver-shell`.
        let (_, ext_data) = ipc_ok(
            &self.control_sock,
            &ControlRequest::ShellDispatch {
                target: "settings".to_owned(),
                action: "list-extensions".to_owned(),
                args: Vec::new(),
            },
        );
        let ext_arr = ext_data
            .expect("list-extensions data")
            .as_array()
            .expect("list-extensions array")
            .clone();
        assert!(
            ext_arr.len() >= 10,
            "expected full bundled extension catalog via shell_reply_fd, got {}",
            ext_arr.len()
        );
        assert!(
            shell_guard.try_wait_exit().is_none(),
            "kylver-shell must remain alive after large list-extensions reply"
        );
    }
}

#[test]
fn kylver_settings_e2e_memfd_render_single_instance_workflow_reload_and_clean_close() {
    let settings_bin = resolve_or_build_settings_binary();
    let session = SettingsSession::start(
        settings_bin,
        "kylver-settings-e2e.sock",
        "kylver-control.sock",
    );
    // 1. Spawn real standalone GPU-free `kylver-settings appearance`.
    let child = session
        .command(Some("appearance"))
        .spawn()
        .expect("spawn kylver-settings binary");
    let mut guard = ChildGuard::new(child);

    // 2. Verify compositor tracks `org.kylver.Settings` as a managed xdg_toplevel AND receives
    //    a live `kylver_rune_surface_v1` memfd ring + committed frame.
    let settings_win = poll_until("org.kylver.Settings toplevel window", || {
        assert!(
            guard.try_wait_exit().is_none(),
            "kylver-settings exited unexpectedly before mapping its window"
        );
        window_list(&session.control_sock)
            .into_iter()
            .find(|w| w.app_id == SETTINGS_APP_ID)
    });
    assert_eq!(settings_win.title, "Kylver Settings");

    let first_seq = session.first_frame("kylver-settings memfd ring + committed frame");
    let navigated_seq = session.navigate_to_keybinds(first_seq);
    session.navigate_to_system(&settings_win, navigated_seq);
    session.reload_keybinds();
    session.close(&settings_win, &mut guard);
    session
        .handle
        .stop()
        .expect("stop headless compositor cleanly");
}

#[test]
fn kylver_shell_bar_survives_when_settings_runs_on_memfd_bridge() {
    let settings_bin = resolve_or_build_settings_binary();
    let shell_bin = resolve_or_build_shell_binary();

    let session = SettingsSession::start(
        settings_bin,
        "kylver-3proc-wayland.sock",
        "kylver-3proc-control.sock",
    );
    let handle = &session.handle;
    let shell_child = handle
        .spawn_trusted_shell(Some(shell_bin), vec!["--no-watchers".to_owned()])
        .expect("spawn trusted kylver-shell");
    let mut shell_guard = ChildGuard::new(shell_child);

    // 1. Wait for bar panel to mount and commit a frame.
    let bar_before = poll_until("kylver-shell bar mounts and commits frame", || {
        assert!(
            shell_guard.try_wait_exit().is_none(),
            "kylver-shell exited prematurely"
        );
        let panels = handle.shell_panels().ok()?;
        panels
            .into_iter()
            .find(|p| p.panel_id.starts_with("bar:") && p.visible && p.last_frame_seq.is_some())
    });

    let mut settings_guard = session.launch_from_menu();
    thread::sleep(Duration::from_millis(200));

    assert!(
        shell_guard.try_wait_exit().is_none(),
        "kylver-shell must still be alive after kylver-settings starts"
    );
    let panels_after = handle.shell_panels().expect("shell_panels");
    let bar_after = panels_after
        .iter()
        .find(|p| p.panel_id == bar_before.panel_id)
        .expect("bar must still be mounted after kylver-settings starts");
    assert!(bar_after.visible, "bar must remain visible");
    assert!(bar_after.width > 0 && bar_after.height > 0);

    session.check_extension_catalog(&mut shell_guard);

    settings_guard.kill_and_wait();
    shell_guard.kill_and_wait();
    session
        .handle
        .stop()
        .expect("stop headless compositor cleanly");
}
