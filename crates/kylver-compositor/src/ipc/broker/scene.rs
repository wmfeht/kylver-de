// SPDX-License-Identifier: MIT

mod observation;
mod output;
mod window;

use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::Instant;

use kylver_gpu::PanelId;
use kylver_protocol::automation::{read_frame, write_frame};
use kylver_protocol::ipc::broker::{
    TrustedExecutable,
    panel::ObservePanel,
    scene::{Event, FRAME_BYTES, HANDSHAKE, InspectPanel, PanelScene, VERSION},
};
use smithay::reexports::wayland_server::Resource;

use crate::{shell_protocol::ShellPanelRecord, state::KylverState};

const MAX_CLIENTS: usize = 4;

fn inspectable_panel(state: &KylverState, id: PanelId) -> Option<&ShellPanelRecord> {
    let panel = state.shell.panel(id)?;
    if !panel.visible
        || panel.protection.blocked()
        || !panel.surface.is_alive()
        || !panel.resource.is_alive()
        || state
            .shell
            .panels()
            .any(|other| other.id != id && other.surface == panel.surface)
    {
        return None;
    }
    let client = panel.surface.client()?;
    (panel.client_id == client.id() && state.shell.is_shell_client(&client)).then_some(panel)
}

fn panel_output_id(state: &KylverState, panel: &ShellPanelRecord) -> Option<u64> {
    let id = panel
        .effective_output_id()
        .unwrap_or_else(|| state.core.focused_output());
    let output = state.outputs.get(id)?;
    if !output.is_independent()
        || output.pending_change.is_some()
        || output.info.scale_120 != panel.scale_120
        || panel
            .output_name
            .as_ref()
            .is_some_and(|name| *name != output.info.name)
    {
        return None;
    }
    Some(u64::from(id.0))
}

struct Lease {
    scope: InspectPanel,
    revision: u64,
    generation: u64,
    deadline: Instant,
}

impl Lease {
    fn observe(&self, state: &KylverState) -> Option<PanelScene> {
        let (scene, panel) = self.snapshot(state)?;
        panel.pending_commit.is_none().then_some(scene)
    }

    fn snapshot<'a>(&self, state: &'a KylverState) -> Option<(PanelScene, &'a ShellPanelRecord)> {
        if !state.shell.supports_protection()
            || state.shell.manager_connect_seq() != self.generation
            || state.structural_revision != self.revision
            || Instant::now() >= self.deadline
        {
            return None;
        }
        let panel = inspectable_panel(state, PanelId(self.scope.panel.get()))?;
        let geometry = panel.geometry;
        let scene = PanelScene {
            scope: self.scope,
            structural_revision: self.revision,
            shell_generation: self.generation,
            wl_surface_id: panel.surface.id().protocol_id(),
            output_id: panel_output_id(state, panel)?,
            output_epoch: u64::from(state.output_management.serial()),
            origin_logical: [geometry.x, geometry.y],
            size_logical: [geometry.width, geometry.height],
            scale_120: panel.scale_120,
            last_frame_seq: panel.last_frame_seq,
            routing: state.panel_routing(panel)?,
        };
        Some((scene, panel))
    }
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Request {
    Panel(InspectPanel),
    Window(kylver_protocol::ipc::broker::scene::InspectWindow),
    Output(kylver_protocol::ipc::broker::scene::InspectOutput),
    Observe(ObservePanel),
}

impl Request {
    fn version(&self) -> u32 {
        match self {
            Self::Panel(request) => request.version,
            Self::Window(request) => request.version,
            Self::Output(request) => request.version,
            Self::Observe(request) => request.observe.version,
        }
    }
}

struct Pending {
    peer: UnixStream,
    deadline: Instant,
    bytes: [u8; FRAME_BYTES],
    len: usize,
}

impl Pending {
    fn read(&mut self) -> Result<Option<Request>, ()> {
        if Instant::now() >= self.deadline {
            return Err(());
        }
        let chunk = self.peer.read(&mut self.bytes[self.len..]);
        match chunk {
            Ok(0) => return Err(()),
            Ok(n) => self.len += n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(_) => return Err(()),
        }
        let bytes = &self.bytes[..self.len];
        if !bytes.contains(&b'\n') && bytes.len() < FRAME_BYTES {
            return Ok(None);
        }
        let mut input = bytes;
        let request = read_frame::<Request>(&mut input, FRAME_BYTES)
            .map_err(|_| ())?
            .ok_or(())?;
        if !input.is_empty() || request.version() != VERSION {
            return Err(());
        }
        Ok(Some(request))
    }
}

fn send(peer: &mut UnixStream, event: Event) -> bool {
    let mut frame = Vec::new();
    write_frame(&mut frame, &event, FRAME_BYTES).is_ok()
        && peer.write(&frame).is_ok_and(|n| n == frame.len())
}

