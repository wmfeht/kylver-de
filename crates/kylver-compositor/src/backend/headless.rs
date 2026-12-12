//! Headless Smithay Wayland server backend powered by `calloop`.
//!
//! Accepts real Wayland clients without requiring a GPU, DRM device, or host display server,
//! making it ideal for fast isolated CI and integration test harnesses.

use std::{
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::Child,
    sync::{Arc, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::Context;
use kylver_core::{KeyChord, WindowId, WindowPose};
use kylver_protocol::ipc::CompositorSnapshot;
use smithay::{
    backend::input::{ButtonState, KeyState, Keycode},
    reexports::{
        calloop::{
            EventLoop, Interest, Mode, PostAction, channel,
            generic::Generic,
            timer::{TimeoutAction, Timer},
        },
        wayland_server::{Display, ListeningSocket, Resource},
    },
    wayland::seat::WaylandFocus,
};
use tracing::{debug, info, warn};

use crate::{
    CompositorConfig, SdNotifyGuard, ShellOwnershipMode, ShellSupervisor,
    autostart::AutostartRunner,
    build_session_env,
    ipc::{IpcServer, resolve_control_socket_path},
    poll_shell_supervisor,
    session::SessionEnvSync,
    shell_protocol::{
        ExternalShellTrustConfig, classify_accepted_client, panel_layer_name, panel_role_name,
        spawn_trusted_shell_with_args,
    },
    signals::ShutdownSignalWatcher,
    spawn_initial_command,
    state::{ClientState, KylverState},
    write_ready_file,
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

enum HeadlessControl {
    KeyChord(KeyChord),
    KeyEvent(u32, KeyState),
    PointerMotion(f64, f64),
    PointerButton(u32, ButtonState),
    QuerySnapshot {
        reply: mpsc::Sender<CompositorSnapshot>,
    },
    QueryWindowPoses {
        reply: mpsc::Sender<Vec<HeadlessWindowPose>>,
    },
    QueryPointerTargetWindow {
        reply: mpsc::Sender<Option<WindowId>>,
    },
    InsertTrustedShell {
        stream: UnixStream,
        reply: mpsc::Sender<anyhow::Result<()>>,
    },
    SpawnTrustedShell {
        binary_hint: Option<PathBuf>,
        args: Vec<String>,
        reply: mpsc::Sender<anyhow::Result<Child>>,
    },
    QueryShellPanels {
        reply: mpsc::Sender<Vec<HeadlessPanelInfo>>,
    },
    QueryRuneSurfaces {
        reply: mpsc::Sender<Vec<HeadlessRuneSurfaceInfo>>,
    },
    QueryWindowCommittedSize {
        id: WindowId,
        reply: mpsc::Sender<Option<kylver_core::Size>>,
    },
    Stop,
}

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

impl HeadlessHandle {
    /// Returns the Wayland socket name (`WAYLAND_DISPLAY`) bound by this headless compositor.
    #[must_use]
    pub fn socket_name(&self) -> &str {
        &self.socket_name
    }

    /// Returns the filesystem path of the bound Wayland Unix socket.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Returns the filesystem path of the bound `kylverctl` control IPC socket, if enabled.
    #[must_use]
    pub fn control_socket_path(&self) -> Option<&Path> {
        self.control_socket_path.as_deref()
    }

    /// Connects a privileged `kylver-shell` Wayland client (`ClientState::is_trusted_shell = true`)
    /// directly via an in-memory Unix socket pair, returning the client end of the connection.
    ///
    /// # Errors
    /// Returns an error if creating the socket pair or registering the client fails.
    pub fn connect_trusted_shell(&self) -> anyhow::Result<UnixStream> {
        let (parent, child) =
            UnixStream::pair().context("failed to create UnixStream pair for trusted shell")?;
        let (reply_tx, reply_rx) = mpsc::channel();
        self.control_tx
            .send(HeadlessControl::InsertTrustedShell {
                stream: parent,
                reply: reply_tx,
            })
            .map_err(|_| anyhow::anyhow!("headless compositor control channel closed"))?;
        reply_rx
            .recv()
            .context("headless compositor exited before inserting trusted shell")??;
        Ok(child)
    }

    /// Spawns a real out-of-process `kylver-shell` process connected via
    /// [`crate::shell_protocol::spawn_trusted_shell_with_args`] (`WAYLAND_SOCKET`), returning the
    /// spawned [`Child`] handle for lifecycle and crash-recovery verification.
    ///
    /// # Errors
    /// Returns an error if the headless loop has exited or spawning/registering `kylver-shell`
    /// fails.
    pub fn spawn_trusted_shell(
        &self,
        binary_hint: Option<PathBuf>,
        args: Vec<String>,
    ) -> anyhow::Result<Child> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.control_tx
            .send(HeadlessControl::SpawnTrustedShell {
                binary_hint,
                args,
                reply: reply_tx,
            })
            .map_err(|_| anyhow::anyhow!("headless compositor control channel closed"))?;
        reply_rx
            .recv()
            .context("headless compositor exited before spawning trusted shell")?
    }

    /// Queries the current set of mounted `kylver-shell` panels, including `memfd` ring attachment
    /// status and acknowledged `frame_seq`.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn shell_panels(&self) -> anyhow::Result<Vec<HeadlessPanelInfo>> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.control_tx
            .send(HeadlessControl::QueryShellPanels { reply: reply_tx })
            .map_err(|_| anyhow::anyhow!("headless compositor control channel closed"))?;
        reply_rx
            .recv()
            .context("headless compositor exited before replying with shell panels")
    }

    /// Queries the current set of attached `kylver_rune_surface_v1` window surfaces, including
    /// `memfd` ring status, logical size, and acknowledged `frame_seq`.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn rune_surfaces(&self) -> anyhow::Result<Vec<HeadlessRuneSurfaceInfo>> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.control_tx
            .send(HeadlessControl::QueryRuneSurfaces { reply: reply_tx })
            .map_err(|_| anyhow::anyhow!("headless compositor control channel closed"))?;
        reply_rx
            .recv()
            .context("headless compositor exited before replying with rune surfaces")
    }

    /// Queries the committed logical [`kylver_core::Size`] recorded in `CoreState` for `id`.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn window_committed_size(&self, id: WindowId) -> anyhow::Result<Option<kylver_core::Size>> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.control_tx
            .send(HeadlessControl::QueryWindowCommittedSize {
                id,
                reply: reply_tx,
            })
            .map_err(|_| anyhow::anyhow!("headless compositor control channel closed"))?;
        reply_rx
            .recv()
            .context("headless compositor exited before replying with committed size")
    }

    /// Injects a [`KeyChord`] into the live headless compositor's Luau workflow keybind dispatcher.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn send_key_chord(&self, chord: KeyChord) -> anyhow::Result<()> {
        self.control_tx
            .send(HeadlessControl::KeyChord(chord))
            .map_err(|_| anyhow::anyhow!("headless compositor control channel closed"))
    }

    /// Injects a raw Linux `evdev` key press or release (e.g. `106` for `KEY_RIGHT`, `1` for
    /// `KEY_ESC`, `28` for `KEY_ENTER`) through the full XKB keyboard + overview interceptor path.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn send_key(&self, evdev_keycode: u32, pressed: bool) -> anyhow::Result<()> {
        let state = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        self.control_tx
            .send(HeadlessControl::KeyEvent(evdev_keycode, state))
            .map_err(|_| anyhow::anyhow!("headless compositor control channel closed"))
    }

    /// Queries the live [`CompositorSnapshot`] (active layout, overview state, window summaries).
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn compositor_snapshot(&self) -> anyhow::Result<CompositorSnapshot> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.control_tx
            .send(HeadlessControl::QuerySnapshot { reply: reply_tx })
            .map_err(|_| anyhow::anyhow!("headless compositor control channel closed"))?;
        reply_rx
            .recv()
            .context("headless compositor exited before replying with snapshot")
    }

    /// Queries desired and spring-reconciled visual [`WindowPose`]s for all active-workspace
    /// windows.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn window_poses(&self) -> anyhow::Result<Vec<HeadlessWindowPose>> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.control_tx
            .send(HeadlessControl::QueryWindowPoses { reply: reply_tx })
            .map_err(|_| anyhow::anyhow!("headless compositor control channel closed"))?;
        reply_rx
            .recv()
            .context("headless compositor exited before replying with window poses")
    }

    /// Returns the [`WindowId`] of the managed window currently returned by
    /// `KylverState::surface_under_pointer()` at the current pointer position, if any.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn pointer_target_window(&self) -> anyhow::Result<Option<WindowId>> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.control_tx
            .send(HeadlessControl::QueryPointerTargetWindow { reply: reply_tx })
            .map_err(|_| anyhow::anyhow!("headless compositor control channel closed"))?;
        reply_rx
            .recv()
            .context("headless compositor exited before replying with pointer target")
    }

    /// Moves the headless compositor pointer to logical `(x, y)` coordinates.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn send_pointer_motion(&self, x: f64, y: f64) -> anyhow::Result<()> {
        self.control_tx
            .send(HeadlessControl::PointerMotion(x, y))
            .map_err(|_| anyhow::anyhow!("headless compositor control channel closed"))
    }

    /// Sends a pointer button press or release (`button`: Linux input code, e.g. `0x110` for
    /// `BTN_LEFT`) to the headless compositor.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn send_pointer_button(&self, button: u32, pressed: bool) -> anyhow::Result<()> {
        let state = if pressed {
            ButtonState::Pressed
        } else {
            ButtonState::Released
        };
        self.control_tx
            .send(HeadlessControl::PointerButton(button, state))
            .map_err(|_| anyhow::anyhow!("headless compositor control channel closed"))
    }

    /// Signals the headless compositor loop to stop and waits for its thread to finish.
    ///
    /// # Errors
    /// Returns any error produced by the compositor event loop or thread join failure.
    pub fn stop(mut self) -> anyhow::Result<()> {
        let _ = self.control_tx.send(HeadlessControl::Stop);
        if let Some(handle) = self.join.take() {
            handle
                .join()
                .map_err(|_| anyhow::anyhow!("headless compositor thread panicked"))??;
        }
        Ok(())
    }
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
    let (ready_tx, ready_rx) = mpsc::channel::<anyhow::Result<HeadlessReadyInfo>>();
    let (control_tx, control_rx) = channel::channel::<HeadlessControl>();

    let join = thread::Builder::new()
        .name("kylver-headless".to_owned())
        .spawn(move || run_loop(config, Some(ready_tx), Some(control_rx)))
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
    run_loop(config, None, None)
}

