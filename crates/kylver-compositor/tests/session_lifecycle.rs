// SPDX-License-Identifier: MIT

//! End-to-end session lifecycle integration tests for `kylver` and `kylver-shell`.
//!
//! Covers:
//! 1. Real Logout E2E (`kylver_shell_manager_v1` v2 `quit_session` -> exit `0`, socket cleanup,
//!    `NOTIFY_SOCKET` `STOPPING=1`).
//! 2. Shell crash-loop supervision & recovery E2E (`CompositorOwned` automatic exponential backoff
//!    respawn, `shell_restart_count` increments, circuit breaker open after 5 crashes, recovery
//!    via `ControlRequest::ShellRestart`).
//! 3. External systemd trust (`SO_PEERCRED` + `/proc/<pid>/exe`) E2E (untrusted client hidden from
//!    `kylver_shell_manager_v1`, matching binary trusted, disconnect + reconnect receives fresh
//!    `state_snapshot` and `theme_changed`).
//! 4. POSIX `SIGTERM` teardown E2E for `kylver` (`READY=1` -> `SIGTERM` -> `STOPPING=1`, exit `0`,
//!    IPC and Wayland socket removal).
//! 5. POSIX `SIGTERM` teardown E2E for `kylver-shell` attached to a headless compositor
//!    (`READY=1` -> `SIGTERM` -> `STOPPING=1`, exit `0`).

#[path = "lifecycle/dispatch.rs"]
mod dispatch;