fn quiet(peer: &mut UnixStream, executable: &TrustedExecutable) -> bool {
    matches!(peer.read(&mut [0]), Err(e) if e.kind() == io::ErrorKind::WouldBlock)
        && executable.authenticates(peer)
}

struct Watch {
    peer: UnixStream,
    lease: Lease,
    scene: PanelScene,
    observation: Option<observation::Reply>,
}

impl Watch {
    fn current(&mut self, state: &KylverState, executable: &TrustedExecutable) -> bool {
        let current =
            quiet(&mut self.peer, executable) && self.poll_frame(state, executable).is_some();
        if !current {
            send(&mut self.peer, Event::Revoked);
        }
        current
    }

    fn poll_frame(&mut self, state: &KylverState, executable: &TrustedExecutable) -> Option<()> {
        if self.observation.is_some() {
            return self.poll_observation(state, executable);
        }
        (self.lease.observe(state) == Some(self.scene)).then_some(())
    }

    fn snapshot<'a>(&self, state: &'a KylverState) -> Option<(PanelScene, &'a ShellPanelRecord)> {
        let (scene, panel) = self.lease.snapshot(state)?;
        let mut baseline = self.scene;
        baseline.last_frame_seq = scene.last_frame_seq;
        if baseline != scene {
            return None;
        }
        if let Some(previous) = self.scene.last_frame_seq {
            let seq = scene.last_frame_seq?;
            if seq != previous && !advances(previous, seq) {
                return None;
            }
        }
        Some((scene, panel))
    }
}

fn advances(previous: u32, seq: u32) -> bool {
    seq != 0 && (1..=i32::MAX as u32).contains(&seq.wrapping_sub(previous))
}

#[derive(Default)]
pub(super) struct Channel {
    pending: Vec<Pending>,
    lease: Option<Lease>,
    watch: Option<Watch>,
    window: Option<window::Lease>,
    output: Option<output::Lease>,
}

impl Channel {
    pub(super) fn stop(&mut self, state: &KylverState) -> bool {
        self.cancel(state)
    }

    fn cancel_scene_targets(&mut self) -> bool {
        let mut cancelled = false;
        if let Some(mut window) = self.window.take() {
            window.revoke();
            cancelled = true;
        }
        if let Some(mut output) = self.output.take() {
            output.revoke();
            cancelled = true;
        }
        cancelled
    }

    pub(super) fn cancel(&mut self, state: &KylverState) -> bool {
        self.pending.clear();
        let mut cancelled = false;
        let mut lease = self.lease.take();
        if let Some(mut watch) = self.watch.take() {
            send(&mut watch.peer, Event::Revoked);
            lease = Some(watch.lease);
        }
        cancelled |= self.cancel_scene_targets();
        cancelled || lease.is_some_and(|lease| lease.snapshot(state).is_some())
    }

    #[cfg(test)]
    pub(super) fn grant(&mut self, state: &KylverState, scope: InspectPanel, deadline: Instant) {
        self.cancel(state);
        let lease = Lease {
            scope,
            revision: state.structural_revision,
            generation: state.shell.manager_connect_seq(),
            deadline,
        };
        self.lease = lease.observe(state).map(|_| lease);
    }

    pub(super) fn needs_poll(&self) -> bool {
        self.lease.is_some()
            || self.watch.is_some()
            || self.window.is_some()
            || self.output.is_some()
    }

    pub(super) fn active(&self) -> bool {
        !self.pending.is_empty()
            || self.watch.is_some()
            || self.window.as_ref().is_some_and(window::Lease::watching)
            || self.output.as_ref().is_some_and(output::Lease::watching)
    }

    pub(super) fn poll(
        &mut self,
        listener: &UnixListener,
        executable: &TrustedExecutable,
        state: &mut KylverState,
    ) {
        self.poll_window(state, executable);
        self.poll_output(state, executable);
        self.watch
            .take_if(|watch| !watch.current(state, executable));
        self.lease.take_if(|lease| lease.observe(state).is_none());
        self.accept(listener, executable);
        for index in (0..self.pending.len()).rev() {
            let result = self.pending[index].read();
            if matches!(result, Ok(None)) {
                continue;
            }
            let pending = self.pending.swap_remove(index);
            let Ok(Some(request)) = result else { continue };
            if !executable.authenticates(&pending.peer) {
                continue;
            }
            match request {
                Request::Panel(scope) => self.inspect(state, pending.peer, scope, None),
                Request::Window(scope) => {
                    self.inspect_window(state, pending.peer, scope, executable)
                }
                Request::Output(scope) => self.inspect_output(
                    state,
                    output::OutputPeer {
                        stream: pending.peer,
                        scope,
                    },
                    executable,
                ),
                Request::Observe(request) => {
                    self.inspect(state, pending.peer, request.observe, Some(pending.deadline))
                }
            }
        }
    }

