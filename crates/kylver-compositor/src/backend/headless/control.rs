// SPDX-License-Identifier: MIT

//! Requests from the headless handle and their compositor-thread handlers.

use std::{
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::Child,
    sync::{Arc, mpsc},
};

use anyhow::Context;
use kylver_core::{KeyChord, OutputId, WindowId};
use kylver_protocol::automation::command::Modifier;
use kylver_protocol::ipc::{CompositorSnapshot, OutputSummary};
use smithay::{
    backend::input::{Axis, AxisSource, ButtonState, KeyState, Keycode},
    input::pointer::AxisFrame,
    reexports::wayland_server::Resource,
    wayland::seat::WaylandFocus,
};

use super::{
    HeadlessHandle, HeadlessPanelInfo, HeadlessRuneSurfaceInfo, HeadlessWindowPose, LoopData,
};
use crate::{
    shell_protocol::{panel_layer_name, panel_role_name, spawn_trusted_shell_with_args},
    state::ClientState,
};

mod click;
mod relocate;
mod sequence;
mod target;

pub use relocate::Relocation;
pub use sequence::{
    InputRoute, KeyStepAction, SequenceHook, SequenceOutcome, SequenceRequest, SequenceStatus,
    SequenceStep,
};

#[derive(Debug, PartialEq, Eq)]
pub enum WindowSample {
    Pending,
    Frame(u64),
}

pub enum RecordingFrame {
    Unbound,
    Blocked,
    Pixels(image::RgbaImage),
}

pub(super) enum HeadlessControl {
    KeyChord(KeyChord),
    KeyEvent(u32, KeyState),
    WindowPointer {
        window: WindowId,
        revision: u64,
        dry_run: bool,
        frame_id: u64,
        gesture: click::Gesture,
        reply: mpsc::Sender<Option<bool>>,
    },
    TargetKeys {
        window: WindowId,
        revision: u64,
        dry_run: bool,
        keys: Vec<(u32, Option<Modifier>)>,
        reply: mpsc::Sender<bool>,
    },
    Relocate {
        window: WindowId,
        revision: u64,
        destination: Relocation,
        dry_run: bool,
        reply: mpsc::Sender<bool>,
    },
    Advance {
        ms: u64,
        reply: mpsc::Sender<Option<u64>>,
    },
    ApplicationSlot {
        window: WindowId,
        parent: Option<WindowId>,
        reply: mpsc::Sender<Option<u8>>,
    },
    Sample {
        window: WindowId,
        reply: mpsc::Sender<Option<WindowSample>>,
    },
    CaptureWindow {
        window: WindowId,
        revision: u64,
        reply: mpsc::Sender<Option<(u64, image::RgbaImage)>>,
    },
    Record {
        roots: Vec<u64>,
        reply: mpsc::Sender<RecordingFrame>,
    },
    PointerMotion(f64, f64),
    PointerButton(u32, ButtonState),
    PointerAxis(f64, f64),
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
    AddVirtualOutput {
        info: OutputSummary,
        reply: mpsc::Sender<OutputId>,
    },
    RemoveVirtualOutput {
        id: OutputId,
        reply: mpsc::Sender<bool>,
    },
    ReconfigureOutput {
        id: OutputId,
        info: OutputSummary,
        reply: mpsc::Sender<anyhow::Result<OutputSummary>>,
    },
    Sequence {
        request: SequenceRequest,
        reply: mpsc::Sender<SequenceOutcome>,
    },
    SetWindowModal {
        dialog: WindowId,
        parent: WindowId,
        reply: mpsc::Sender<bool>,
    },
    SetSessionLocked {
        locked: bool,
        reply: mpsc::Sender<bool>,
    },
    Stop,
}

impl HeadlessHandle {
    fn send_control(&self, message: HeadlessControl) -> anyhow::Result<()> {
        self.control_tx
            .send(message)
            .map_err(|_| anyhow::anyhow!("headless compositor control channel closed"))
    }

    fn request<T>(
        &self,
        message: impl FnOnce(mpsc::Sender<T>) -> HeadlessControl,
        context: &'static str,
    ) -> anyhow::Result<T> {
        let (reply, rx) = mpsc::channel();
        self.send_control(message(reply))?;
        rx.recv().context(context)
    }

    pub fn advance_animations(&self, ms: u64) -> anyhow::Result<Option<u64>> {
        self.request(
            |reply| HeadlessControl::Advance { ms, reply },
            "headless compositor exited during animation step",
        )
    }

    pub fn sample_window(&self, window: WindowId) -> anyhow::Result<Option<u64>> {
        Ok(match self.poll_window_frame(window)? {
            Some(WindowSample::Frame(id)) => Some(id),
            _ => None,
        })
    }

