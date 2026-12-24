// SPDX-License-Identifier: MIT

//! Headless Smithay Wayland server backend powered by `calloop`.
//!
//! Accepts real Wayland clients without requiring a GPU, DRM device, or host display server,
//! making it ideal for fast isolated CI and integration test harnesses.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::Context;
use kylver_core::{WindowId, WindowPose};
use smithay::reexports::{
    calloop::{
        EventLoop, Interest, LoopHandle, Mode, PostAction, channel,
        generic::Generic,
        timer::{TimeoutAction, Timer},
    },
    wayland_server::{Display, ListeningSocket},
};
use tracing::{debug, info, warn};

use crate::{
    CompositorConfig, SdNotifyGuard, ShellOwnershipMode, ShellSupervisor,
    autostart::AutostartRunner,
    build_session_env,
    ipc::{IpcServer, resolve_control_socket_path},
    poll_shell_supervisor,
    security_context::accept_sandboxed_client,
    session::SessionEnvSync,
    shell_protocol::{ExternalShellTrustConfig, classify_accepted_client},
    signals::ShutdownSignalWatcher,
    spawn_initial_command,
    state::{BackendStartup, KylverState},
    write_ready_file,
};

mod control;
use control::HeadlessControl;
pub use control::{
    InputRoute, KeyStepAction, RecordingFrame, Relocation, SequenceHook, SequenceOutcome,
    SequenceRequest, SequenceStatus, SequenceStep, WindowSample,
};

/// Diagnostic snapshot of a mounted out-of-process `kylver-shell` panel in the headless
/// compositor (used by two-process E2E integration tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadlessPanelInfo {
    /// Symbolic panel identifier (e.g. `"bar:kylver-0"`, `"launcher"`).
    pub panel_id: String,
    /// Semantic role wire label (`"bar"`, `"launcher"`, ...).
    pub role: String,
    /// Compositor layer wire label (`"bar"`, `"overlay"`, ...).
    pub layer: String,
    /// Whether the panel is currently marked visible.
    pub visible: bool,
    /// Logical panel width set via `set_geometry`.
    pub width: u32,
    /// Logical panel height set via `set_geometry`.
    pub height: u32,
    /// Whether a validated `memfd` ring is attached to this panel.
    pub has_ring: bool,
    /// Sequence number of the most recently acknowledged `commit_frame`, if any.
    pub last_frame_seq: Option<u32>,
}

/// Diagnostic snapshot of an attached `kylver_rune_surface_v1` window surface in the headless
/// compositor (used by integration tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadlessRuneSurfaceInfo {
    /// Logical width reported by the latest valid `commit_frame`.
    pub logical_width: u32,
    /// Logical height reported by the latest valid `commit_frame`.
    pub logical_height: u32,
    /// Whether a validated `memfd` ring is attached to this surface.
    pub has_ring: bool,
    /// Sequence number of the most recently acknowledged `commit_frame`, if any.
    pub last_frame_seq: Option<u32>,
    /// Whether the surface requested another animation frame on its latest commit.
    pub wants_next_frame: bool,
}

/// Diagnostic pose snapshot of a managed window inside the headless compositor.
#[derive(Debug, Clone, PartialEq)]
pub struct HeadlessWindowPose {
    /// Compositor-assigned window ID.
    pub id: WindowId,
    /// Layout-emitted target pose (including `hidden`, `hover_focusable`, and `tab_strip`).
    pub desired: WindowPose,
    /// Spring-reconciled live visual pose.
    pub visual: WindowPose,
}

#[derive(Clone)]
struct HeadlessReadyInfo {
    socket_name: String,
    socket_path: PathBuf,
    control_socket_path: Option<PathBuf>,
}

/// Running headless compositor instance managed by a background thread (primarily for tests).
pub struct HeadlessHandle {
    socket_name: String,
    socket_path: PathBuf,
    control_socket_path: Option<PathBuf>,
    control_tx: channel::Sender<HeadlessControl>,
    join: Option<JoinHandle<anyhow::Result<()>>>,
}