    fn accept(&mut self, listener: &UnixListener, executable: &TrustedExecutable) {
        for _ in 0..MAX_CLIENTS {
            let Ok((peer, _)) = listener.accept() else {
                break;
            };
            if self.pending.len() < MAX_CLIENTS
                && peer.set_nonblocking(true).is_ok()
                && executable.authenticates(&peer)
            {
                self.pending.push(Pending {
                    peer,
                    deadline: Instant::now() + HANDSHAKE,
                    bytes: [0; FRAME_BYTES],
                    len: 0,
                });
            }
        }
    }

    fn inspect(
        &mut self,
        state: &KylverState,
        mut peer: UnixStream,
        scope: InspectPanel,
        observation_deadline: Option<Instant>,
    ) {
        let Some(lease) = self.lease.take_if(|lease| lease.scope == scope) else {
            send(&mut peer, Event::Revoked);
            return;
        };
        let Some(scene) = lease.observe(state) else {
            send(&mut peer, Event::Revoked);
            return;
        };
        let observation = if let Some(deadline) = observation_deadline {
            let Some(reply) = observation::Reply::request(state, scope, deadline) else {
                send(&mut peer, Event::Revoked);
                return;
            };
            Some(reply)
        } else {
            if !send(&mut peer, Event::Panel(scene)) {
                return;
            }
            None
        };
        self.watch = Some(Watch {
            peer,
            lease,
            scene,
            observation,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_core::Size;
    use smithay::reexports::wayland_server::Display;

    fn state_with_display(name: &str) -> (Display<KylverState>, KylverState) {
        let display: Display<KylverState> = Display::new().expect("display");
        let state = KylverState::new(
            display.handle(),
            name.into(),
            Size::new(800, 600),
            false,
            None,
            None,
            None,
        )
        .expect("state");
        (display, state)
    }

    #[test]
    fn broker_scene_window_needs_a_live_shell_and_managed_target() {
        use crate::ipc::IpcServer;
        use kylver_protocol::ipc::broker::scene::{InspectWindow, path};

        let (_display, mut state) = state_with_display("missing-window");
        let dir = tempfile::tempdir().expect("directory");
        let exe = std::env::current_exe().expect("binary");
        let mut server =
            IpcServer::bind_with_broker(dir.path().join("control"), Some(&exe)).expect("bind");
        let scope = InspectWindow {
            version: VERSION,
            grant: 1.try_into().expect("grant"),
            window: 1,
        };
        server.grant_window_for_test(&state, scope, Instant::now() + HANDSHAKE);
        let mut peer = UnixStream::connect(path(server.socket_path())).expect("channel");
        peer.set_read_timeout(Some(HANDSHAKE)).expect("timeout");
        write_frame(&mut peer, &scope, FRAME_BYTES).expect("send");
        server.poll(&mut state);
        assert!(matches!(
            read_frame::<Event>(&mut io::BufReader::new(peer), FRAME_BYTES),
            Ok(Some(Event::Revoked))
        ));
    }

    #[test]
    fn broker_scene_stop_revokes_all_active_targets_without_short_circuiting() {
        use kylver_protocol::ipc::broker::scene::{InspectOutput, InspectWindow};

        let (_display, state) = state_with_display("stop-all-targets");
        let deadline = Instant::now() + HANDSHAKE;

        let (win_client, win_server) = UnixStream::pair().expect("window pair");
        win_client
            .set_read_timeout(Some(HANDSHAKE))
            .expect("win timeout");
        let (out_client, out_server) = UnixStream::pair().expect("output pair");
        out_client
            .set_read_timeout(Some(HANDSHAKE))
            .expect("out timeout");

        let mut channel = Channel {
            window: Some(window::Lease::dummy_for_test(
                InspectWindow {
                    version: VERSION,
                    grant: 1.try_into().expect("grant"),
                    window: 1,
                },
                win_server,
                deadline,
            )),
            output: Some(output::Lease::dummy_for_test(
                InspectOutput {
                    version: VERSION,
                    grant: 2.try_into().expect("grant"),
                    output: 1.try_into().expect("output"),
                },
                out_server,
                deadline,
            )),
            ..Channel::default()
        };

        assert!(channel.stop(&state));
        assert!(channel.window.is_none());
        assert!(channel.output.is_none());
        assert!(matches!(
            read_frame::<Event>(&mut io::BufReader::new(win_client), FRAME_BYTES),
            Ok(Some(Event::Revoked))
        ));
        assert!(matches!(
            read_frame::<Event>(&mut io::BufReader::new(out_client), FRAME_BYTES),
            Ok(Some(Event::Revoked))
        ));
    }
}