use dispatch::{EventContext, Global, HandleEvent, HandleGlobal};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{ErrorKind, Write},
    os::{
        fd::OwnedFd,
        unix::{
            fs::{FileExt, PermissionsExt},
            net::{UnixDatagram, UnixStream},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use kylver_compositor::{shell_protocol::resolve_shell_binary, signals::ShutdownSignalWatcher};
use kylver_protocol::{
    ipc::{CompositorSnapshot, ControlRequest, ControlResponse, send_request},
    wayland::client::kylver_shell_manager_v1::{Event as ClientManagerEvent, KylverShellManagerV1},
};
use rustix::process::{Pid, Signal, kill_process};
use tempfile::TempDir;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, protocol::wl_registry};

const POLL_TIMEOUT: Duration = Duration::from_secs(15);
const POLL_STEP: Duration = Duration::from_millis(20);
const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_millis(2500);
const MAX_MEMFD_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
const HELPER_ACTIVE_ENV: &str = "KYLVER_TEST_CRASH_LOOP_HELPER";
const HELPER_LOG_ENV: &str = "KYLVER_TEST_SPAWNS_LOG";
const HELPER_STAY_ALIVE_ENV: &str = "KYLVER_TEST_STAY_ALIVE_FLAG";

static KYLVER_BIN_PATH: OnceLock<PathBuf> = OnceLock::new();
static SHELL_BIN_PATH: OnceLock<PathBuf> = OnceLock::new();

fn find_workspace_binary(bin_name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let sibling = dir.join(bin_name);
    if sibling.is_file() {
        return Some(sibling);
    }
    for ancestor in dir.ancestors().skip(1).take(4) {
        let candidate = ancestor.join(bin_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn build_workspace_package(pkg: &str) {
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.arg("build")
        .arg("--manifest-path")
        .arg(&manifest_path)
        .args(["-p", pkg]);
    if !cfg!(debug_assertions) {
        cmd.arg("--release");
    }
    let status = cmd
        .status()
        .unwrap_or_else(|err| panic!("failed to invoke cargo build -p {pkg}: {err}"));
    assert!(
        status.success(),
        "cargo build -p {pkg} exited with {status}"
    );
}

fn resolve_or_build_kylver_binary() -> PathBuf {
    KYLVER_BIN_PATH
        .get_or_init(|| {
            if let Some(found) = find_workspace_binary("kylver") {
                return found;
            }
            build_workspace_package("kylver");
            let built = find_workspace_binary("kylver").expect("expected built kylver binary");
            assert!(
                built.is_file(),
                "expected built kylver binary at {}",
                built.display()
            );
            built
        })
        .clone()
}

fn resolve_or_build_shell_binary() -> PathBuf {
    SHELL_BIN_PATH
        .get_or_init(|| {
            let candidate = resolve_shell_binary(None);
            if candidate.is_file() {
                return candidate;
            }
            if let Some(found) = find_workspace_binary("kylver-shell") {
                return found;
            }
            build_workspace_package("kylver-shell");
            let built = resolve_shell_binary(None);
            if built.is_file() {
                return built;
            }
            find_workspace_binary("kylver-shell").expect("expected built kylver-shell binary")
        })
        .clone()
}

/// Isolated `TempDir` environment for headless session tests (never touches host desktop state).
struct IsolatedEnv {
    tmp: TempDir,
    runtime_dir: PathBuf,
    config_dir: PathBuf,
    data_dir: PathBuf,
    cache_dir: PathBuf,
    state_dir: PathBuf,
}

impl IsolatedEnv {
    fn new() -> Self {
        let tmp = TempDir::new().expect("create isolated TempDir");
        let runtime_dir = tmp.path().join("runtime");
        let config_dir = tmp.path().join("config");
        let data_dir = tmp.path().join("data");
        let cache_dir = tmp.path().join("cache");
        let state_dir = tmp.path().join("state");

        for dir in [&runtime_dir, &config_dir, &data_dir, &cache_dir, &state_dir] {
            fs::create_dir_all(dir).expect("create isolated XDG dir");
        }
        fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700))
            .expect("chmod 0700 XDG_RUNTIME_DIR");

        Self {
            tmp,
            runtime_dir,
            config_dir,
            data_dir,
            cache_dir,
            state_dir,
        }
    }

    fn path(&self) -> &Path {
        self.tmp.path()
    }

    fn apply_to(&self, cmd: &mut Command) {
        cmd.env("HOME", self.tmp.path())
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env("XDG_CONFIG_HOME", &self.config_dir)
            .env("XDG_DATA_HOME", &self.data_dir)
            .env("XDG_CACHE_HOME", &self.cache_dir)
            .env("XDG_STATE_HOME", &self.state_dir)
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                "unix:path=/nonexistent/kylver-test-no-bus",
            )
            .env("NO_AT_BRIDGE", "1")
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env_remove("KYLVER_SOCKET")
            .env_remove("NOTIFY_SOCKET")
            .env_remove("INVOCATION_ID")
            .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
            .env_remove("SWAYSOCK");
    }
}

/// Mock `NOTIFY_SOCKET` Unix datagram listener capturing systemd `sd_notify` payloads.
struct MockNotifySocket {
    path: PathBuf,
    socket: UnixDatagram,
    received: Vec<String>,
}

impl MockNotifySocket {
    fn bind(path: PathBuf) -> Self {
        let socket = UnixDatagram::bind(&path).expect("bind mock NOTIFY_SOCKET datagram");
        socket
            .set_read_timeout(Some(Duration::from_millis(50)))
            .expect("set NOTIFY_SOCKET read timeout");
        Self {
            path,
            socket,
            received: Vec::new(),
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn drain_available(&mut self) {
        let mut buf = [0_u8; 4096];
        loop {
            match self.socket.recv(&mut buf) {
                Ok(n) if n > 0 => {
                    let msg = String::from_utf8_lossy(&buf[..n]).into_owned();
                    self.received.push(msg);
                }
                Ok(_) => break,
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
                {
                    break;
                }
                Err(err) => panic!("error reading mock NOTIFY_SOCKET: {err}"),
            }
        }
    }

    fn wait_for_containing(&mut self, needle: &str, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(found) = self.received.iter().find(|msg| msg.contains(needle)) {
                return found.clone();
            }
            self.drain_available();
            if let Some(found) = self.received.iter().find(|msg| msg.contains(needle)) {
                return found.clone();
            }
            assert!(
                Instant::now() < deadline,
                "timed out after {}s waiting for NOTIFY_SOCKET payload containing `{needle}`; received: {:?}",
                timeout.as_secs(),
                self.received
            );
            thread::sleep(POLL_STEP);
        }
    }
}

/// Ensures spawned test child processes are always terminated and reaped on panic or exit.
struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    const fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn pid(&self) -> Pid {
        let raw = i32::try_from(self.child.as_ref().expect("child still running").id())
            .expect("child PID fits in i32");
        Pid::from_raw(raw).expect("child PID is positive")
    }

    fn send_signal(&self, sig: Signal) {
        let pid = self.pid();
        kill_process(pid, sig).expect("send POSIX signal via rustix::process::kill_process");
    }

    fn wait_for_exit(&mut self, timeout: Duration) -> ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            let status = self
                .child
                .as_mut()
                .expect("child still owned")
                .try_wait()
                .expect("poll child exit status");
            if let Some(status) = status {
                let _ = self.child.take();
                return status;
            }
            if Instant::now() >= deadline {
                self.kill_and_wait();
                panic!("child process did not exit within {}s", timeout.as_secs());
            }
            thread::sleep(POLL_STEP);
        }
    }

    fn kill_and_wait(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }

        let pid = i32::try_from(child.id()).ok().and_then(Pid::from_raw);
        if let Some(pid) = pid {
            let _ = kill_process(pid, Signal::TERM);
        }

        if Self::wait_for_graceful_stop(&mut child) {
            return;
        }
        if let Some(pid) = pid {
            if kill_process(pid, Signal::KILL).is_err() {
                let _ = child.kill();
            }
        } else {
            let _ = child.kill();
        }
        let _ = child.wait();
    }

    fn wait_for_graceful_stop(child: &mut Child) -> bool {
        let deadline = Instant::now() + GRACEFUL_STOP_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return true,
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(POLL_STEP);
                }
                Ok(None) | Err(_) => return false,
            }
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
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

fn fetch_status(socket: &Path) -> CompositorSnapshot {
    let (_, data) = ipc_ok(socket, &ControlRequest::Status);
    serde_json::from_value(data.expect("Status must include data"))
        .expect("deserialize CompositorSnapshot")
}

fn poll_until<T>(label: &str, timeout: Duration, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(val) = check() {
            return val;
        }
        assert!(
            Instant::now() < deadline,
            "timed out after {}s waiting for: {label}",
            timeout.as_secs()
        );
        thread::sleep(POLL_STEP);
    }
}