    pub fn poll_window_frame(&self, window: WindowId) -> anyhow::Result<Option<WindowSample>> {
        self.request(
            |reply| HeadlessControl::Sample { window, reply },
            "headless compositor exited during surface sample",
        )
    }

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
        self.request(
            |reply| HeadlessControl::InsertTrustedShell {
                stream: parent,
                reply,
            },
            "headless compositor exited before inserting trusted shell",
        )??;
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
        self.request(
            |reply| HeadlessControl::SpawnTrustedShell {
                binary_hint,
                args,
                reply,
            },
            "headless compositor exited before spawning trusted shell",
        )?
    }

    /// Queries the current set of mounted `kylver-shell` panels, including `memfd` ring attachment
    /// status and acknowledged `frame_seq`.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn shell_panels(&self) -> anyhow::Result<Vec<HeadlessPanelInfo>> {
        self.request(
            |reply| HeadlessControl::QueryShellPanels { reply },
            "headless compositor exited before replying with shell panels",
        )
    }

    /// Queries the current set of attached `kylver_rune_surface_v1` window surfaces, including
    /// `memfd` ring status, logical size, and acknowledged `frame_seq`.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn rune_surfaces(&self) -> anyhow::Result<Vec<HeadlessRuneSurfaceInfo>> {
        self.request(
            |reply| HeadlessControl::QueryRuneSurfaces { reply },
            "headless compositor exited before replying with rune surfaces",
        )
    }

    /// Queries the committed logical [`kylver_core::Size`] recorded in `CoreState` for `id`.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn window_committed_size(&self, id: WindowId) -> anyhow::Result<Option<kylver_core::Size>> {
        self.request(
            |reply| HeadlessControl::QueryWindowCommittedSize { id, reply },
            "headless compositor exited before replying with committed size",
        )
    }

    /// Injects a [`KeyChord`] into the live headless compositor's Luau workflow keybind dispatcher.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn send_key_chord(&self, chord: KeyChord) -> anyhow::Result<()> {
        self.send_control(HeadlessControl::KeyChord(chord))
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
        self.send_control(HeadlessControl::KeyEvent(evdev_keycode, state))
    }

    /// Queries the live [`CompositorSnapshot`] (active layout, overview state, window summaries).
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn compositor_snapshot(&self) -> anyhow::Result<CompositorSnapshot> {
        self.request(
            |reply| HeadlessControl::QuerySnapshot { reply },
            "headless compositor exited before replying with snapshot",
        )
    }

    /// Queries desired and spring-reconciled visual [`kylver_core::WindowPose`]s for all active-workspace
    /// windows.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn window_poses(&self) -> anyhow::Result<Vec<HeadlessWindowPose>> {
        self.request(
            |reply| HeadlessControl::QueryWindowPoses { reply },
            "headless compositor exited before replying with window poses",
        )
    }

    /// Returns the [`WindowId`] of the managed window currently returned by
    /// `KylverState::surface_under_pointer()` at the current pointer position, if any.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn pointer_target_window(&self) -> anyhow::Result<Option<WindowId>> {
        self.request(
            |reply| HeadlessControl::QueryPointerTargetWindow { reply },
            "headless compositor exited before replying with pointer target",
        )
    }

    /// Moves the headless compositor pointer to logical `(x, y)` coordinates.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn send_pointer_motion(&self, x: f64, y: f64) -> anyhow::Result<()> {
        self.send_control(HeadlessControl::PointerMotion(x, y))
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
        self.send_control(HeadlessControl::PointerButton(button, state))
    }

    /// Sends a pointer scroll axis frame (`horizontal`, `vertical`) to the currently focused
    /// pointer surface in the headless compositor.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn send_pointer_axis(&self, horizontal: f64, vertical: f64) -> anyhow::Result<()> {
        self.send_control(HeadlessControl::PointerAxis(horizontal, vertical))
    }

    /// Adds a virtual display output to the running headless compositor, publishing a new
    /// `wl_output` global and updating [`crate::output_registry::OutputRegistry`] and
    /// `kylver-core` identically to DRM hotplug.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn add_virtual_output(&self, info: OutputSummary) -> anyhow::Result<OutputId> {
        self.request(
            |reply| HeadlessControl::AddVirtualOutput { info, reply },
            "headless compositor exited before adding virtual output",
        )
    }

    /// Removes virtual output `id` from the running headless compositor, tearing down its
    /// `wl_output` global, migrating workspaces/windows, closing pinned shell panels, and
    /// re-anchoring unpinned panels onto the newly focused output.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has already exited.
    pub fn remove_virtual_output(&self, id: OutputId) -> anyhow::Result<bool> {
        self.request(
            |reply| HeadlessControl::RemoveVirtualOutput { id, reply },
            "headless compositor exited before removing virtual output",
        )
    }

    /// Reconfigures an existing virtual output `id` (mode, fractional scale, position, rotation,
    /// mirroring, or enabled state) in the running headless compositor.
    ///
    /// # Errors
    /// Returns an error if the headless compositor loop has exited or validation fails.
    pub fn reconfigure_output(
        &self,
        id: OutputId,
        info: OutputSummary,
    ) -> anyhow::Result<OutputSummary> {
        self.request(
            |reply| HeadlessControl::ReconfigureOutput { id, info, reply },
            "headless compositor exited before reconfiguring virtual output",
        )?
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

impl LoopData {
    pub(super) fn handle_control(&mut self, message: HeadlessControl) {
        match message {
            HeadlessControl::KeyChord(chord) => {
                let _ = self.state.trigger_key_chord(&chord);
            }
            HeadlessControl::KeyEvent(evdev_code, key_state) => {
                self.key_event(evdev_code, key_state);
            }
            HeadlessControl::PointerMotion(x, y) => {
                let time_ms = self.input_time_ms();
                self.state.apply_pointer_motion((x, y).into(), time_ms);
            }
            HeadlessControl::PointerButton(button, state) => {
                let time_ms = self.input_time_ms();
                self.state.apply_pointer_button(button, state, time_ms);
            }
            HeadlessControl::PointerAxis(horizontal, vertical) => {
                self.pointer_axis(horizontal, vertical);
            }
            HeadlessControl::Sequence { request, reply } => {
                let _ = reply.send(self.run_sequence(request));
            }
            HeadlessControl::SetWindowModal {
                dialog,
                parent,
                reply,
            } => {
                let _ = reply.send(self.set_window_modal(dialog, parent));
            }
            HeadlessControl::SetSessionLocked { locked, reply } => {
                let _ = reply.send(self.set_session_locked(locked));
            }
            HeadlessControl::Stop => {
                self.state.should_quit = true;
            }
            other => self.handle_query_or_target_control(other),
        }
    }

    fn handle_query_or_target_control(&mut self, message: HeadlessControl) {
        match message {
            HeadlessControl::WindowPointer {
                window,
                revision,
                dry_run,
                frame_id,
                gesture,
                reply,
            } => {
                let _ =
                    reply.send(self.window_pointer(window, revision, dry_run, frame_id, gesture));
            }
            HeadlessControl::TargetKeys {
                window,
                revision,
                dry_run,
                keys,
                reply,
            } => {
                let _ = reply.send(self.target_keys(window, revision, dry_run, &keys));
            }
            HeadlessControl::Relocate {
                window,
                revision,
                destination,
                dry_run,
                reply,
            } => {
                let _ = reply.send(self.relocate_window(window, revision, destination, dry_run));
            }
            HeadlessControl::Advance { ms, reply } => {
                let _ = reply.send(self.advance_animations(ms));
            }
            HeadlessControl::ApplicationSlot {
                window,
                parent,
                reply,
            } => {
                let _ = reply.send(self.application_slot(window, parent));
            }
            HeadlessControl::Sample { window, reply } => {
                let _ = reply.send(self.sample_window(window));
            }
            HeadlessControl::CaptureWindow {
                window,
                revision,
                reply,
            } => {
                let _ = reply.send(
                    self.capture_window(window, revision)
                        .map(|(frame, pixels)| (frame.id, pixels)),
                );
            }
            HeadlessControl::Record { roots, reply } => {
                let _ = reply.send(self.recording_frame(&roots));
            }
            other => self.handle_output_or_shell_control(other),
        }
    }

    fn handle_output_or_shell_control(&mut self, message: HeadlessControl) {
        match message {
            HeadlessControl::QuerySnapshot { reply } => {
                let _ = reply.send(self.state.compositor_snapshot());
            }
            HeadlessControl::QueryWindowPoses { reply } => {
                let _ = reply.send(self.window_poses());
            }
            HeadlessControl::QueryPointerTargetWindow { reply } => {
                let _ = reply.send(self.pointer_target());
            }
            HeadlessControl::InsertTrustedShell { stream, reply } => {
                let _ = reply.send(self.insert_shell(stream));
            }
            HeadlessControl::SpawnTrustedShell {
                binary_hint,
                args,
                reply,
            } => {
                let _ = reply.send(self.spawn_shell(binary_hint.as_deref(), &args));
            }
            HeadlessControl::QueryShellPanels { reply } => {
                let _ = reply.send(self.shell_panels());
            }
            HeadlessControl::QueryRuneSurfaces { reply } => {
                let _ = reply.send(self.rune_surfaces());
            }
            HeadlessControl::QueryWindowCommittedSize { id, reply } => {
                let size = self.state.core.window(id).map(|w| w.committed_size);
                let _ = reply.send(size);
            }
            HeadlessControl::AddVirtualOutput { info, reply } => {
                let id = self.state.add_output(info);
                let _ = reply.send(id);
            }
            HeadlessControl::RemoveVirtualOutput { id, reply } => {
                let removed = self.state.remove_output(id).is_some();
                let _ = reply.send(removed);
            }
            HeadlessControl::ReconfigureOutput { id, info, reply } => {
                let res = self
                    .state
                    .reconfigure_output(id, info)
                    .map_err(|err| anyhow::anyhow!(err));
                let _ = reply.send(res);
            }
            _ => unreachable!("handled by handle_control"),
        }
    }

    fn advance_animations(&mut self, mut ms: u64) -> Option<u64> {
        use std::time::Duration;
        if ms > kylver_protocol::automation::Limits::default().max_wait_ms {
            return None;
        }
        let total = self.virtual_ms?.checked_add(ms)?;
        self.state
            .last_tick
            .checked_add(Duration::from_millis(ms))?;
        while ms > 0 {
            let dt = ms.min(16);
            self.state
                .tick_animations_at(self.state.last_tick + Duration::from_millis(dt));
            ms -= dt;
        }
        self.virtual_ms = Some(total);
        self.virtual_ms
    }

    fn input_time_ms(&self) -> u32 {
        u32::try_from(self.state.start_time.elapsed().as_millis()).unwrap_or(u32::MAX)
    }

    fn window_poses(&self) -> Vec<HeadlessWindowPose> {
        self.state
            .core
            .windows_back_to_front()
            .into_iter()
            .map(|w| HeadlessWindowPose {
                id: w.id,
                desired: w.desired_pose.clone(),
                visual: self
                    .state
                    .visual_pose(w.id)
                    .unwrap_or_else(|| w.desired_pose.clone()),
            })
            .collect()
    }

    fn pointer_target(&self) -> Option<WindowId> {
        self.state
            .surface_under_pointer()
            .and_then(|(focus, _)| focus.wl_surface().map(std::borrow::Cow::into_owned))
            .and_then(|wl| self.state.surface_to_window.get(&wl.id()).copied())
    }

    fn shell_panels(&self) -> Vec<HeadlessPanelInfo> {
        self.state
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
            .collect()
    }

    fn rune_surfaces(&self) -> Vec<HeadlessRuneSurfaceInfo> {
        self.state
            .rune_surfaces
            .surfaces()
            .map(|record| HeadlessRuneSurfaceInfo {
                logical_width: record.logical_width,
                logical_height: record.logical_height,
                has_ring: record.ring_layout.is_some(),
                last_frame_seq: record.last_frame_seq,
                wants_next_frame: record.wants_next_frame,
            })
            .collect()
    }

    fn pointer_axis(&mut self, horizontal: f64, vertical: f64) {
        let time_ms = self.input_time_ms();
        let mut frame = AxisFrame::new(time_ms).source(AxisSource::Wheel);
        if horizontal != 0.0 {
            frame = frame.value(Axis::Horizontal, horizontal);
        }
        if vertical != 0.0 {
            frame = frame.value(Axis::Vertical, vertical);
        }
        let pointer = self.state.pointer.clone();
        pointer.axis(&mut self.state, frame);
        pointer.frame(&mut self.state);
    }

    fn key_event(&mut self, evdev_code: u32, key_state: KeyState) {
        let time_ms = self.input_time_ms();
        self.state.handle_key_event(
            Keycode::new(evdev_code.saturating_add(8)),
            key_state,
            time_ms,
        );
    }

    fn spawn_shell(&self, binary_hint: Option<&Path>, args: &[String]) -> anyhow::Result<Child> {
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        spawn_trusted_shell_with_args(
            &self.display.handle(),
            binary_hint,
            &arg_refs,
            &self.state.socket_name,
            &[],
        )
        .map(|(_client, child)| child)
    }

    fn insert_shell(&self, stream: UnixStream) -> anyhow::Result<()> {
        self.display
            .handle()
            .insert_client(stream, Arc::new(ClientState::trusted_shell()))
            .map(|_| ())
            .map_err(|err| anyhow::anyhow!("failed to insert trusted shell client: {err}"))
    }
}
