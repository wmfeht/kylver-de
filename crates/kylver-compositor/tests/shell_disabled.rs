// SPDX-License-Identifier: MIT

mod common;

use std::{
    collections::HashSet,
    ffi::CString,
    fs,
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use kylver_compositor::{
    BackendKind, HeadlessHandle, LockerSupervisor, ShellDisableReason, ShellOwnershipMode,
    ShellSupervisor, resolve_shell_enabled, spawn_headless, state::KylverState,
};
use kylver_core::{Action, OutputInsets, SessionLockPhase, Size};
use kylver_protocol::{
    ipc::{
        CaptureAction, CaptureOverlayMode, ControlRequest, ControlResponse, LockAction,
        OverviewAction, send_request,
    },
    wayland::client::kylver_shell_manager_v1::{self, KylverShellManagerV1},
};
use kylver_tokens::{LockProcessConfig, LockerCommandConfig};
use rustix::fs::MemfdFlags;
use smithay::reexports::{
    wayland_protocols::ext::session_lock::v1::client::{
        ext_session_lock_manager_v1::{self, ExtSessionLockManagerV1},
        ext_session_lock_v1::{self, ExtSessionLockV1},
    },
    wayland_protocols_wlr::layer_shell::v1::server::{
        zwlr_layer_shell_v1::ZwlrLayerShellV1, zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
    },
    wayland_server::{Display, Resource},
};
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    backend::{
        Backend, ObjectData, ObjectId as ClientObjectId,
        protocol::{Argument, Message},
    },
    delegate_noop,
    protocol::{wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const WAIT_TIMEOUT: Duration = Duration::from_secs(2);

fn run_in_isolated_child(test_name: &str, env_key: &str) -> Option<TempDir> {
    if std::env::var_os(env_key).is_some() {
        return None;
    }
    let tmp = TempDir::new().expect("create isolated child tempdir");
    let status = Command::new(std::env::current_exe().expect("current_exe"))
        .args(["--exact", test_name, "--nocapture"])
        .env(env_key, "1")
        .env("XDG_CONFIG_HOME", tmp.path().join("config"))
        .env("HOME", tmp.path().join("home"))
        .status()
        .expect("spawn isolated child test");
    assert!(
        status.success(),
        "isolated child test `{test_name}` failed: {status}"
    );
    Some(tmp)
}

fn isolated_kylver_toml() -> PathBuf {
    let dir =
        Path::new(&std::env::var_os("XDG_CONFIG_HOME").expect("XDG_CONFIG_HOME")).join("kylver");
    fs::create_dir_all(&dir).expect("create isolated kylver config dir");
    dir.join("kylver.toml")
}

fn resolve_mode_for_test(
    cli_no_shell: bool,
    cli_external_shell: bool,
    env_no_shell: Option<&str>,
    config_paths: &[PathBuf],
) -> (
    ShellOwnershipMode,
    ShellOwnershipMode,
    Option<ShellDisableReason>,
) {
    let base = if cli_external_shell {
        ShellOwnershipMode::ExternalSystemd
    } else {
        ShellOwnershipMode::CompositorOwned
    };
    let (enabled, reason) = resolve_shell_enabled(cli_no_shell, env_no_shell, config_paths);
    let active = if enabled {
        base
    } else {
        ShellOwnershipMode::Disabled
    };
    (base, active, reason)
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(path, content).expect("write test file");
}

fn control_shell_status(control_sock: &Path) -> serde_json::Value {
    let resp = send_request(control_sock, &ControlRequest::ShellStatus).expect("ShellStatus IPC");
    match resp {
        ControlResponse::Ok {
            data: Some(val), ..
        } => val,
        other => panic!("expected Ok payload for ShellStatus, got {other:?}"),
    }
}

fn wait_for_shell_status(
    control_sock: &Path,
    mut pred: impl FnMut(&serde_json::Value) -> bool,
) -> serde_json::Value {
    let deadline = Instant::now() + WAIT_TIMEOUT;
    while Instant::now() < deadline {
        let val = control_shell_status(control_sock);
        if pred(&val) {
            return val;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for expected ShellStatus payload");
}

fn start_headless_shell_test(
    tmp: &TempDir,
    base_ownership: ShellOwnershipMode,
    active_ownership: ShellOwnershipMode,
    disable_reason: Option<ShellDisableReason>,
    shell_binary: Option<PathBuf>,
) -> (HeadlessHandle, PathBuf) {
    let sock = tmp.path().join("kylver-disabled.sock");
    let control_sock = tmp.path().join("control.sock");
    let mut cfg = common::TestConfig::in_dir(tmp.path())
        .with_socket_path(&sock)
        .with_control_socket(control_sock.clone())
        .compositor_config(Size::new(1280, 720));
    cfg.backend = BackendKind::Headless;
    cfg.base_shell_ownership = base_ownership;
    cfg.shell_ownership = active_ownership;
    cfg.shell_disable_reason = disable_reason;
    cfg.shell_binary = shell_binary;
    let handle = spawn_headless(cfg).expect("spawn headless compositor");
    (handle, control_sock)
}

#[derive(Default)]
struct ProbeClient {
    globals: HashSet<String>,
    shell_mgr_global: Option<(u32, u32)>,
    shell_mgr: Option<KylverShellManagerV1>,
    lock_mgr: Option<ExtSessionLockManagerV1>,
    locked: bool,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    layer_shell_global: Option<(u32, u32)>,
    window_configured: Option<u32>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for ProbeClient {
    fn event(
        state: &mut Self,
        reg: &wl_registry::WlRegistry,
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
                "kylver_shell_manager_v1" => state.shell_mgr_global = Some((name, version)),
                "ext_session_lock_manager_v1" => {
                    state.lock_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "wl_compositor" => {
                    state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
                "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
                "zwlr_layer_shell_v1" => state.layer_shell_global = Some((name, version)),
                _ => {}
            }
            state.globals.insert(interface);
        }
    }
}

impl Dispatch<KylverShellManagerV1, ()> for ProbeClient {
    fn event(
        _: &mut Self,
        _: &KylverShellManagerV1,
        _: kylver_shell_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtSessionLockManagerV1, ()> for ProbeClient {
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

impl Dispatch<ExtSessionLockV1, ()> for ProbeClient {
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

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for ProbeClient {
    fn event(
        _: &mut Self,
        wm: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for ProbeClient {
    fn event(
        state: &mut Self,
        _: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.window_configured = Some(serial);
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for ProbeClient {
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

delegate_noop!(ProbeClient: ignore wl_compositor::WlCompositor);
delegate_noop!(ProbeClient: ignore wl_surface::WlSurface);
delegate_noop!(ProbeClient: ignore wl_shm::WlShm);
delegate_noop!(ProbeClient: ignore wl_shm_pool::WlShmPool);
delegate_noop!(ProbeClient: ignore wl_buffer::WlBuffer);

struct ProbeSession {
    conn: Connection,
    queue: wayland_client::EventQueue<ProbeClient>,
    qh: QueueHandle<ProbeClient>,
    registry: wl_registry::WlRegistry,
    state: ProbeClient,
}

impl ProbeSession {
    fn connect(socket_path: &Path) -> Self {
        let stream = UnixStream::connect(socket_path).expect("connect probe Wayland client");
        let conn = Connection::from_socket(stream).expect("probe Wayland connection");
        let mut queue = conn.new_event_queue::<ProbeClient>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut state = ProbeClient::default();
        queue
            .roundtrip(&mut state)
            .expect("probe initial roundtrip");
        Self {
            conn,
            queue,
            qh,
            registry,
            state,
        }
    }
}

struct NoopWire;

impl ObjectData for NoopWire {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        _: Message<ClientObjectId, std::os::unix::io::OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn destroyed(&self, _: ClientObjectId) {}
}

struct LayerConfigureWire(Arc<Mutex<Vec<u32>>>);

impl ObjectData for LayerConfigureWire {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        msg: Message<ClientObjectId, std::os::unix::io::OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        if msg.opcode == 0
            && let Some(Argument::Uint(serial)) = msg.args.first()
        {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(*serial);
        }
        None
    }

    fn destroyed(&self, _: ClientObjectId) {}
}

#[test]
fn shell_ownership_precedence_matrix() {
    let dir = TempDir::new().expect("tempdir");
    let shell_toml = dir.path().join("shell.toml");
    let kylver_toml = dir.path().join("kylver.toml");
    let paths = [shell_toml.clone(), kylver_toml.clone()];

    assert_eq!(
        resolve_mode_for_test(false, false, None, &paths),
        (
            ShellOwnershipMode::CompositorOwned,
            ShellOwnershipMode::CompositorOwned,
            None,
        )
    );
    assert_eq!(
        resolve_mode_for_test(false, true, None, &paths),
        (
            ShellOwnershipMode::ExternalSystemd,
            ShellOwnershipMode::ExternalSystemd,
            None,
        )
    );

    write_file(&shell_toml, "[shell]\nenabled = false\n");
    assert_eq!(
        resolve_mode_for_test(false, true, None, &paths),
        (
            ShellOwnershipMode::ExternalSystemd,
            ShellOwnershipMode::Disabled,
            Some(ShellDisableReason::Config),
        )
    );

    write_file(&kylver_toml, "[shell]\nenabled = true\n");
    assert_eq!(
        resolve_mode_for_test(false, true, None, &paths),
        (
            ShellOwnershipMode::ExternalSystemd,
            ShellOwnershipMode::ExternalSystemd,
            None,
        )
    );

    write_file(&shell_toml, "[shell]\nenabled = true\n");
    write_file(&kylver_toml, "[shell]\nenabled = false\n");
    assert_eq!(
        resolve_mode_for_test(false, false, Some("0"), &paths),
        (
            ShellOwnershipMode::CompositorOwned,
            ShellOwnershipMode::Disabled,
            Some(ShellDisableReason::Config),
        )
    );

    write_file(&kylver_toml, "[shell]\nenabled = true\n");
    assert_eq!(
        resolve_mode_for_test(false, false, Some("yes"), &paths),
        (
            ShellOwnershipMode::CompositorOwned,
            ShellOwnershipMode::Disabled,
            Some(ShellDisableReason::EnvVar),
        )
    );
    assert_eq!(
        resolve_mode_for_test(true, false, Some("1"), &paths),
        (
            ShellOwnershipMode::CompositorOwned,
            ShellOwnershipMode::Disabled,
            Some(ShellDisableReason::CliFlag),
        )
    );
}

#[test]
fn compositor_owned_hot_reload_toggles_supervisor_and_default_top_inset() {
    let dir = TempDir::new().expect("tempdir");
    let shell_toml = dir.path().join("shell.toml");
    let kylver_toml = dir.path().join("kylver.toml");
    let paths = [shell_toml.clone(), kylver_toml.clone()];

    let display: Display<KylverState> = Display::new().expect("display");
    let dh = display.handle();
    let (mut state, _tmp) = common::TestConfig::in_dir(dir.path())
        .new_state(
            dh.clone(),
            "kylver-shell-reload-owned".to_owned(),
            Size::new(1280, 720),
        )
        .expect("state");
    state.base_shell_ownership = ShellOwnershipMode::CompositorOwned;
    state.shell_ownership_mode = ShellOwnershipMode::CompositorOwned;
    state.default_top_inset = 32;
    state.sync_output_exclusive_insets();
    let out_id = state.core.focused_output();
    assert_eq!(
        state.core.output(out_id).expect("output").insets,
        OutputInsets::new(32, 0, 0, 0)
    );

    let mut supervisor = ShellSupervisor::with_defaults(
        ShellOwnershipMode::CompositorOwned,
        Some(dir.path().join("nonexistent-kylver-shell")),
    );

    write_file(&shell_toml, "[shell]\nenabled = false\n");
    state.reload_shell_toml_from_paths(&paths);
    assert_eq!(state.shell_disable_reason, Some(ShellDisableReason::Config));
    let next = state
        .take_pending_shell_ownership_mode()
        .expect("pending Disabled transition");
    assert!(supervisor.set_mode(next, &dh, "kylver-shell-reload-owned", &[], Instant::now()));
    state.shell_ownership_mode = supervisor.mode();
    state.sync_output_exclusive_insets();
    assert_eq!(state.shell_ownership_mode, ShellOwnershipMode::Disabled);
    assert_eq!(
        state.core.output(out_id).expect("output").insets,
        OutputInsets::default(),
        "default_top_inset must be ignored when shell is disabled"
    );

    write_file(&kylver_toml, "[shell]\nenabled = true\n");
    state.reload_shell_toml_from_paths(&paths);
    assert_eq!(state.shell_disable_reason, None);
    let restored = state
        .take_pending_shell_ownership_mode()
        .expect("pending CompositorOwned transition");
    assert!(supervisor.set_mode(
        restored,
        &dh,
        "kylver-shell-reload-owned",
        &[],
        Instant::now()
    ));
    state.shell_ownership_mode = supervisor.mode();
    state.sync_output_exclusive_insets();
    assert_eq!(
        state.shell_ownership_mode,
        ShellOwnershipMode::CompositorOwned
    );
    assert_eq!(
        state.core.output(out_id).expect("output").insets,
        OutputInsets::new(32, 0, 0, 0)
    );
    supervisor.shutdown(Duration::from_millis(50));
}

#[test]
fn external_systemd_starts_disabled_reloads_enabled_and_disconnects_on_disable() {
    if run_in_isolated_child(
        "external_systemd_starts_disabled_reloads_enabled_and_disconnects_on_disable",
        "KYLVER_SHELL_DISABLED_EXT_CHILD",
    )
    .is_some()
    {
        return;
    }

    let tmp = TempDir::new().expect("tempdir");
    let kylver_toml = isolated_kylver_toml();
    write_file(&kylver_toml, "[shell]\nenabled = false\n");

    let (handle, control_sock) = start_headless_shell_test(
        &tmp,
        ShellOwnershipMode::ExternalSystemd,
        ShellOwnershipMode::Disabled,
        Some(ShellDisableReason::Config),
        Some(std::env::current_exe().expect("current_exe")),
    );

    let initial = control_shell_status(&control_sock);
    assert_eq!(initial["ownership_mode"], "disabled");
    assert_eq!(initial["disable_reason"], "config");
    assert_eq!(initial["connected"], false);
    assert_eq!(initial["layer_surface_count"], 0);

    let reload_disabled =
        send_request(&control_sock, &ControlRequest::ShellReload).expect("ShellReload disabled");
    assert!(
        matches!(reload_disabled, ControlResponse::Ok { .. }),
        "ShellReload must succeed when disabled, got {reload_disabled:?}"
    );

    let disabled_client = ProbeSession::connect(handle.socket_path());
    assert!(
        !disabled_client
            .state
            .globals
            .contains("kylver_shell_manager_v1")
    );

    // Hot-reload enabled = true; pre-built external_trust must authenticate matching peer exe.
    write_file(&kylver_toml, "[shell]\nenabled = true\n");
    let _ = send_request(&control_sock, &ControlRequest::ShellReload).expect("ShellReload enable");
    let enabled = wait_for_shell_status(&control_sock, |v| {
        v["ownership_mode"] == "external-systemd" && v["disable_reason"].is_null()
    });
    assert_eq!(enabled["connected"], false);

    let mut shell_client = ProbeSession::connect(handle.socket_path());
    let (name, version) = shell_client
        .state
        .shell_mgr_global
        .expect("external trusted peer must see kylver_shell_manager_v1 after reload");
    shell_client.state.shell_mgr = Some(shell_client.registry.bind::<KylverShellManagerV1, _, _>(
        name,
        version.min(KylverShellManagerV1::interface().version),
        &shell_client.qh,
        (),
    ));
    shell_client
        .queue
        .roundtrip(&mut shell_client.state)
        .expect("bind kylver_shell_manager_v1");
    let _ = wait_for_shell_status(&control_sock, |v| v["connected"] == true);

    // Hot-reload enabled = false; compositor must disconnect live KylverShellManagerV1 client.
    write_file(&kylver_toml, "[shell]\nenabled = false\n");
    let _ = send_request(&control_sock, &ControlRequest::ShellReload).expect("ShellReload disable");
    let redisabled = wait_for_shell_status(&control_sock, |v| {
        v["ownership_mode"] == "disabled"
            && v["disable_reason"] == "config"
            && v["connected"] == false
    });
    assert_eq!(redisabled["ownership_mode"], "disabled");

    let deadline = Instant::now() + WAIT_TIMEOUT;
    let mut disconnected = false;
    while Instant::now() < deadline {
        if shell_client
            .queue
            .roundtrip(&mut shell_client.state)
            .is_err()
        {
            disconnected = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        disconnected,
        "live KylverShellManagerV1 client must be disconnected on ExternalSystemd -> Disabled"
    );

    let post_client = ProbeSession::connect(handle.socket_path());
    assert!(
        !post_client
            .state
            .globals
            .contains("kylver_shell_manager_v1")
    );
    handle.stop().expect("clean headless shutdown");
}

#[test]
fn locker_supervisor_builtin_fallback_custom_env_scrub_and_external_lock() {
    if run_in_isolated_child(
        "locker_supervisor_builtin_fallback_custom_env_scrub_and_external_lock",
        "KYLVER_SHELL_DISABLED_LOCK_CHILD",
    )
    .is_some()
    {
        return;
    }

    let tmp = TempDir::new().expect("tempdir");
    let kylver_toml = isolated_kylver_toml();
    let script_path = tmp.path().join("record-locker.sh");
    let out_builtin = tmp.path().join("builtin.txt");
    let out_custom = tmp.path().join("custom.txt");
    write_file(
        &script_path,
        "#!/bin/sh\n{\n  printf 'ARGS=%s\\n' \"$*\"\n  printf 'ARENA=%s\\n' \"${MALLOC_ARENA_MAX:-UNSET}\"\n  printf 'MMAP=%s\\n' \"${MALLOC_MMAP_THRESHOLD_:-UNSET}\"\n} > \"$LOCKER_OUT\"\nsleep 0.2\n",
    );
    let mut perms = fs::metadata(&script_path)
        .expect("stat script")
        .permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script_path, perms).expect("chmod script");

    // 1. [shell] enabled = false with default [lock] still selects BuiltinShell (--locker).
    write_file(&kylver_toml, "[shell]\nenabled = false\n");
    let default_lock = LockProcessConfig::load_layered(std::slice::from_ref(&kylver_toml));
    assert_eq!(
        default_lock.to_locker_command_config(),
        LockerCommandConfig::BuiltinShell
    );
    let display: Display<KylverState> = Display::new().expect("display");
    let (mut state, _tmp) = common::TestConfig::in_dir(tmp.path())
        .new_state(
            display.handle(),
            "kylver-lock-builtin".to_owned(),
            Size::new(1280, 720),
        )
        .expect("state");
    state.locker_command_config = default_lock.to_locker_command_config();
    state.dispatch(Action::LockSession);
    let mut builtin_sup = LockerSupervisor::with_defaults(Some(script_path.clone()));
    let _ = builtin_sup.poll(
        &mut state,
        "kylver-lock-builtin",
        &[("LOCKER_OUT".to_owned(), out_builtin.display().to_string())],
        Instant::now(),
    );
    wait_for_file(&out_builtin);
    let builtin_dump = fs::read_to_string(&out_builtin).expect("read builtin dump");
    assert!(
        builtin_dump.contains("ARGS=--locker"),
        "got: {builtin_dump}"
    );
    builtin_sup.shutdown(Duration::from_millis(200));

    // 2. Custom [lock] command omits --locker and scrubs allocator env vars.
    let custom_toml = format!(
        "[shell]\nenabled = false\n[lock]\ncommand = [{:?}, \"--immediate\"]\n",
        script_path.display().to_string()
    );
    write_file(&kylver_toml, &custom_toml);
    let custom_lock = LockProcessConfig::load_layered(std::slice::from_ref(&kylver_toml));
    state.locker_command_config = custom_lock.to_locker_command_config();
    let mut custom_sup = LockerSupervisor::with_defaults(Some(script_path));
    let _ = custom_sup.poll(
        &mut state,
        "kylver-lock-custom",
        &[
            ("LOCKER_OUT".to_owned(), out_custom.display().to_string()),
            ("MALLOC_ARENA_MAX".to_owned(), "2".to_owned()),
            ("MALLOC_MMAP_THRESHOLD_".to_owned(), "65536".to_owned()),
        ],
        Instant::now(),
    );
    wait_for_file(&out_custom);
    let custom_dump = fs::read_to_string(&out_custom).expect("read custom dump");
    assert!(
        custom_dump.contains("ARGS=--immediate") && !custom_dump.contains("--locker"),
        "got: {custom_dump}"
    );
    assert!(custom_dump.contains("ARENA=UNSET"), "got: {custom_dump}");
    assert!(custom_dump.contains("MMAP=UNSET"), "got: {custom_dump}");
    custom_sup.shutdown(Duration::from_millis(200));

    // 3. builtin_locker = false + unset command refuses managed lock while external ext-session-lock-v1 succeeds.
    write_file(
        &kylver_toml,
        "[shell]\nenabled = false\n[lock]\nbuiltin_locker = false\n",
    );
    let (handle, control_sock) = start_headless_shell_test(
        &tmp,
        ShellOwnershipMode::CompositorOwned,
        ShellOwnershipMode::Disabled,
        Some(ShellDisableReason::Config),
        None,
    );
    let managed = send_request(
        &control_sock,
        &ControlRequest::Lock {
            action: LockAction::Lock,
        },
    )
    .expect("managed Lock request");
    assert!(
        matches!(managed, ControlResponse::Err { .. }),
        "managed lock must be refused when builtin_locker=false and no command set, got {managed:?}"
    );
    let status = send_request(
        &control_sock,
        &ControlRequest::Lock {
            action: LockAction::Status,
        },
    )
    .expect("Lock status");
    match status {
        ControlResponse::Ok {
            data: Some(val), ..
        } => {
            assert_eq!(val["locked"], false);
            assert_eq!(val["phase"], SessionLockPhase::Unlocked.as_str());
        }
        other => panic!("expected Ok LockStatus, got {other:?}"),
    }

    let mut ext_locker = ProbeSession::connect(handle.socket_path());
    let lock = ext_locker
        .state
        .lock_mgr
        .as_ref()
        .expect("ext_session_lock_manager_v1")
        .lock(&ext_locker.qh, ());
    let deadline = Instant::now() + WAIT_TIMEOUT;
    while Instant::now() < deadline && !ext_locker.state.locked {
        ext_locker
            .queue
            .roundtrip(&mut ext_locker.state)
            .expect("wait external lock");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(ext_locker.state.locked);
    lock.unlock_and_destroy();
    ext_locker
        .queue
        .roundtrip(&mut ext_locker.state)
        .expect("unlock external lock");
    handle.stop().expect("clean headless shutdown");
}

fn wait_for_file(path: &Path) {
    let deadline = Instant::now() + WAIT_TIMEOUT;
    while Instant::now() < deadline {
        if fs::metadata(path).is_ok_and(|m| m.len() > 0) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!(
        "timed out waiting for locker script output {}",
        path.display()
    );
}

#[test]
fn disabled_shell_degrades_gracefully_across_overview_capture_status_and_reload() {
    if run_in_isolated_child(
        "disabled_shell_degrades_gracefully_across_overview_capture_status_and_reload",
        "KYLVER_SHELL_DISABLED_DEGRADE_CHILD",
    )
    .is_some()
    {
        return;
    }

    let tmp = TempDir::new().expect("tempdir");
    write_file(&isolated_kylver_toml(), "[shell]\nenabled = false\n");
    let (handle, control_sock) = start_headless_shell_test(
        &tmp,
        ShellOwnershipMode::CompositorOwned,
        ShellOwnershipMode::Disabled,
        Some(ShellDisableReason::Config),
        None,
    );

    // ShellStatus & ShellReload while disabled.
    let status = control_shell_status(&control_sock);
    assert_eq!(status["ownership_mode"], "disabled");
    assert_eq!(status["disable_reason"], "config");
    assert_eq!(status["layer_surface_count"], 0);
    let reload = send_request(&control_sock, &ControlRequest::ShellReload).expect("ShellReload");
    assert!(
        matches!(
            &reload,
            ControlResponse::Ok { message: Some(msg), .. }
                if msg == "reloaded compositor config; kylver-shell is disabled"
        ),
        "ShellReload must return disabled Ok when disabled, got {reload:?}"
    );

    // Capture overlay returns explicit disabled-shell error.
    let cap = send_request(
        &control_sock,
        &ControlRequest::Capture {
            action: CaptureAction::Overlay {
                mode: Some(CaptureOverlayMode::Screenshot),
            },
        },
    )
    .expect("Capture::Overlay");
    match cap {
        ControlResponse::Err { message } => {
            assert_eq!(
                message,
                "interactive capture overlay requires kylver-shell (currently disabled); use direct capture commands or grim/slurp"
            );
        }
        other => panic!("expected explicit disabled-shell Err for capture overlay, got {other:?}"),
    }

    // Map one window and verify Overview opens and closes cleanly with disabled shell.
    let mut client = ProbeSession::connect(handle.socket_path());
    let comp = client
        .state
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .clone();
    let shm = client.state.shm.as_ref().expect("wl_shm").clone();
    let wm = client.state.wm_base.as_ref().expect("xdg_wm_base").clone();

    let surf = comp.create_surface(&client.qh, ());
    let xsurf = wm.get_xdg_surface(&surf, &client.qh, ());
    let _top = xsurf.get_toplevel(&client.qh, ());
    surf.commit();
    client
        .queue
        .roundtrip(&mut client.state)
        .expect("toplevel configure");
    let serial = client.state.window_configured.expect("configure serial");
    let fd = rustix::fs::memfd_create("kylver-win", MemfdFlags::CLOEXEC).expect("memfd");
    let file = std::fs::File::from(fd);
    file.set_len(16 * 4).expect("set_len");
    let pool = shm.create_pool(std::os::fd::AsFd::as_fd(&file), 16 * 4, &client.qh, ());
    let buf = pool.create_buffer(0, 4, 4, 16, wl_shm::Format::Argb8888, &client.qh, ());
    xsurf.ack_configure(serial);
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    client
        .queue
        .roundtrip(&mut client.state)
        .expect("map window");

    let open = send_request(
        &control_sock,
        &ControlRequest::Overview {
            action: OverviewAction::Open,
        },
    )
    .expect("Overview Open");
    assert!(matches!(open, ControlResponse::Ok { .. }));
    assert!(
        handle
            .compositor_snapshot()
            .expect("snap open")
            .overview
            .is_some_and(|ov| ov.active)
    );
    let close = send_request(
        &control_sock,
        &ControlRequest::Overview {
            action: OverviewAction::Close { confirm: false },
        },
    )
    .expect("Overview Close");
    assert!(matches!(close, ControlResponse::Ok { .. }));
    assert!(
        !handle
            .compositor_snapshot()
            .expect("snap close")
            .overview
            .is_some_and(|ov| ov.active)
    );

    // Map one wlr-layer-shell surface and verify ShellStatus.layer_surface_count increments to 1.
    let (ls_name, ls_ver) = client
        .state
        .layer_shell_global
        .expect("zwlr_layer_shell_v1 must be advertised even when shell is disabled");
    assert_eq!(ls_ver, 5);
    let ls_mgr = client
        .conn
        .backend()
        .send_request(
            Message {
                sender_id: client.registry.id(),
                opcode: 0,
                args: vec![
                    Argument::Uint(ls_name),
                    Argument::Str(Some(Box::new(
                        CString::new("zwlr_layer_shell_v1").expect("cstr"),
                    ))),
                    Argument::Uint(5),
                    Argument::NewId(ClientObjectId::null()),
                ]
                .into(),
            },
            Some(Arc::new(NoopWire)),
            Some((ZwlrLayerShellV1::interface(), 5)),
        )
        .expect("bind zwlr_layer_shell_v1");
    let ls_wl = comp.create_surface(&client.qh, ());
    let configures = Arc::new(Mutex::new(Vec::new()));
    let ls_id = client
        .conn
        .backend()
        .send_request(
            Message {
                sender_id: ls_mgr,
                opcode: 0,
                args: vec![
                    Argument::NewId(ClientObjectId::null()),
                    Argument::Object(ls_wl.id()),
                    Argument::Object(ClientObjectId::null()),
                    Argument::Uint(2),
                    Argument::Str(Some(Box::new(CString::new("waybar").expect("cstr")))),
                ]
                .into(),
            },
            Some(Arc::new(LayerConfigureWire(Arc::clone(&configures)))),
            Some((ZwlrLayerSurfaceV1::interface(), 5)),
        )
        .expect("get_layer_surface");
    client
        .conn
        .backend()
        .send_request(
            Message {
                sender_id: ls_id,
                opcode: 0,
                args: vec![Argument::Uint(64), Argument::Uint(32)].into(),
            },
            None,
            None,
        )
        .expect("set_size");
    ls_wl.commit();
    client
        .queue
        .roundtrip(&mut client.state)
        .expect("layer configure");
    assert!(
        !configures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    );
    let after = wait_for_shell_status(&control_sock, |v| v["layer_surface_count"] == 1);
    assert_eq!(after["ownership_mode"], "disabled");

    handle.stop().expect("clean headless shutdown");
}