impl Drop for HeadlessHandle {
    fn drop(&mut self) {
        let _ = self.control_tx.send(HeadlessControl::Stop);
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

/// Spawns a headless compositor on a background thread and waits until its Wayland socket is ready.
///
/// # Errors
/// Returns an error if the compositor fails to bind its socket or initialize its state.
pub fn spawn_headless(config: CompositorConfig) -> anyhow::Result<HeadlessHandle> {
    spawn(config, None)
}

pub fn spawn_headless_virtual(config: CompositorConfig) -> anyhow::Result<HeadlessHandle> {
    spawn(config, Some(0))
}

fn spawn(config: CompositorConfig, virtual_ms: Option<u64>) -> anyhow::Result<HeadlessHandle> {
    let (ready_tx, ready_rx) = mpsc::channel::<anyhow::Result<HeadlessReadyInfo>>();
    let (control_tx, control_rx) = channel::channel::<HeadlessControl>();

    let join = thread::Builder::new()
        .name("kylver-headless".to_owned())
        .spawn(move || run_loop(config, Some(ready_tx), Some(control_rx), virtual_ms))
        .context("failed to spawn headless compositor thread")?;

    let ready = ready_rx
        .recv()
        .context("headless compositor exited before signaling readiness")??;

    Ok(HeadlessHandle {
        socket_name: ready.socket_name,
        socket_path: ready.socket_path,
        control_socket_path: ready.control_socket_path,
        control_tx,
        join: Some(join),
    })
}

/// Runs the headless Wayland compositor in the foreground on the current thread.
///
/// # Errors
/// Returns an error if socket binding, state initialization, or the `calloop` loop fails.
pub fn run(config: CompositorConfig) -> anyhow::Result<()> {
    run_loop(config, None, None, None)
}

struct LoopData {
    display: Display<KylverState>,
    state: KylverState,
    ipc: Option<IpcServer>,
    virtual_ms: Option<u64>,
}

pub(crate) fn bind_socket(
    socket_name: Option<&str>,
) -> anyhow::Result<(ListeningSocket, String, PathBuf)> {
    match socket_name {
        Some(name) if Path::new(name).is_absolute() => {
            let path = PathBuf::from(name);
            let socket = ListeningSocket::bind_absolute(path.clone())
                .with_context(|| format!("failed to bind Wayland socket at `{name}`"))?;
            Ok((socket, name.to_owned(), path))
        }
        Some(name) => {
            let socket = ListeningSocket::bind(name)
                .with_context(|| format!("failed to bind Wayland socket `{name}`"))?;
            let path = resolve_runtime_socket_path(name);
            Ok((socket, name.to_owned(), path))
        }
        None => {
            let socket = ListeningSocket::bind_auto("wayland", 1..33)
                .context("failed to auto-bind Wayland listening socket")?;
            let bound = socket
                .socket_name()
                .context("bound socket had no name")?
                .to_string_lossy()
                .into_owned();
            let path = resolve_runtime_socket_path(&bound);
            Ok((socket, bound, path))
        }
    }
}

fn resolve_runtime_socket_path(name: &str) -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join(name)
}

struct HeadlessSetup {
    event_loop: EventLoop<'static, LoopData>,
    data: LoopData,
    ready_info: HeadlessReadyInfo,
    signal_watcher: Option<Arc<ShutdownSignalWatcher>>,
    shell_supervisor: ShellSupervisor,
    session_env_pairs: Vec<(String, String)>,
    session_env_sync: SessionEnvSync,
    session_env_published: bool,
    sd_notify: Option<SdNotifyGuard>,
}

fn run_loop(
    config: CompositorConfig,
    ready_tx: Option<mpsc::Sender<anyhow::Result<HeadlessReadyInfo>>>,
    control_rx: Option<channel::Channel<HeadlessControl>>,
    virtual_ms: Option<u64>,
) -> anyhow::Result<()> {
    let setup = setup_headless(&config, ready_tx.is_none(), control_rx, virtual_ms);
    if let Some(tx) = ready_tx {
        let result = setup
            .as_ref()
            .map(|s| s.ready_info.clone())
            .map_err(|err| anyhow::anyhow!("{err:#}"));
        let _ = tx.send(result);
    }
    let mut setup = setup?;
    let result = setup.dispatch();
    setup.shutdown();
    result
}

fn setup_headless(
    config: &CompositorConfig,
    is_foreground_cli: bool,
    control_rx: Option<channel::Channel<HeadlessControl>>,
    virtual_ms: Option<u64>,
) -> anyhow::Result<HeadlessSetup> {
    let event_loop: EventLoop<'static, LoopData> =
        EventLoop::try_new().context("failed to create calloop event loop")?;
    let mut display: Display<KylverState> = crate::backend::create_wayland_display()?;
    let display_handle = display.handle();
    let signal_watcher = is_foreground_cli
        .then(|| register_shutdown(&event_loop))
        .transpose()?;
    let (socket, socket_name, socket_path) = bind_socket(config.socket_name.as_deref())?;
    let mut state = headless_state(config, display_handle, &socket_name)?;
    let ipc = bind_ipc(config, is_foreground_cli, &socket_name)?;
    let control_socket_path = ipc.as_ref().map(|srv| srv.socket_path().to_path_buf());

    register_listener(&event_loop, socket, config)?;
    register_wakeups(&event_loop, &mut display, ipc.as_ref())?;
    register_frame_timer(&event_loop)?;
    register_control(&event_loop, control_rx)?;

    let session_env = build_session_env(
        &socket_name,
        control_socket_path.as_deref(),
        config.enable_keyring,
    );
    let session_env_pairs = session_env.as_pairs();
    let session_env_sync = SessionEnvSync::new();
    let session_env_published =
        !state.headless_mode && publish_session(&session_env_sync, &session_env);
    let mut shell_supervisor =
        ShellSupervisor::with_defaults(config.shell_ownership, config.shell_binary.clone());
    sync_telemetry(&mut state, &shell_supervisor);

    let sd_notify = announce_ready(config, &socket_name, is_foreground_cli)?;

    shell_supervisor.start_initial(
        &display.handle(),
        &socket_name,
        &session_env_pairs,
        Instant::now(),
    );
    sync_telemetry(&mut state, &shell_supervisor);
    spawn_initial_command(&config.spawn_command, &session_env);

    if config.enable_autostart && !state.headless_mode {
        launch_autostart(&session_env_sync, &session_env);
    }
    let ready_info = HeadlessReadyInfo {
        socket_name,
        socket_path,
        control_socket_path,
    };
    Ok(HeadlessSetup {
        event_loop,
        data: LoopData {
            display,
            state,
            ipc,
            virtual_ms,
        },
        ready_info,
        signal_watcher,
        shell_supervisor,
        session_env_pairs,
        session_env_sync,
        session_env_published,
        sd_notify,
    })
}

fn register_control(
    event_loop: &EventLoop<'static, LoopData>,
    control_rx: Option<channel::Channel<HeadlessControl>>,
) -> anyhow::Result<()> {
    if let Some(rx) = control_rx {
        event_loop
            .handle()
            .insert_source(rx, |event, _, data| match event {
                channel::Event::Msg(message) => data.handle_control(message),
                channel::Event::Closed => data.state.should_quit = true,
            })
            .map_err(|err| anyhow::anyhow!("failed to register control channel: {err}"))?;
    }
    Ok(())
}

fn announce_ready(
    config: &CompositorConfig,
    socket_name: &str,
    is_foreground_cli: bool,
) -> anyhow::Result<Option<SdNotifyGuard>> {
    if let Some(path) = config.ready_file.as_deref() {
        write_ready_file(path, socket_name)?;
    }

    let sd_notify = is_foreground_cli.then(|| {
        SdNotifyGuard::notify_ready(&format!(
            "kylver headless compositor listening on {socket_name}"
        ))
    });

    Ok(sd_notify)
}

fn headless_state(
    config: &CompositorConfig,
    display_handle: smithay::reexports::wayland_server::DisplayHandle,
    socket_name: &str,
) -> anyhow::Result<KylverState> {
    let backend = BackendStartup {
        display_handle,
        socket_name: socket_name.to_owned(),
        initial_size: config.initial_size,
        track_renderer_buffers: false,
    };
    let mut state = KylverState::from_backend(backend, config)?;
    state.headless_mode = true;
    state.max_outcome_strength = Some(kylver_protocol::automation::OutcomeStrength::Committed);

    Ok(state)
}

fn bind_ipc(
    config: &CompositorConfig,
    is_foreground_cli: bool,
    socket_name: &str,
) -> anyhow::Result<Option<IpcServer>> {
    let control_socket_target = if let Some(explicit) = config.control_socket.as_deref() {
        Some(explicit.to_path_buf())
    } else if is_foreground_cli {
        Some(resolve_control_socket_path(None, socket_name))
    } else {
        None
    };

    control_socket_target
        .map(|path| IpcServer::bind_with_broker(path, config.broker_binary.as_deref()))
        .transpose()
}

fn register_shutdown(
    event_loop: &EventLoop<'static, LoopData>,
) -> anyhow::Result<Arc<ShutdownSignalWatcher>> {
    let watcher = Arc::new(
        ShutdownSignalWatcher::new().context("failed to register POSIX shutdown signal watcher")?,
    );
    let signal_poll_fd = watcher.poll_fd()?;
    let cb_watcher = Arc::clone(&watcher);
    event_loop
        .handle()
        .insert_source(
            Generic::new(signal_poll_fd, Interest::READ, Mode::Level),
            move |_, _, data: &mut LoopData| {
                if let Some(sig) = cb_watcher.drain_signal() {
                    info!(
                        signal = %sig,
                        "received shutdown signal; stopping headless compositor"
                    );
                    data.state.should_quit = true;
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|err| anyhow::anyhow!("failed to register shutdown signal source: {err}"))?;
    Ok(watcher)
}

fn register_listener(
    event_loop: &EventLoop<'static, LoopData>,
    socket: ListeningSocket,
    config: &CompositorConfig,
) -> anyhow::Result<()> {
    let shell_ownership = config.shell_ownership;
    let external_trust = (shell_ownership == ShellOwnershipMode::ExternalSystemd)
        .then(|| ExternalShellTrustConfig::for_current_user(config.shell_binary.as_deref()));
    event_loop
        .handle()
        .insert_source(
            Generic::new(socket, Interest::READ, Mode::Level),
            move |_, listener, data: &mut LoopData| {
                while let Some(client_stream) = listener.accept()? {
                    let client_state = classify_accepted_client(
                        &client_stream,
                        shell_ownership,
                        external_trust.as_ref(),
                    );
                    if let Err(err) = data
                        .display
                        .handle()
                        .insert_client(client_stream, Arc::new(client_state))
                    {
                        warn!(error = %err, "failed to insert Wayland client");
                    }
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|err| anyhow::anyhow!("failed to register socket source: {err}"))?;
    Ok(())
}

fn register_wakeups(
    event_loop: &EventLoop<'static, LoopData>,
    display: &mut Display<KylverState>,
    ipc: Option<&IpcServer>,
) -> anyhow::Result<()> {
    // Wake `calloop` immediately whenever any connected Wayland client sends requests
    // instead of waiting for the 4 ms dispatch timeout. `dispatch_clients()` drains
    // client readability right after `event_loop.dispatch(...)` returns, so `Mode::Level`
    // does not busy-spin while clients are idle.
    let wayland_poll_fd = display
        .backend()
        .poll_fd()
        .try_clone_to_owned()
        .context("failed to clone Wayland display poll fd")?;
    event_loop
        .handle()
        .insert_source(
            Generic::new(wayland_poll_fd, Interest::READ, Mode::Level),
            |_, _, _data: &mut LoopData| Ok(PostAction::Continue),
        )
        .map_err(|err| anyhow::anyhow!("failed to register Wayland poll fd: {err}"))?;

    if let Some(srv) = ipc {
        for poll_fd in srv.poll_fds()? {
            event_loop
                .handle()
                .insert_source(
                    Generic::new(poll_fd, Interest::READ, Mode::Level),
                    |_, _, _data: &mut LoopData| Ok(PostAction::Continue),
                )
                .map_err(|err| anyhow::anyhow!("failed to register IPC poll fd: {err}"))?;
        }
    }
    Ok(())
}

fn register_frame_timer(event_loop: &EventLoop<'static, LoopData>) -> anyhow::Result<()> {
    event_loop
        .handle()
        .insert_source(
            Timer::from_duration(Duration::from_millis(8)),
            |_, _, data: &mut LoopData| {
                data.state.poll_plugin_reloads();
                if data.virtual_ms.is_none() {
                    let _ = data.state.tick_animations();
                }
                data.state.send_frame_callbacks();
                if data.state.core.is_locked() {
                    let _ = data.state.mark_all_outputs_locked_frame_presented();
                }
                TimeoutAction::ToDuration(Duration::from_millis(16))
            },
        )
        .map_err(|err| anyhow::anyhow!("failed to register frame timer: {err}"))?;
    Ok(())
}

fn publish_session(
    session_env_sync: &SessionEnvSync,
    session_env: &crate::session::SessionEnv,
) -> bool {
    let report = session_env_sync.publish_startup(session_env);
    debug!(
        systemd_updated = report.systemd_updated,
        dbus_updated = report.dbus_updated,
        "published compositor startup session environment"
    );
    report.systemd_updated
}

fn launch_autostart(session_env_sync: &SessionEnvSync, session_env: &crate::session::SessionEnv) {
    let systemd_autostart_active = session_env_sync.is_systemd_autostart_active();
    let report =
        AutostartRunner::launch_if_not_systemd_managed(session_env, systemd_autostart_active);
    debug!(
        skipped_systemd = report.skipped_systemd,
        launched = report.launched_immediate.len(),
        delayed = report.scheduled_delayed.len(),
        failed = report.failed.len(),
        "completed XDG autostart evaluation"
    );
}

fn sync_telemetry(state: &mut KylverState, shell_supervisor: &ShellSupervisor) {
    state.sync_shell_supervisor_telemetry(
        shell_supervisor.mode(),
        shell_supervisor.status(),
        shell_supervisor.restart_count(),
    );
}

impl HeadlessSetup {
    fn wait_timeout(&self, now: Instant) -> Duration {
        let mut wait_timeout = Duration::from_millis(4);
        if let Some(shell_wait) = self.shell_supervisor.next_wakeup(now) {
            wait_timeout = wait_timeout.min(shell_wait);
        }
        if let Some(idle_wait) = self.data.state.next_idle_deadline(now) {
            wait_timeout = wait_timeout.min(idle_wait);
        }
        if let Some(stash_wait) = self.data.state.next_stash_freeze_deadline(now) {
            wait_timeout = wait_timeout.min(stash_wait);
        }
        wait_timeout
    }

    fn dispatch(&mut self) -> anyhow::Result<()> {
        let ready = &self.ready_info;
        info!(
            wayland_display = %ready.socket_name,
            path = %ready.socket_path.display(),
            control_socket = ?ready.control_socket_path,
            shell_ownership = self.shell_supervisor.mode().as_str(),
            "kylver headless compositor listening"
        );

        if let Some(sig) = self.signal_watcher.as_ref().and_then(|w| w.drain_signal()) {
            info!(
                signal = %sig,
                "received shutdown signal during startup; stopping headless compositor"
            );
            self.data.state.should_quit = true;
        }

        let notify_systemd = self.sd_notify.is_some();
        while !self.data.state.should_quit {
            let wait_timeout = self.wait_timeout(Instant::now());
            let data = &mut self.data;
            self.event_loop
                .dispatch(Some(wait_timeout), data)
                .context("calloop dispatch error")?;
            if data.state.should_quit {
                break;
            }
            data.display
                .dispatch_clients(&mut data.state)
                .context("Wayland client dispatch failed")?;
            data.state.color_management.flush_pending_info_done();
            let _ = data.state.poll_clipboard_persistence();
            let _ = data.state.poll_session_lock();
            register_pending_security_contexts(&self.event_loop.handle(), &mut data.state);
            let now = Instant::now();
            data.state.poll_idle_notifications(now);
            let _ = data.state.tick_stash_suspend(now);
            data.state.ack_headless_shell_frames();
            data.state.process_headless_captures();
            let _ = data.state.poll_capture_completions();
            if let Some(ref mut srv) = data.ipc {
                let _ = srv.poll(&mut data.state);
            }
            data.state.poll_hdr_runtime_events();
            let _ = poll_shell_supervisor(
                &mut self.shell_supervisor,
                &mut data.state,
                crate::ShellPollContext {
                    display_handle: &data.display.handle(),
                    socket_name: &ready.socket_name,
                    extra_env: &self.session_env_pairs,
                    notify_systemd,
                },
            );
            data.state
                .flush_display_clients(&mut data.display)
                .context("Wayland client flush failed")?;
        }
        self.data.state.shutdown_hdr_state();
        Ok(())
    }

    fn shutdown(self) {
        let HeadlessSetup {
            event_loop,
            mut data,
            ready_info: ready,
            signal_watcher,
            mut shell_supervisor,
            session_env_pairs: _session_env_pairs,
            session_env_sync,
            session_env_published,
            sd_notify,
        } = self;
        // Deterministic teardown sequence:
        // 1. (XWayland is not hosted in the headless backend.)
        // 2. Gracefully stop any compositor-owned kylver-shell child process.
        shell_supervisor.shutdown(Duration::from_secs(2));
        // 3. (DRM-only CTM and explicit-sync release cleanup is N/A in headless.)
        // 4. Drop control IPC server (flushes pending responses & removes socket) and Wayland listener.
        drop(data.ipc.take());
        drop(event_loop);
        // 5. Unset session environment keys if published on startup.
        if session_env_published {
            let _ = session_env_sync.unset_session_env();
        }
        // 6. Emit STOPPING=1 via SdNotifyGuard drop.
        drop(sd_notify);
        drop(signal_watcher);

        info!(wayland_display = %ready.socket_name, "kylver headless compositor stopped");
    }
}

fn register_pending_security_contexts(
    loop_handle: &LoopHandle<'static, LoopData>,
    state: &mut KylverState,
) {
    for source in state.take_pending_security_contexts() {
        let context = source.context().clone();
        let cb_context = context.clone();
        if let Err(err) = loop_handle.insert_source(source, move |stream, &mut (), data| {
            let _ = accept_sandboxed_client(&data.display.handle(), stream, &cb_context);
        }) {
            warn!(
                sandbox_engine = ?context.sandbox_engine,
                app_id = ?context.app_id,
                instance_id = ?context.instance_id,
                error = %err,
                "failed to insert wp_security_context_v1 listener source into headless calloop"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, os::unix::net::UnixStream};

    use kylver_core::{OutputId, Size};
    use kylver_protocol::{
        ipc::{ControlRequest, MonitorCommand, OutputSummary, send_request},
        wayland::client::{
            kylver_shell_manager_v1::{
                Event as ShellMgrEvent, KylverShellManagerV1 as ShellMgr, PanelLayer as ShellLayer,
                PanelRole as ShellRole,
            },
            kylver_shell_panel_v1::{Event as ShellPanelEvent, KylverShellPanelV1 as ShellPanel},
        },
    };
    use tempfile::TempDir;
    use wayland_client::{
        Connection, Dispatch, EventQueue, QueueHandle, WEnum,
        protocol::{wl_compositor, wl_output, wl_pointer, wl_registry, wl_seat, wl_surface},
    };
    use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

    use super::*;
    use crate::BackendKind;

    #[derive(Default)]
    struct MultiOutClient {
        compositor: Option<wl_compositor::WlCompositor>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        seat: Option<wl_seat::WlSeat>,
        pointer: Option<wl_pointer::WlPointer>,
        outputs: HashMap<u32, wl_output::WlOutput>,
        output_names: HashMap<u32, String>,
        removed_globals: Vec<u32>,
        button_presses: usize,
        last_configure_serial: Option<u32>,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for MultiOutClient {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            (): &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            match event {
                wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } => match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                    }
                    "xdg_wm_base" => {
                        state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                    }
                    "wl_seat" => {
                        state.seat = Some(registry.bind(name, version.min(7), qh, ()));
                    }
                    "wl_output" => {
                        let out: wl_output::WlOutput =
                            registry.bind(name, version.min(4), qh, name);
                        state.outputs.insert(name, out);
                    }
                    _ => {}
                },
                wl_registry::Event::GlobalRemove { name } => {
                    state.outputs.remove(&name);
                    state.output_names.remove(&name);
                    state.removed_globals.push(name);
                }
                _ => {}
            }
        }
    }

    impl Dispatch<wl_compositor::WlCompositor, ()> for MultiOutClient {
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

    impl Dispatch<wl_surface::WlSurface, ()> for MultiOutClient {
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

    impl Dispatch<wl_output::WlOutput, u32> for MultiOutClient {
        fn event(
            state: &mut Self,
            _: &wl_output::WlOutput,
            event: wl_output::Event,
            &global_name: &u32,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            record_output_name(&mut state.output_names, global_name, event);
        }
    }

    impl Dispatch<wl_seat::WlSeat, ()> for MultiOutClient {
        fn event(
            state: &mut Self,
            seat: &wl_seat::WlSeat,
            event: wl_seat::Event,
            (): &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_seat::Event::Capabilities { .. } = event
                && state.pointer.is_none()
            {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
        }
    }

    impl Dispatch<wl_pointer::WlPointer, ()> for MultiOutClient {
        fn event(
            state: &mut Self,
            _: &wl_pointer::WlPointer,
            event: wl_pointer::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_pointer::Event::Button {
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } = event
            {
                state.button_presses += 1;
            }
        }
    }

    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for MultiOutClient {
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

    impl Dispatch<xdg_surface::XdgSurface, ()> for MultiOutClient {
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

    impl Dispatch<xdg_toplevel::XdgToplevel, ()> for MultiOutClient {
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

    #[derive(Default)]
    struct TrustedShellClient {
        compositor: Option<wl_compositor::WlCompositor>,
        manager: Option<ShellMgr>,
        outputs: HashMap<u32, wl_output::WlOutput>,
        output_names: HashMap<u32, String>,
        closed_panels: Vec<String>,
        panel_configures: HashMap<String, Vec<(u32, u32, u32, String)>>,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for TrustedShellClient {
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
                    "kylver_shell_manager_v1" => {
                        state.manager = Some(registry.bind(name, version.min(3), qh, ()));
                    }
                    "wl_output" => {
                        let out: wl_output::WlOutput =
                            registry.bind(name, version.min(4), qh, name);
                        state.outputs.insert(name, out);
                    }
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<wl_compositor::WlCompositor, ()> for TrustedShellClient {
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

    impl Dispatch<wl_surface::WlSurface, ()> for TrustedShellClient {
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

    impl Dispatch<wl_output::WlOutput, u32> for TrustedShellClient {
        fn event(
            state: &mut Self,
            _: &wl_output::WlOutput,
            event: wl_output::Event,
            &global_name: &u32,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            record_output_name(&mut state.output_names, global_name, event);
        }
    }

    impl Dispatch<ShellMgr, ()> for TrustedShellClient {
        fn event(
            _: &mut Self,
            _: &ShellMgr,
            _: ShellMgrEvent,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<ShellPanel, String> for TrustedShellClient {
        fn event(
            state: &mut Self,
            _: &ShellPanel,
            event: ShellPanelEvent,
            key: &String,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                ShellPanelEvent::Configure {
                    width,
                    height,
                    scale_120,
                    output_name,
                } => {
                    state
                        .panel_configures
                        .entry(key.clone())
                        .or_default()
                        .push((width, height, scale_120, output_name));
                }
                ShellPanelEvent::Closed => {
                    state.closed_panels.push(key.clone());
                }
                _ => {}
            }
        }
    }

    fn record_output_name(
        names: &mut HashMap<u32, String>,
        global_name: u32,
        event: wl_output::Event,
    ) {
        if let wl_output::Event::Name { name } = event {
            names.insert(global_name, name);
        }
    }

    fn add_secondary_output(handle: &HeadlessHandle) -> OutputId {
        // Add a second virtual output right of kylver-0 at x=1280 with 1.5x scale (1920x1080 -> 1280x720).
        let out2_id = handle
            .add_virtual_output(OutputSummary {
                name: "DP-2".to_owned(),
                width: 1920,
                height: 1080,
                refresh_mhz: 120_000,
                scale_120: 180,
                x: 1280,
                y: 0,
                ..OutputSummary::default()
            })
            .expect("add DP-2");
        assert_eq!(out2_id, OutputId(2));

        // Snapshot reports both outputs in deterministic (x, y, name) order with independent workspaces.
        let snap = handle.compositor_snapshot().expect("snapshot");
        assert_eq!(snap.outputs.len(), 2);
        assert_eq!(snap.outputs[0].name, "kylver-0");
        assert_eq!(snap.outputs[0].active_workspace, 1);
        assert_eq!(snap.outputs[1].name, "DP-2");
        assert_eq!(snap.outputs[1].active_workspace, 1);
        out2_id
    }

    fn focus_secondary_output(handle: &HeadlessHandle) {
        // Move pointer onto DP-2 (global x=1600, y=360) -> focuses DP-2 (workspace 2).
        handle
            .send_pointer_motion(1600.0, 360.0)
            .expect("move to DP-2");
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let s = handle.compositor_snapshot().expect("snap focus");
            if s.outputs.iter().any(|o| o.focused && o.name == "DP-2") {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let s = handle.compositor_snapshot().expect("snap ws2");
        assert!(
            s.outputs.iter().any(|o| o.focused && o.name == "DP-2"),
            "expected DP-2 focused"
        );
    }

    fn verify_cross_output_clicks(
        handle: &HeadlessHandle,
        queue: &mut EventQueue<MultiOutClient>,
        client: &mut MultiOutClient,
        windows: [WindowId; 2],
    ) {
        let [w1_id, w2_id] = windows;
        // Click window 1 on output 1, then click window 2 on output 2.
        handle.send_pointer_motion(300.0, 300.0).expect("move w1");
        handle.send_pointer_button(0x110, true).expect("press w1");
        handle
            .send_pointer_button(0x110, false)
            .expect("release w1");
        queue.roundtrip(client).expect("click w1 roundtrip");
        assert_eq!(
            handle.pointer_target_window().expect("target w1"),
            Some(w1_id)
        );
        assert_eq!(
            handle
                .compositor_snapshot()
                .expect("focus w1")
                .focused_window_id,
            Some(w1_id.0)
        );

        handle.send_pointer_motion(1600.0, 300.0).expect("move w2");
        handle.send_pointer_button(0x110, true).expect("press w2");
        handle
            .send_pointer_button(0x110, false)
            .expect("release w2");
        queue.roundtrip(client).expect("click w2 roundtrip");
        assert_eq!(
            handle.pointer_target_window().expect("target w2"),
            Some(w2_id)
        );
        assert_eq!(
            handle
                .compositor_snapshot()
                .expect("focus w2")
                .focused_window_id,
            Some(w2_id.0)
        );
        assert!(
            client.button_presses >= 2,
            "client must receive pointer clicks across both outputs"
        );
    }

    struct MountedPanel {
        _panel: ShellPanel,
        _surface: wl_surface::WlSurface,
    }

    fn mount_panels(
        shell_client: &mut TrustedShellClient,
        shell_queue: &mut EventQueue<TrustedShellClient>,
        sqh: &QueueHandle<TrustedShellClient>,
    ) -> [MountedPanel; 2] {
        let dp2_wl_out = shell_client
            .outputs
            .iter()
            .find(|(gid, _)| shell_client.output_names.get(gid).map(String::as_str) == Some("DP-2"))
            .map(|(_, o)| o.clone())
            .expect("DP-2 wl_output");
        let scomp = shell_client.compositor.clone().expect("shell comp");
        let smgr = shell_client.manager.clone().expect("shell mgr");

        let ps_dp2 = scomp.create_surface(sqh, ());
        let bar = smgr.create_panel(
            &ps_dp2,
            Some(&dp2_wl_out),
            ShellRole::Bar,
            ShellLayer::Bar,
            "bar:DP-2".to_owned(),
            sqh,
            "bar:DP-2".to_owned(),
        );
        let ps_unpinned = scomp.create_surface(sqh, ());
        let launcher = smgr.create_panel(
            &ps_unpinned,
            None,
            ShellRole::Launcher,
            ShellLayer::Overlay,
            "launcher".to_owned(),
            sqh,
            "launcher".to_owned(),
        );
        shell_queue
            .roundtrip(shell_client)
            .expect("panel create rt");
        [
            MountedPanel {
                _panel: bar,
                _surface: ps_dp2,
            },
            MountedPanel {
                _panel: launcher,
                _surface: ps_unpinned,
            },
        ]
    }

    fn disable_output(name: &str) -> ControlRequest {
        ControlRequest::Monitor {
            command: MonitorCommand::Set {
                name: name.to_owned(),
                width: None,
                height: None,
                refresh_mhz: None,
                scale_120: None,
                transform: None,
                x: None,
                y: None,
                mirror_of: None,
                enabled: Some(false),
                vrr: None,
                tearing: None,
                hdr: None,
                confirm: false,
                suppress_confirm_popover: false,
            },
        }
    }

    fn verify_last_output_protection(control_sock: &Path) {
        // Verify IPC MonitorCommand::{List, Set} can address DP-2 and refuses disabling the last active head.
        let list_resp = send_request(
            control_sock,
            &ControlRequest::Monitor {
                command: MonitorCommand::List,
            },
        )
        .expect("monitor list");
        assert!(matches!(
            list_resp,
            kylver_protocol::ipc::ControlResponse::Ok { .. }
        ));

        // Disable DP-2 via IPC succeeds because kylver-0 remains active.
        let disable_dp2 =
            send_request(control_sock, &disable_output("DP-2")).expect("disable DP-2");
        assert!(
            matches!(
                disable_dp2,
                kylver_protocol::ipc::ControlResponse::Ok { .. }
            ),
            "disabling secondary head must succeed: {disable_dp2:?}"
        );

        // Refusing to disable kylver-0 while DP-2 is disabled (last active head).
        let disable_last =
            send_request(control_sock, &disable_output("kylver-0")).expect("disable last head");
        assert!(
            matches!(
                disable_last,
                kylver_protocol::ipc::ControlResponse::Err { .. }
            ),
            "disabling the last active head must be refused"
        );
    }

    fn reenable_and_remove(handle: &HeadlessHandle, out2_id: OutputId) {
        // Re-enable DP-2 via reconfigure_output, then remove DP-2 and verify migration + panel close.
        let _ = handle
            .reconfigure_output(
                out2_id,
                OutputSummary {
                    name: "DP-2".to_owned(),
                    width: 1920,
                    height: 1080,
                    refresh_mhz: 120_000,
                    scale_120: 180,
                    x: 1280,
                    y: 0,
                    enabled: true,
                    ..OutputSummary::default()
                },
            )
            .expect("re-enable DP-2");

        assert!(
            handle.remove_virtual_output(out2_id).expect("remove DP-2"),
            "DP-2 removal must return true"
        );
    }

    fn verify_migration(
        handle: &HeadlessHandle,
        client: &MultiOutClient,
        shell_client: &TrustedShellClient,
    ) {
        assert_eq!(
            client.outputs.len(),
            1,
            "client must have 1 remaining wl_output"
        );
        assert!(
            shell_client.closed_panels.contains(&"bar:DP-2".to_owned()),
            "pinned panel on removed DP-2 must receive closed"
        );
        assert!(
            !shell_client.closed_panels.contains(&"launcher".to_owned()),
            "unpinned launcher must remain alive and re-anchored to kylver-0"
        );
        assert_eq!(
            shell_client
                .panel_configures
                .get("launcher")
                .and_then(|v| v.last())
                .map(|(_, _, _, name)| name.as_str()),
            Some("kylver-0")
        );

        // Both windows remain alive on kylver-0 after DP-2 removal.
        let post_snap = handle.compositor_snapshot().expect("post-remove snap");
        assert_eq!(post_snap.outputs.len(), 1);
        assert_eq!(post_snap.outputs[0].name, "kylver-0");
        assert_eq!(post_snap.windows.len(), 2);
    }

    fn start_compositor(tmp: &TempDir, control_sock: &Path) -> HeadlessHandle {
        let wayland_sock = tmp.path().join("kylver-multi.sock");
        let config = CompositorConfig {
            backend: BackendKind::Headless,
            socket_name: Some(wayland_sock.to_string_lossy().into_owned()),
            initial_size: Size::new(1280, 720),
            control_socket: Some(control_sock.to_path_buf()),
            user_theme_path: Some(tmp.path().join("theme.toml")),
            ..CompositorConfig::default()
        };
        spawn_headless(config).expect("spawn headless")
    }

    #[test]
    fn headless_multi_output_globals_independent_workspaces_cross_output_clicks_and_migration() {
        let tmp = TempDir::new().expect("tempdir");
        let control_sock = tmp.path().join("kylver-multi-ctl.sock");
        let handle = start_compositor(&tmp, &control_sock);

        let out2_id = add_secondary_output(&handle);
        // Connect a Wayland app client and verify two distinct wl_output globals.
        let stream = UnixStream::connect(handle.socket_path()).expect("connect client");
        let conn = Connection::from_socket(stream).expect("conn");
        let mut queue = conn.new_event_queue::<MultiOutClient>();
        let qh = queue.handle();
        let mut client = MultiOutClient::default();
        let _reg = conn.display().get_registry(&qh, ());
        queue.roundtrip(&mut client).expect("roundtrip 1");
        queue.roundtrip(&mut client).expect("roundtrip 2");
        assert_eq!(client.outputs.len(), 2);
        let names: Vec<&str> = client.output_names.values().map(String::as_str).collect();
        assert!(names.contains(&"kylver-0") && names.contains(&"DP-2"));

        // Create window 1 on kylver-0 (workspace 1).
        let comp = client.compositor.clone().expect("compositor");
        let wm = client.wm_base.clone().expect("wm_base");
        let s1 = comp.create_surface(&qh, ());
        let xs1 = wm.get_xdg_surface(&s1, &qh, ());
        let _t1 = xs1.get_toplevel(&qh, ());
        s1.commit();
        queue.roundtrip(&mut client).expect("map w1");
        let snap1 = handle.compositor_snapshot().expect("snap1");
        assert_eq!(snap1.windows.len(), 1);
        let w1_id = WindowId(snap1.windows[0].id);
        assert_eq!(snap1.windows[0].workspace_id, 1);

        focus_secondary_output(&handle);
        // Create window 2 on DP-2 (workspace 2).
        let s2 = comp.create_surface(&qh, ());
        let xs2 = wm.get_xdg_surface(&s2, &qh, ());
        let _t2 = xs2.get_toplevel(&qh, ());
        s2.commit();
        queue.roundtrip(&mut client).expect("map w2");
        let snap2 = handle.compositor_snapshot().expect("snap2");
        assert_eq!(snap2.windows.len(), 2);
        let w2 = snap2
            .windows
            .iter()
            .find(|w| w.id != w1_id.0)
            .expect("w2 summary");
        let w2_id = WindowId(w2.id);
        assert_eq!(w2.workspace_id, 1);

        verify_cross_output_clicks(&handle, &mut queue, &mut client, [w1_id, w2_id]);
        // Connect a trusted shell client and mount a panel pinned to DP-2 + an unpinned panel.
        let shell_stream = handle.connect_trusted_shell().expect("trusted shell");
        let shell_conn = Connection::from_socket(shell_stream).expect("shell conn");
        let mut shell_queue = shell_conn.new_event_queue::<TrustedShellClient>();
        let sqh = shell_queue.handle();
        let mut shell_client = TrustedShellClient::default();
        let _sreg = shell_conn.display().get_registry(&sqh, ());
        shell_queue
            .roundtrip(&mut shell_client)
            .expect("shell rt 1");
        shell_queue
            .roundtrip(&mut shell_client)
            .expect("shell rt 2");

        let _panels = mount_panels(&mut shell_client, &mut shell_queue, &sqh);
        verify_last_output_protection(&control_sock);
        reenable_and_remove(&handle, out2_id);
        queue.roundtrip(&mut client).expect("client post-remove rt");
        shell_queue
            .roundtrip(&mut shell_client)
            .expect("shell post-remove rt");

        verify_migration(&handle, &client, &shell_client);
        handle.stop().expect("stop headless");
    }

    #[test]
    fn headless_caps_outcome_strength_and_refuses_placeholder_pixel_evidence() {
        use crate::presentation::OutcomeStrengthRejection;
        use kylver_protocol::automation::{ErrorCode, OutcomeStrength};

        let display = smithay::reexports::wayland_server::Display::<KylverState>::new()
            .expect("create display");
        let config = CompositorConfig::default();
        let state =
            headless_state(&config, display.handle(), "headless-evidence-test").expect("state");

        assert!(state.headless_mode);
        assert_eq!(state.max_outcome_strength, Some(OutcomeStrength::Committed));
        assert_eq!(
            state.validate_outcome_strength(OutcomeStrength::Committed),
            Ok(())
        );
        for requested in [OutcomeStrength::Composited, OutcomeStrength::Presented] {
            assert_eq!(
                state.validate_outcome_strength(requested),
                Err(OutcomeStrengthRejection {
                    code: ErrorCode::Unsupported,
                    requested,
                    max_outcome_strength: OutcomeStrength::Committed,
                })
            );
        }
        for requested in [
            OutcomeStrength::Committed,
            OutcomeStrength::Composited,
            OutcomeStrength::Presented,
        ] {
            assert_eq!(
                state.validate_pixel_evidence(requested),
                Err(OutcomeStrengthRejection {
                    code: ErrorCode::Unsupported,
                    requested,
                    max_outcome_strength: OutcomeStrength::Committed,
                })
            );
        }
    }
}
