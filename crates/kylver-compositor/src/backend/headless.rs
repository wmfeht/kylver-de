//! Headless Smithay Wayland server backend powered by `calloop`.
//!
//! Accepts real Wayland clients without requiring a GPU, DRM device, or host display server,
//! making it ideal for fast isolated CI and integration test harnesses.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::Context;
use kylver_core::KeyChord;
use smithay::{
    backend::input::ButtonState,
    reexports::{
        calloop::{
            EventLoop, Interest, Mode, PostAction, channel,
            generic::Generic,
            timer::{TimeoutAction, Timer},
        },
        wayland_server::{Display, ListeningSocket},
    },
};
use tracing::{info, warn};

use crate::{
    CompositorConfig,
    state::{ClientState, KylverState},
    write_ready_file,
};

enum HeadlessControl {
    KeyChord(KeyChord),
    PointerMotion(f64, f64),
    PointerButton(u32, ButtonState),
    Stop,
}

/// Running headless compositor instance managed by a background thread (primarily for tests).
pub struct HeadlessHandle {
    socket_name: String,
    socket_path: PathBuf,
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

    /// Injects a [`KeyChord`] into the live headless compositor's Luau workflow keybind dispatcher.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn send_key_chord(&self, chord: KeyChord) -> anyhow::Result<()> {
        self.control_tx
            .send(HeadlessControl::KeyChord(chord))
            .map_err(|_| anyhow::anyhow!("headless compositor control channel closed"))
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
    let (ready_tx, ready_rx) = mpsc::channel::<anyhow::Result<(String, PathBuf)>>();
    let (control_tx, control_rx) = channel::channel::<HeadlessControl>();

    let join = thread::Builder::new()
        .name("kylver-headless".to_owned())
        .spawn(move || run_loop(config, Some(ready_tx), Some(control_rx)))
        .context("failed to spawn headless compositor thread")?;

    let (socket_name, socket_path) = ready_rx
        .recv()
        .context("headless compositor exited before signaling readiness")??;

    Ok(HeadlessHandle {
        socket_name,
        socket_path,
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

fn run_loop(
    config: CompositorConfig,
    ready_tx: Option<mpsc::Sender<anyhow::Result<(String, PathBuf)>>>,
    control_rx: Option<channel::Channel<HeadlessControl>>,
) -> anyhow::Result<()> {
    let setup = || -> anyhow::Result<(EventLoop<'static, LoopData>, LoopData, String, PathBuf)> {
        let event_loop: EventLoop<'static, LoopData> =
            EventLoop::try_new().context("failed to create calloop event loop")?;
        let display: Display<KylverState> =
            Display::new().context("failed to create Wayland display")?;
        let display_handle = display.handle();

        let (socket, socket_name, socket_path) = bind_socket(config.socket_name.as_deref())?;
        let state = KylverState::new(
            display_handle,
            socket_name.clone(),
            config.initial_size,
            false,
            config.layouts_dir.as_deref(),
            config.workflows_dir.as_deref(),
            config.active_layout.as_deref(),
        )?;

        event_loop
            .handle()
            .insert_source(
                Generic::new(socket, Interest::READ, Mode::Level),
                |_, listener, data: &mut LoopData| {
                    while let Some(client_stream) = listener.accept()? {
                        if let Err(err) = data
                            .display
                            .handle()
                            .insert_client(client_stream, Arc::new(ClientState::default()))
                        {
                            warn!(error = %err, "failed to insert Wayland client");
                        }
                    }
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|err| anyhow::anyhow!("failed to register socket source: {err}"))?;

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
                    channel::Event::Msg(HeadlessControl::Stop) | channel::Event::Closed => {
                        data.state.should_quit = true;
                    }
                })
                .map_err(|err| anyhow::anyhow!("failed to register control channel: {err}"))?;
        }

        if let Some(path) = config.ready_file.as_deref() {
            write_ready_file(path, &socket_name)?;
        }

        Ok((
            event_loop,
            LoopData { display, state },
            socket_name,
            socket_path,
        ))
    };

    let (mut event_loop, mut data, socket_name, socket_path) = match setup() {
        Ok(res) => {
            if let Some(tx) = ready_tx {
                let _ = tx.send(Ok((res.2.clone(), res.3.clone())));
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

    info!(wayland_display = %socket_name, path = %socket_path.display(), "kylver headless compositor listening");
    crate::spawn_initial_command(&config.spawn_command, &socket_name);

    while !data.state.should_quit {
        event_loop
            .dispatch(Some(Duration::from_millis(4)), &mut data)
            .context("calloop dispatch error")?;
        data.display
            .dispatch_clients(&mut data.state)
            .context("Wayland client dispatch failed")?;
        data.display
            .flush_clients()
            .context("Wayland client flush failed")?;
    }

    info!(wayland_display = %socket_name, "kylver headless compositor stopped");
    Ok(())
}