fn read_memfd_utf8(memfd: OwnedFd, byte_size: u32) -> String {
    let size = usize::try_from(byte_size).expect("memfd byte_size fits in usize");
    assert!(
        size <= MAX_MEMFD_PAYLOAD_BYTES,
        "memfd payload {size} exceeds test cap"
    );
    let file = File::from(memfd);
    let mut buf = vec![0_u8; size];
    if size > 0 {
        file.read_exact_at(&mut buf, 0)
            .expect("read memfd payload bytes");
    }
    String::from_utf8(buf).expect("memfd payload is valid UTF-8")
}

struct ShellV2Client {
    bind_manager: bool,
    globals: HashSet<String>,
    advertised_manager_version: Option<u32>,
    manager: Option<KylverShellManagerV1>,
    snapshots: Vec<String>,
    theme_updates: usize,
}

impl ShellV2Client {
    fn new(bind_manager: bool) -> Self {
        Self {
            bind_manager,
            globals: HashSet::new(),
            advertised_manager_version: None,
            manager: None,
            snapshots: Vec::new(),
            theme_updates: 0,
        }
    }

    fn connect(wayland_socket: &Path, bind_manager: bool) -> (Connection, EventQueue<Self>, Self) {
        let stream = UnixStream::connect(wayland_socket).expect("connect Wayland client socket");
        let conn = Connection::from_socket(stream).expect("create Wayland Connection");
        let mut queue: EventQueue<Self> = conn.new_event_queue();
        let qh = queue.handle();
        let mut state = Self::new(bind_manager);

        let _registry = conn.display().get_registry(&qh, ());
        queue
            .roundtrip(&mut state)
            .expect("initial Wayland registry roundtrip");
        if bind_manager && state.manager.is_some() {
            queue
                .roundtrip(&mut state)
                .expect("post-bind manager roundtrip");
        }
        (conn, queue, state)
    }
}

impl<I: Proxy> Dispatch<I, ()> for ShellV2Client
where
    Self: HandleEvent<I>,
{
    fn event(
        client: &mut Self,
        proxy: &I,
        event: I::Event,
        data: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        client.handle(proxy, event, (queue, data));
    }
}

impl HandleGlobal for ShellV2Client {
    fn global(
        &mut self,
        registry: &wl_registry::WlRegistry,
        global: Global,
        qh: &QueueHandle<Self>,
    ) {
        let Global {
            name,
            interface,
            version,
        } = global;
        self.globals.insert(interface.clone());
        if interface == "kylver_shell_manager_v1" {
            self.advertised_manager_version = Some(version);
            if self.bind_manager {
                self.manager =
                    Some(registry.bind::<KylverShellManagerV1, _, _>(name, version.min(2), qh, ()));
            }
        }
    }
}

impl HandleEvent<KylverShellManagerV1> for ShellV2Client {
    fn handle(
        &mut self,
        _: &KylverShellManagerV1,
        event: ClientManagerEvent,
        _: EventContext<'_, Self>,
    ) {
        match event {
            ClientManagerEvent::StateSnapshot { json_payload } => {
                self.snapshots.push(json_payload);
            }
            ClientManagerEvent::StateSnapshotFd { memfd, byte_size } => {
                self.snapshots.push(read_memfd_utf8(memfd, byte_size));
            }
            ClientManagerEvent::ThemeChanged { .. } | ClientManagerEvent::ThemeChangedFd { .. } => {
                self.theme_updates += 1;
            }
            _ => {}
        }
    }
}

struct SessionSockets<'a> {
    notify: &'a Path,
    wayland: &'a str,
    control: &'a Path,
}