struct LoopData {
    display: Display<KylverState>,
    state: KylverState,
    ipc: Option<IpcServer>,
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
) -> anyhow::Result<()> {
    let is_foreground_cli = ready_tx.is_none();
    let setup = || -> anyhow::Result<HeadlessSetup> {
        let event_loop: EventLoop<'static, LoopData> =
            EventLoop::try_new().context("failed to create calloop event loop")?;
        let mut display: Display<KylverState> =
            Display::new().context("failed to create Wayland display")?;
        let display_handle = display.handle();

        let signal_watcher = if is_foreground_cli {
            let watcher = Arc::new(
                ShutdownSignalWatcher::new()
                    .context("failed to register POSIX shutdown signal watcher")?,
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
                .map_err(|err| {
                    anyhow::anyhow!("failed to register shutdown signal source: {err}")
                })?;
            Some(watcher)
        } else {
            None
        };

        let (socket, socket_name, socket_path) = bind_socket(config.socket_name.as_deref())?;
        let theme_store = match config.user_theme_path.clone() {
            Some(path) => kylver_tokens::ThemeStore::load_from_paths(None, Some(path)),
            None => kylver_tokens::ThemeStore::load_default(),
        };
        let mut state = KylverState::new_with_config_paths(
            display_handle,
            socket_name.clone(),
            config.initial_size,
            false,
            config.layouts_dir.as_deref(),
            config.workflows_dir.as_deref(),
            config.active_layout.as_deref(),
            theme_store,
            config.keybinds_path.clone(),
            config.settings_socket_path.clone(),
        )?;
        state.headless_mode = true;

        let control_socket_target = if let Some(explicit) = config.control_socket.as_deref() {
            Some(explicit.to_path_buf())
        } else if is_foreground_cli {
            Some(resolve_control_socket_path(None, &socket_name))
        } else {
            None
        };

        let ipc = match control_socket_target {
            Some(path) => Some(IpcServer::bind(path)?),
            None => None,
        };
        let control_socket_path = ipc.as_ref().map(|srv| srv.socket_path().to_path_buf());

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

        if let Some(ref srv) = ipc {
            let poll_fd = srv.poll_fd()?;
            event_loop
                .handle()
                .insert_source(
                    Generic::new(poll_fd, Interest::READ, Mode::Level),
                    |_, _, _data: &mut LoopData| Ok(PostAction::Continue),
                )
                .map_err(|err| anyhow::anyhow!("failed to register IPC poll fd: {err}"))?;
        }

        event_loop
            .handle()
            .insert_source(
                Timer::from_duration(Duration::from_millis(8)),
                |_, _, data: &mut LoopData| {
                    data.state.poll_plugin_reloads();
                    let _ = data.state.tick_animations();
                    data.state.send_frame_callbacks();
                    TimeoutAction::ToDuration(Duration::from_millis(16))
                },
            )
            .map_err(|err| anyhow::anyhow!("failed to register frame timer: {err}"))?;

        if let Some(rx) = control_rx {
            event_loop
                .handle()
                .insert_source(rx, |event, _, data: &mut LoopData| match event {
                    channel::Event::Msg(HeadlessControl::KeyChord(chord)) => {
                        let _ = data.state.trigger_key_chord(&chord);
                    }
                    channel::Event::Msg(HeadlessControl::KeyEvent(evdev_code, key_state)) => {
                        let time_ms = u32::try_from(data.state.start_time.elapsed().as_millis())
                            .unwrap_or(u32::MAX);
                        data.state.handle_key_event(
                            Keycode::new(evdev_code.saturating_add(8)),
                            key_state,
                            time_ms,
                        );
                    }
                    channel::Event::Msg(HeadlessControl::QuerySnapshot { reply }) => {
                        let _ = reply.send(data.state.compositor_snapshot());
                    }
                    channel::Event::Msg(HeadlessControl::QueryWindowPoses { reply }) => {
                        let poses = data
                            .state
                            .core
                            .windows_back_to_front()
                            .into_iter()
                            .map(|w| HeadlessWindowPose {
                                id: w.id,
                                desired: w.desired_pose.clone(),
                                visual: data
                                    .state
                                    .visual_pose(w.id)
                                    .unwrap_or_else(|| w.desired_pose.clone()),
                            })
                            .collect();
                        let _ = reply.send(poses);
                    }
                    channel::Event::Msg(HeadlessControl::QueryPointerTargetWindow { reply }) => {
                        let target = data
                            .state
                            .surface_under_pointer()
                            .and_then(|(focus, _)| {
                                focus.wl_surface().map(std::borrow::Cow::into_owned)
                            })
                            .and_then(|wl| data.state.surface_to_window.get(&wl.id()).copied());
                        let _ = reply.send(target);
                    }
                    channel::Event::Msg(HeadlessControl::PointerMotion(x, y)) => {
                        let time_ms = u32::try_from(data.state.start_time.elapsed().as_millis())
                            .unwrap_or(u32::MAX);
                        data.state.apply_pointer_motion((x, y).into(), time_ms);
                    }
                    channel::Event::Msg(HeadlessControl::PointerButton(button, state)) => {
                        let time_ms = u32::try_from(data.state.start_time.elapsed().as_millis())
                            .unwrap_or(u32::MAX);
                        data.state.apply_pointer_button(button, state, time_ms);
                    }
                    channel::Event::Msg(HeadlessControl::InsertTrustedShell { stream, reply }) => {
                        let res = data
                            .display
                            .handle()
                            .insert_client(stream, Arc::new(ClientState::trusted_shell()))
                            .map(|_| ())
                            .map_err(|err| {
                                anyhow::anyhow!("failed to insert trusted shell client: {err}")
                            });
                        let _ = reply.send(res);
                    }
                    channel::Event::Msg(HeadlessControl::SpawnTrustedShell {
                        binary_hint,
                        args,
                        reply,
                    }) => {
                        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
                        let res = spawn_trusted_shell_with_args(
                            &data.display.handle(),
                            binary_hint.as_deref(),
                            &arg_refs,
                            &data.state.socket_name,
                            &[],
                        )
                        .map(|(_client, child)| child);
                        let _ = reply.send(res);
                    }
                    channel::Event::Msg(HeadlessControl::QueryShellPanels { reply }) => {
                        let panels = data
                            .state
                            .shell
                            .panels()
                            .map(|panel| HeadlessPanelInfo {
                                panel_id: panel.panel_key.clone(),
                                role: panel_role_name(panel.role).to_owned(),
                                layer: panel_layer_name(panel.layer).to_owned(),
                                visible: panel.visible,
                                width: panel.geometry.width,
                                height: panel.geometry.height,
                                has_ring: panel.ring_layout.is_some(),
                                last_frame_seq: panel.last_frame_seq,
                            })
                            .collect();
                        let _ = reply.send(panels);
                    }
                    channel::Event::Msg(HeadlessControl::QueryRuneSurfaces { reply }) => {
                        let surfaces = data
                            .state
                            .rune_surfaces
                            .surfaces()
                            .map(|record| HeadlessRuneSurfaceInfo {
                                logical_width: record.logical_width,
                                logical_height: record.logical_height,
                                has_ring: record.ring_layout.is_some(),
                                last_frame_seq: record.last_frame_seq,
                                wants_next_frame: record.wants_next_frame,
                            })
                            .collect();
                        let _ = reply.send(surfaces);
                    }
                    channel::Event::Msg(HeadlessControl::QueryWindowCommittedSize {
                        id,
                        reply,
                    }) => {
                        let size = data.state.core.window(id).map(|w| w.committed_size);
                        let _ = reply.send(size);
                    }
                    channel::Event::Msg(HeadlessControl::Stop) | channel::Event::Closed => {
                        data.state.should_quit = true;
                    }
                })
                .map_err(|err| anyhow::anyhow!("failed to register control channel: {err}"))?;
        }

        let session_env = build_session_env(
            &socket_name,
            control_socket_path.as_deref(),
            config.enable_keyring,
        );
        let session_env_pairs = session_env.as_pairs();
        let session_env_sync = SessionEnvSync::new();
        let session_env_published = if !state.headless_mode {
            let report = session_env_sync.publish_startup(&session_env);
            debug!(
                systemd_updated = report.systemd_updated,
                dbus_updated = report.dbus_updated,
                "published compositor startup session environment"
            );
            report.systemd_updated
        } else {
            false
        };

        let mut shell_supervisor =
            ShellSupervisor::with_defaults(config.shell_ownership, config.shell_binary.clone());
        state.sync_shell_supervisor_telemetry(
            shell_supervisor.mode(),
            shell_supervisor.status(),
            shell_supervisor.restart_count(),
        );

        if let Some(path) = config.ready_file.as_deref() {
            write_ready_file(path, &socket_name)?;
        }

        let sd_notify = is_foreground_cli.then(|| {
            SdNotifyGuard::notify_ready(&format!(
                "kylver headless compositor listening on {socket_name}"
            ))
        });

        shell_supervisor.start_initial(
            &display.handle(),
            &socket_name,
            &session_env_pairs,
            Instant::now(),
        );
        state.sync_shell_supervisor_telemetry(
            shell_supervisor.mode(),
            shell_supervisor.status(),
            shell_supervisor.restart_count(),
        );

        spawn_initial_command(&config.spawn_command, &session_env);

        if config.enable_autostart && !state.headless_mode {
            let systemd_autostart_active = session_env_sync.is_systemd_autostart_active();
            let report = AutostartRunner::launch_if_not_systemd_managed(
                &session_env,
                systemd_autostart_active,
            );
            debug!(
                skipped_systemd = report.skipped_systemd,
                launched = report.launched_immediate.len(),
                delayed = report.scheduled_delayed.len(),
                failed = report.failed.len(),
                "completed XDG autostart evaluation"
            );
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
            },
            ready_info,
            signal_watcher,
            shell_supervisor,
            session_env_pairs,
            session_env_sync,
            session_env_published,
            sd_notify,
        })
    };

    let HeadlessSetup {
        mut event_loop,
        mut data,
        ready_info: ready,
        signal_watcher,
        mut shell_supervisor,
        session_env_pairs,
        session_env_sync,
        session_env_published,
        sd_notify,
    } = match setup() {
        Ok(res) => {
            if let Some(tx) = ready_tx {
                let _ = tx.send(Ok(HeadlessReadyInfo {
                    socket_name: res.ready_info.socket_name.clone(),
                    socket_path: res.ready_info.socket_path.clone(),
                    control_socket_path: res.ready_info.control_socket_path.clone(),
                }));
            }
            res
        }
        Err(err) => {
            if let Some(tx) = ready_tx {
                let _ = tx.send(Err(anyhow::anyhow!("{err:#}")));
            }
            return Err(err);
        }
    };

    info!(
        wayland_display = %ready.socket_name,
        path = %ready.socket_path.display(),
        control_socket = ?ready.control_socket_path,
        shell_ownership = shell_supervisor.mode().as_str(),
        "kylver headless compositor listening"
    );

    if let Some(sig) = signal_watcher.as_ref().and_then(|w| w.drain_signal()) {
        info!(
            signal = %sig,
            "received shutdown signal during startup; stopping headless compositor"
        );
        data.state.should_quit = true;
    }

    let notify_systemd = sd_notify.is_some();
    let loop_result: anyhow::Result<()> = (|| {
        while !data.state.should_quit {
            let mut wait_timeout = Duration::from_millis(4);
            if let Some(shell_wait) = shell_supervisor.next_wakeup(Instant::now()) {
                wait_timeout = wait_timeout.min(shell_wait);
            }

            event_loop
                .dispatch(Some(wait_timeout), &mut data)
                .context("calloop dispatch error")?;
            if data.state.should_quit {
                break;
            }
            data.display
                .dispatch_clients(&mut data.state)
                .context("Wayland client dispatch failed")?;
            data.state.ack_headless_shell_frames();
            data.state.capture.process_headless_captures();
            let _ = data.state.poll_capture_completions();
            if let Some(ref mut srv) = data.ipc {
                let _ = srv.poll(&mut data.state);
            }
            let _ = poll_shell_supervisor(
                &mut shell_supervisor,
                &data.display.handle(),
                &mut data.state,
                &ready.socket_name,
                &session_env_pairs,
                notify_systemd,
            );
            data.display
                .flush_clients()
                .context("Wayland client flush failed")?;
        }
        Ok(())
    })();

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
    loop_result
}