fn spawn_kylver_headless(
    env: &IsolatedEnv,
    sockets: SessionSockets<'_>,
    extra_args: &[&str],
) -> ChildGuard {
    let kylver_bin = resolve_or_build_kylver_binary();
    let mut cmd = Command::new(&kylver_bin);
    env.apply_to(&mut cmd);
    cmd.env("NOTIFY_SOCKET", sockets.notify)
        .args(["--backend", "headless"])
        .args(["--socket", sockets.wayland])
        .arg("--control-socket")
        .arg(sockets.control)
        .args(extra_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = cmd
        .spawn()
        .unwrap_or_else(|err| panic!("failed to spawn {}: {err}", kylver_bin.display()));
    ChildGuard::new(child)
}

fn count_lines(path: &Path) -> usize {
    fs::read_to_string(path)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

#[test]
fn real_logout_quit_session_exits_cleanly_removes_sockets_and_notifies_stopping() {
    let env = IsolatedEnv::new();
    let mut notify = MockNotifySocket::bind(env.path().join("notify.sock"));
    let wayland_name = "kylver-logout-wl";
    let wayland_sock = env.runtime_dir.join(wayland_name);
    let control_sock = env.runtime_dir.join("kylver-logout-control.sock");

    let current_exe = std::env::current_exe().expect("resolve current test executable");
    let current_exe_str = current_exe.to_string_lossy().into_owned();

    let mut compositor = spawn_kylver_headless(
        &env,
        SessionSockets {
            notify: notify.path(),
            wayland: wayland_name,
            control: &control_sock,
        },
        &["--external-shell", "--shell-bin", &current_exe_str],
    );

    notify.wait_for_containing("READY=1", POLL_TIMEOUT);
    assert!(
        wayland_sock.exists(),
        "Wayland socket must exist after READY=1"
    );
    assert!(
        control_sock.exists(),
        "IPC control socket must exist after READY=1"
    );

    // Connect as the authenticated v2 shell client and issue `quit_session`.
    let (conn, mut queue, mut client) = ShellV2Client::connect(&wayland_sock, true);
    assert_eq!(
        client.advertised_manager_version,
        Some(11),
        "trusted shell must see kylver_shell_manager_v1 version 11"
    );
    let manager = client
        .manager
        .clone()
        .expect("trusted shell must bind kylver_shell_manager_v1");

    poll_until(
        "initial state_snapshot and theme_changed delivered",
        POLL_TIMEOUT,
        || {
            let _ = queue.roundtrip(&mut client);
            (!client.snapshots.is_empty() && client.theme_updates >= 1).then_some(())
        },
    );

    manager.quit_session();
    conn.flush().expect("flush quit_session request");

    let exit_status = compositor.wait_for_exit(POLL_TIMEOUT);
    assert_eq!(
        exit_status.code(),
        Some(0),
        "compositor must exit with code 0 after quit_session, got {exit_status}"
    );

    notify.wait_for_containing("STOPPING=1", Duration::from_secs(5));
    assert!(
        !control_sock.exists(),
        "control IPC socket must be removed on clean logout"
    );
    assert!(
        !wayland_sock.exists(),
        "Wayland socket must be removed on clean logout"
    );
}

/// In-binary Wayland-connected mock `kylver-shell` helper invoked by
/// [`shell_crash_loop_supervision_opens_circuit_breaker_and_recovers_on_shell_restart`] via a
/// minimal `exec` wrapper that preserves the inherited pre-authenticated `WAYLAND_SOCKET` fd.
///
/// Safe no-op when invoked directly via `cargo test -- --ignored` without `HELPER_ACTIVE_ENV`.
#[test]
#[ignore = "internal helper process invoked by shell_crash_loop_supervision test"]
fn crash_loop_wayland_shell_helper() {
    if std::env::var_os(HELPER_ACTIVE_ENV).is_none() {
        return;
    }

    let log_path = PathBuf::from(
        std::env::var_os(HELPER_LOG_ENV).expect("KYLVER_TEST_SPAWNS_LOG must be set"),
    );
    let stay_alive_path = PathBuf::from(
        std::env::var_os(HELPER_STAY_ALIVE_ENV).expect("KYLVER_TEST_STAY_ALIVE_FLAG must be set"),
    );

    let conn =
        Connection::connect_to_env().expect("helper must connect via inherited WAYLAND_SOCKET");
    let mut queue: EventQueue<ShellV2Client> = conn.new_event_queue();
    let qh = queue.handle();
    let mut state = ShellV2Client::new(true);

    let _registry = conn.display().get_registry(&qh, ());
    queue
        .roundtrip(&mut state)
        .expect("helper initial Wayland registry roundtrip");
    assert_eq!(
        state.advertised_manager_version,
        Some(11),
        "CompositorOwned WAYLAND_SOCKET must advertise kylver_shell_manager_v1 v11"
    );
    assert!(
        state.manager.is_some(),
        "helper must bind kylver_shell_manager_v1"
    );
    poll_until(
        "helper receives initial state_snapshot and theme_changed",
        Duration::from_secs(5),
        || {
            queue.roundtrip(&mut state).ok()?;
            (!state.snapshots.is_empty() && state.theme_updates >= 1).then_some(())
        },
    );

    let stay_alive = stay_alive_path.exists();
    let watcher = if stay_alive {
        Some(ShutdownSignalWatcher::new().expect("install helper SIGTERM watcher"))
    } else {
        None
    };

    let mut log_file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .expect("open spawns.log for append");
    writeln!(log_file, "bound").expect("append bound marker to spawns.log");
    drop(log_file);

    let Some(watcher) = watcher else {
        std::process::exit(1);
    };

    while watcher.drain_signal().is_none() {
        if queue.roundtrip(&mut state).is_err() {
            break;
        }
        thread::sleep(POLL_STEP);
    }
}

fn check_circuit_breaker(control_sock: &Path, spawns_log: &Path, notify: &mut MockNotifySocket) {
    // Wait for 5 crashes (~250ms + 500ms + 1s + 2s = ~3.75s) to trip the circuit breaker.
    let mut saw_intermediate_restart = false;
    let opened_snap = poll_until(
        "shell supervisor opens circuit breaker after 5 crashes",
        Duration::from_secs(15),
        || {
            let snap = fetch_status(control_sock);
            assert_eq!(
                snap.shell_ownership_mode.as_deref(),
                Some("compositor-owned")
            );
            if snap.shell_restart_count.is_some_and(|c| c >= 1) {
                saw_intermediate_restart = true;
            }
            (snap.shell_supervisor_state.as_deref() == Some("circuit-open")).then_some(snap)
        },
    );
    assert!(
        saw_intermediate_restart,
        "shell_restart_count must increment during backoff respawns"
    );
    assert_eq!(
        opened_snap.shell_restart_count,
        Some(4),
        "1 initial launch + 4 automatic respawns = 5 crashes before circuit opens"
    );
    assert!(
        !opened_snap.shell_connected,
        "shell_connected must be false while circuit breaker is open"
    );
    assert_eq!(
        count_lines(spawns_log),
        5,
        "Wayland helper must have bound kylver_shell_manager_v1 and exited 5 times before circuit breaker opened"
    );
    notify.wait_for_containing("circuit breaker open (5 crashes)", Duration::from_secs(3));

    // Confirm circuit breaker stops further respawns.
    thread::sleep(Duration::from_millis(400));
    let still_open = fetch_status(control_sock);
    assert_eq!(
        still_open.shell_supervisor_state.as_deref(),
        Some("circuit-open")
    );
    assert_eq!(still_open.shell_restart_count, Some(4));
    assert!(!still_open.shell_connected);
    assert_eq!(count_lines(spawns_log), 5);
}

fn recover_shell(control_sock: &Path, spawns_log: &Path, stay_alive_flag: &Path) {
    // Enable healthy stay-alive mode and trigger recovery via `ControlRequest::ShellRestart`.
    fs::write(stay_alive_flag, b"ok\n").expect("create stay_alive marker");
    let (restart_msg, restart_data) =
        ipc_ok(control_sock, &ControlRequest::ShellRestart { wait: true });
    assert!(
        restart_msg.contains("restarted"),
        "expected restart confirmation message, got `{restart_msg}`"
    );
    assert_eq!(restart_data, Some(serde_json::json!({ "status": "ready" })));

    let recovered = poll_until(
        "shell supervisor resets circuit breaker, enters running state, and shell binds protocol",
        POLL_TIMEOUT,
        || {
            let snap = fetch_status(control_sock);
            (snap.shell_supervisor_state.as_deref() == Some("running")
                && snap.shell_connected
                && snap.shell_restart_count == Some(5)
                && count_lines(spawns_log) == 6)
                .then_some(snap)
        },
    );
    assert_eq!(recovered.shell_supervisor_state.as_deref(), Some("running"));
    assert!(
        recovered.shell_connected,
        "recovered Wayland shell helper must stay connected to kylver_shell_manager_v1"
    );
    assert_eq!(recovered.shell_restart_count, Some(5));

    // Verify recovered Wayland shell helper remains healthy and connected.
    thread::sleep(Duration::from_millis(250));
    let steady = fetch_status(control_sock);
    assert_eq!(steady.shell_supervisor_state.as_deref(), Some("running"));
    assert!(steady.shell_connected);
    assert_eq!(count_lines(spawns_log), 6);
}

#[test]
fn shell_crash_loop_supervision_opens_circuit_breaker_and_recovers_on_shell_restart() {
    let env = IsolatedEnv::new();
    let mut notify = MockNotifySocket::bind(env.path().join("notify.sock"));
    let wayland_name = "kylver-supervisor-wl";
    let wayland_sock = env.runtime_dir.join(wayland_name);
    let control_sock = env.runtime_dir.join("kylver-supervisor-control.sock");

    let spawns_log = env.path().join("spawns.log");
    let stay_alive_flag = env.path().join("stay_alive");
    let current_exe = std::env::current_exe().expect("resolve current test executable");
    let stub_script = env.path().join("shell-helper-wrapper.sh");
    let script_body = format!(
        "#!/bin/sh\n\
         export {active}=1\n\
         export {log_var}='{log}'\n\
         export {flag_var}='{flag}'\n\
         exec '{exe}' --ignored --exact crash_loop_wayland_shell_helper --nocapture\n",
        active = HELPER_ACTIVE_ENV,
        log_var = HELPER_LOG_ENV,
        log = spawns_log.display(),
        flag_var = HELPER_STAY_ALIVE_ENV,
        flag = stay_alive_flag.display(),
        exe = current_exe.display(),
    );
    fs::write(&stub_script, script_body).expect("write shell-helper-wrapper.sh");
    fs::set_permissions(&stub_script, fs::Permissions::from_mode(0o755))
        .expect("chmod 0755 shell-helper-wrapper.sh");

    let stub_str = stub_script.to_string_lossy().into_owned();
    let mut compositor = spawn_kylver_headless(
        &env,
        SessionSockets {
            notify: notify.path(),
            wayland: wayland_name,
            control: &control_sock,
        },
        &["--shell-bin", &stub_str],
    );

    notify.wait_for_containing("READY=1", POLL_TIMEOUT);

    check_circuit_breaker(&control_sock, &spawns_log, &mut notify);
    recover_shell(&control_sock, &spawns_log, &stay_alive_flag);

    // Clean teardown via `ControlRequest::Quit`.
    let _ = ipc_ok(&control_sock, &ControlRequest::Quit);
    let exit_status = compositor.wait_for_exit(POLL_TIMEOUT);
    assert_eq!(exit_status.code(), Some(0));
    notify.wait_for_containing("STOPPING=1", Duration::from_secs(5));
    assert!(!control_sock.exists());
    assert!(!wayland_sock.exists());
}

#[test]
fn shell_restart_reports_queued_and_failed_replacement_spawn() {
    let env = IsolatedEnv::new();
    let mut notify = MockNotifySocket::bind(env.path().join("notify.sock"));
    let wayland_name = "kylver-restart-fail-wl";
    let control_sock = env.runtime_dir.join("kylver-restart-fail-control.sock");
    let missing_bin = env.path().join("missing-kylver-shell");
    let missing_bin_str = missing_bin.to_string_lossy().into_owned();

    let mut compositor = spawn_kylver_headless(
        &env,
        SessionSockets {
            notify: notify.path(),
            wayland: wayland_name,
            control: &control_sock,
        },
        &["--shell-bin", &missing_bin_str],
    );

    notify.wait_for_containing("READY=1", POLL_TIMEOUT);

    let (queued_msg, queued_data) =
        ipc_ok(&control_sock, &ControlRequest::ShellRestart { wait: false });
    assert_eq!(queued_msg, "kylver-shell restart requested");
    assert_eq!(queued_data, Some(serde_json::json!({ "status": "queued" })));

    let restart_resp = send_request(&control_sock, &ControlRequest::ShellRestart { wait: true })
        .expect("send waiting ShellRestart with missing shell binary");
    match restart_resp {
        ControlResponse::Err { message } => {
            assert!(
                message.contains("failed to restart kylver-shell"),
                "expected spawn failure message, got `{message}`"
            );
        }
        ControlResponse::Ok { message, .. } => {
            panic!("missing replacement binary must fail ShellRestart, got Ok({message:?})");
        }
    }

    let _ = ipc_ok(&control_sock, &ControlRequest::Quit);
    let exit_status = compositor.wait_for_exit(POLL_TIMEOUT);
    assert_eq!(exit_status.code(), Some(0));
}

#[test]
fn shell_restart_reports_replacement_exit_before_connect() {
    let env = IsolatedEnv::new();
    let mut notify = MockNotifySocket::bind(env.path().join("notify.sock"));
    let wayland_name = "kylver-restart-exit-wl";
    let control_sock = env.runtime_dir.join("kylver-restart-exit-control.sock");
    let stub_bin = env.path().join("exit-shell.sh");
    fs::write(&stub_bin, "#!/bin/sh\nexit 1\n").expect("write exit stub");
    fs::set_permissions(&stub_bin, fs::Permissions::from_mode(0o755)).expect("chmod exit stub");
    let stub_bin_str = stub_bin.to_string_lossy().into_owned();

    let mut compositor = spawn_kylver_headless(
        &env,
        SessionSockets {
            notify: notify.path(),
            wayland: wayland_name,
            control: &control_sock,
        },
        &["--shell-bin", &stub_bin_str],
    );

    notify.wait_for_containing("READY=1", POLL_TIMEOUT);

    let restart_resp = send_request(&control_sock, &ControlRequest::ShellRestart { wait: true })
        .expect("send waiting ShellRestart with exiting shell stub");
    match restart_resp {
        ControlResponse::Err { message } => {
            assert!(
                message.contains("replacement kylver-shell exited before connecting"),
                "expected early-exit failure message, got `{message}`"
            );
        }
        ControlResponse::Ok { message, .. } => {
            panic!("exiting replacement stub must fail ShellRestart, got Ok({message:?})");
        }
    }

    let _ = ipc_ok(&control_sock, &ControlRequest::Quit);
    let exit_status = compositor.wait_for_exit(POLL_TIMEOUT);
    assert_eq!(exit_status.code(), Some(0));
}

fn check_external_supervision(control_sock: &Path) {
    let initial_snap = fetch_status(control_sock);
    assert_eq!(
        initial_snap.shell_ownership_mode.as_deref(),
        Some("external-systemd")
    );
    assert_eq!(
        initial_snap.shell_supervisor_state.as_deref(),
        Some("external")
    );
    assert!(!initial_snap.shell_connected);

    // `ShellRestart` must direct the user to systemd in ExternalSystemd mode.
    let restart_resp = send_request(control_sock, &ControlRequest::ShellRestart { wait: true })
        .expect("send ShellRestart in ExternalSystemd mode");
    match restart_resp {
        ControlResponse::Err { message } => {
            assert!(
                message.contains("systemctl --user restart kylver-shell.service"),
                "unexpected ExternalSystemd ShellRestart error: {message}"
            );
        }
        ControlResponse::Ok { .. } => {
            panic!("ExternalSystemd mode must reject compositor-driven ShellRestart");
        }
    }
}

fn wait_for_external_bar(control_sock: &Path, label: &str) {
    poll_until(label, POLL_TIMEOUT, || {
        let snap = fetch_status(control_sock);
        (snap.shell_connected && snap.panels.iter().any(|p| p.panel_id.starts_with("bar:")))
            .then_some(())
    });
}

// Phase A: Real `kylver-shell` authenticated over `WAYLAND_DISPLAY` via `SO_PEERCRED` while
// an untrusted process (this test binary) is denied `kylver_shell_manager_v1`.
fn check_external_shell_trust(shell_bin: &Path, shell_bin_str: &str) {
    let env = IsolatedEnv::new();
    let mut notify = MockNotifySocket::bind(env.path().join("notify-a.sock"));
    let wayland_name = "kylver-ext-a-wl";
    let wayland_sock = env.runtime_dir.join(wayland_name);
    let control_sock = env.runtime_dir.join("kylver-ext-a-control.sock");

    let mut compositor = spawn_kylver_headless(
        &env,
        SessionSockets {
            notify: notify.path(),
            wayland: wayland_name,
            control: &control_sock,
        },
        &["--external-shell", "--shell-bin", shell_bin_str],
    );
    notify.wait_for_containing("READY=1", POLL_TIMEOUT);

    check_external_supervision(&control_sock);

    // Untrusted client (this test executable != kylver-shell) must NOT see the global.
    let (_untrusted_conn, _untrusted_queue, untrusted) =
        ShellV2Client::connect(&wayland_sock, false);
    assert!(
        untrusted.globals.contains("wl_compositor"),
        "untrusted client must still see standard Wayland globals"
    );
    assert!(
        !untrusted.globals.contains("kylver_shell_manager_v1"),
        "untrusted client must never be advertised kylver_shell_manager_v1"
    );
    assert_eq!(untrusted.advertised_manager_version, None);

    // Matching executable (`kylver-shell`) connects over `WAYLAND_DISPLAY` (no `WAYLAND_SOCKET`).
    let spawn_ext_shell = |env: &IsolatedEnv| -> ChildGuard {
        let mut cmd = Command::new(shell_bin);
        env.apply_to(&mut cmd);
        cmd.env("WAYLAND_DISPLAY", wayland_name)
            .args(["--no-watchers", "--no-extensions"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        ChildGuard::new(cmd.spawn().expect("spawn external kylver-shell"))
    };

    let mut ext_shell_1 = spawn_ext_shell(&env);
    wait_for_external_bar(
        &control_sock,
        "external kylver-shell authenticates via SO_PEERCRED and mounts bar",
    );

    // Simulate `systemctl --user restart kylver-shell.service`: stop shell 1, start shell 2.
    ext_shell_1.send_signal(Signal::TERM);
    assert_eq!(ext_shell_1.wait_for_exit(POLL_TIMEOUT).code(), Some(0));
    poll_until(
        "compositor prunes panels after external shell disconnect",
        POLL_TIMEOUT,
        || {
            let snap = fetch_status(&control_sock);
            (!snap.shell_connected && snap.panels.is_empty()).then_some(())
        },
    );

    let mut ext_shell_2 = spawn_ext_shell(&env);
    wait_for_external_bar(
        &control_sock,
        "reconnected external kylver-shell mounts bar cleanly",
    );

    ext_shell_2.send_signal(Signal::TERM);
    assert_eq!(ext_shell_2.wait_for_exit(POLL_TIMEOUT).code(), Some(0));
    compositor.send_signal(Signal::TERM);
    assert_eq!(compositor.wait_for_exit(POLL_TIMEOUT).code(), Some(0));
}

// Connection 1: binds manager and receives initial `state_snapshot` + `theme_changed`.
fn check_first_connection(wayland_sock: &Path, control_sock: &Path) {
    let (_conn1, mut queue1, mut client1) = ShellV2Client::connect(wayland_sock, true);
    assert_eq!(client1.advertised_manager_version, Some(11));
    assert!(client1.manager.is_some());

    poll_until(
        "first external connection receives snapshot and theme",
        POLL_TIMEOUT,
        || {
            let _ = queue1.roundtrip(&mut client1);
            (!client1.snapshots.is_empty() && client1.theme_updates >= 1).then_some(())
        },
    );
    let snap: CompositorSnapshot =
        serde_json::from_str(&client1.snapshots[0]).expect("parse initial state_snapshot");
    assert_eq!(
        snap.shell_ownership_mode.as_deref(),
        Some("external-systemd")
    );
    assert_eq!(snap.shell_supervisor_state.as_deref(), Some("external"));
    assert!(fetch_status(control_sock).shell_connected);
}

// Connection 2: reconnects and receives fresh `state_snapshot` + `theme_changed`.
fn check_reconnected_client(wayland_sock: &Path, control_sock: &Path) {
    let (_conn2, mut queue2, mut client2) = ShellV2Client::connect(wayland_sock, true);
    assert_eq!(client2.advertised_manager_version, Some(11));
    assert!(client2.manager.is_some());

    poll_until(
        "reconnected external client receives fresh snapshot and theme",
        POLL_TIMEOUT,
        || {
            let _ = queue2.roundtrip(&mut client2);
            (!client2.snapshots.is_empty() && client2.theme_updates >= 1).then_some(())
        },
    );
    let snap: CompositorSnapshot =
        serde_json::from_str(&client2.snapshots[0]).expect("parse reconnected state_snapshot");
    assert_eq!(
        snap.shell_ownership_mode.as_deref(),
        Some("external-systemd")
    );
    assert!(fetch_status(control_sock).shell_connected);
}

// Phase B: Wire-level verification that a matching external executable binds
// `kylver_shell_manager_v1` over `WAYLAND_DISPLAY`, disconnects, reconnects, and receives a
// fresh `state_snapshot` and `theme_changed` on both connections.
fn check_external_protocol_reconnect() {
    let env = IsolatedEnv::new();
    let mut notify = MockNotifySocket::bind(env.path().join("notify-b.sock"));
    let wayland_name = "kylver-ext-b-wl";
    let wayland_sock = env.runtime_dir.join(wayland_name);
    let control_sock = env.runtime_dir.join("kylver-ext-b-control.sock");

    let current_exe = std::env::current_exe().expect("resolve current test executable");
    let current_exe_str = current_exe.to_string_lossy().into_owned();

    let mut compositor = spawn_kylver_headless(
        &env,
        SessionSockets {
            notify: notify.path(),
            wayland: wayland_name,
            control: &control_sock,
        },
        &["--external-shell", "--shell-bin", &current_exe_str],
    );
    notify.wait_for_containing("READY=1", POLL_TIMEOUT);

    check_first_connection(&wayland_sock, &control_sock);
    poll_until(
        "compositor observes external shell disconnect",
        POLL_TIMEOUT,
        || (!fetch_status(&control_sock).shell_connected).then_some(()),
    );

    check_reconnected_client(&wayland_sock, &control_sock);
    compositor.send_signal(Signal::TERM);
    assert_eq!(compositor.wait_for_exit(POLL_TIMEOUT).code(), Some(0));
}

#[test]
fn external_systemd_so_peercred_trust_isolation_and_reconnect() {
    let shell_bin = resolve_or_build_shell_binary();
    let shell_bin_str = shell_bin.to_string_lossy().into_owned();

    check_external_shell_trust(&shell_bin, &shell_bin_str);
    check_external_protocol_reconnect();
}

#[test]
fn compositor_sigterm_teardown_notifies_stopping_exits_zero_and_cleans_sockets() {
    let env = IsolatedEnv::new();
    let mut notify = MockNotifySocket::bind(env.path().join("notify.sock"));
    let wayland_name = "kylver-sigterm-wl";
    let wayland_sock = env.runtime_dir.join(wayland_name);
    let control_sock = env.runtime_dir.join("kylver-sigterm-control.sock");

    let mut compositor = spawn_kylver_headless(
        &env,
        SessionSockets {
            notify: notify.path(),
            wayland: wayland_name,
            control: &control_sock,
        },
        &["--no-shell"],
    );

    notify.wait_for_containing("READY=1", POLL_TIMEOUT);
    assert!(
        wayland_sock.exists(),
        "Wayland socket must exist after READY=1"
    );
    assert!(
        control_sock.exists(),
        "control socket must exist after READY=1"
    );

    let (pong, _) = ipc_ok(&control_sock, &ControlRequest::Ping);
    assert_eq!(pong, "pong");
    let status = fetch_status(&control_sock);
    assert_eq!(status.shell_ownership_mode.as_deref(), Some("disabled"));
    assert_eq!(status.shell_supervisor_state.as_deref(), Some("disabled"));

    compositor.send_signal(Signal::TERM);

    let exit_status = compositor.wait_for_exit(POLL_TIMEOUT);
    assert_eq!(
        exit_status.code(),
        Some(0),
        "kylver must exit with code 0 on SIGTERM, got {exit_status}"
    );
    notify.wait_for_containing("STOPPING=1", Duration::from_secs(5));
    assert!(
        !control_sock.exists(),
        "control IPC socket must be removed on SIGTERM teardown"
    );
    assert!(
        !wayland_sock.exists(),
        "Wayland socket must be removed on SIGTERM teardown"
    );
}

#[test]
fn kylver_shell_sigterm_teardown_notifies_stopping_and_exits_zero() {
    let shell_bin = resolve_or_build_shell_binary();
    let shell_bin_str = shell_bin.to_string_lossy().into_owned();

    let env = IsolatedEnv::new();
    let mut comp_notify = MockNotifySocket::bind(env.path().join("comp-notify.sock"));
    let mut shell_notify = MockNotifySocket::bind(env.path().join("shell-notify.sock"));
    let wayland_name = "kylver-shell-sigterm-wl";
    let control_sock = env.runtime_dir.join("kylver-shell-sigterm-control.sock");

    let mut compositor = spawn_kylver_headless(
        &env,
        SessionSockets {
            notify: comp_notify.path(),
            wayland: wayland_name,
            control: &control_sock,
        },
        &["--external-shell", "--shell-bin", &shell_bin_str],
    );
    comp_notify.wait_for_containing("READY=1", POLL_TIMEOUT);

    let mut shell_cmd = Command::new(&shell_bin);
    env.apply_to(&mut shell_cmd);
    shell_cmd
        .env("WAYLAND_DISPLAY", wayland_name)
        .env("NOTIFY_SOCKET", shell_notify.path())
        .args(["--no-watchers", "--no-extensions"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut shell = ChildGuard::new(shell_cmd.spawn().expect("spawn kylver-shell"));

    shell_notify.wait_for_containing("READY=1", POLL_TIMEOUT);
    poll_until(
        "compositor sees attached kylver-shell",
        POLL_TIMEOUT,
        || fetch_status(&control_sock).shell_connected.then_some(()),
    );

    shell.send_signal(Signal::TERM);
    let shell_exit = shell.wait_for_exit(POLL_TIMEOUT);
    assert_eq!(
        shell_exit.code(),
        Some(0),
        "kylver-shell must exit with code 0 on SIGTERM, got {shell_exit}"
    );
    shell_notify.wait_for_containing("STOPPING=1", Duration::from_secs(5));

    // Verify compositor survived cleanly and noticed disconnect.
    poll_until(
        "compositor disconnects shell after SIGTERM",
        POLL_TIMEOUT,
        || (!fetch_status(&control_sock).shell_connected).then_some(()),
    );

    compositor.send_signal(Signal::TERM);
    assert_eq!(compositor.wait_for_exit(POLL_TIMEOUT).code(), Some(0));
    comp_notify.wait_for_containing("STOPPING=1", Duration::from_secs(5));
}
