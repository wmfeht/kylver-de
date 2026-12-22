// SPDX-License-Identifier: MIT

use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::Instant;

use kylver_gpu::PanelId;
use kylver_protocol::automation::{read_frame, write_frame};
use kylver_protocol::ipc::broker::{
    TrustedExecutable,
    scene::{Event, FRAME_BYTES, HANDSHAKE, InspectPanel, PanelScene, VERSION},
};

use crate::state::KylverState;

const MAX_CLIENTS: usize = 4;

struct Lease {
    scope: InspectPanel,
    revision: u64,
    generation: u64,
    deadline: Instant,
}

impl Lease {
    fn observe(&self, state: &KylverState) -> Option<PanelScene> {
        if state.capture_blocked()
            || !state.shell.supports_protection()
            || state.shell.manager_connect_seq() != self.generation
            || state.structural_revision != self.revision
            || Instant::now() >= self.deadline
        {
            return None;
        }
        let panel = state.shell.panel(PanelId(self.scope.panel.get()))?;
        if !panel.visible || panel.protection.blocked() {
            return None;
        }
        let geometry = panel.geometry;
        Some(PanelScene {
            scope: self.scope,
            structural_revision: self.revision,
            shell_generation: self.generation,
            origin_logical: [geometry.x, geometry.y],
            size_logical: [geometry.width, geometry.height],
            scale_120: panel.scale_120,
            last_frame_seq: panel.last_frame_seq,
        })
    }
}

struct Pending {
    peer: UnixStream,
    deadline: Instant,
    bytes: [u8; FRAME_BYTES],
    len: usize,
}

impl Pending {
    fn read(&mut self) -> Result<Option<InspectPanel>, ()> {
        if Instant::now() >= self.deadline {
            return Err(());
        }
        match self.peer.read(&mut self.bytes[self.len..]) {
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
        let request = read_frame::<InspectPanel>(&mut input, FRAME_BYTES)
            .map_err(|_| ())?
            .ok_or(())?;
        if !input.is_empty() || request.version != VERSION {
            return Err(());
        }
        Ok(Some(request))
    }
}

fn send(peer: &mut UnixStream, event: Event) -> bool {
    // Never queue a scene for a later poll after its authorization could have changed.
    let mut frame = Vec::new();
    write_frame(&mut frame, &event, FRAME_BYTES).is_ok()
        && peer.write(&frame).is_ok_and(|n| n == frame.len())
}

struct Watch {
    peer: UnixStream,
    lease: Lease,
}

impl Watch {
    fn current(&mut self, state: &KylverState, executable: &TrustedExecutable) -> bool {
        let idle =
            matches!(self.peer.read(&mut [0]), Err(e) if e.kind() == io::ErrorKind::WouldBlock);
        if idle && executable.authenticates(&self.peer) && self.lease.observe(state).is_some() {
            return true;
        }
        send(&mut self.peer, Event::Revoked);
        false
    }
}

#[derive(Default)]
pub(super) struct Channel {
    pending: Vec<Pending>,
    lease: Option<Lease>,
    watch: Option<Watch>,
    #[cfg(debug_assertions)]
    drill_deadline: Option<Instant>,
}

impl Channel {
    #[cfg(debug_assertions)]
    pub(super) fn with_drill(requested: bool) -> Self {
        Self {
            drill_deadline: requested.then(|| Instant::now() + std::time::Duration::from_secs(30)),
            ..Self::default()
        }
    }

    pub(super) fn cancel(&mut self, state: &KylverState) -> bool {
        let mut lease = self.lease.take();
        if let Some(mut watch) = self.watch.take() {
            send(&mut watch.peer, Event::Revoked);
            lease = Some(watch.lease);
        }
        self.pending.clear();
        #[cfg(debug_assertions)]
        if self.drill_deadline.take().is_some() {
            tracing::info!("STOP badge drill cancelled");
            return true;
        }
        lease.is_some_and(|lease| lease.observe(state).is_some())
    }

    // No production issuer until consent and a compositor-owned indicator are both available.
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

    pub(super) fn shows_badge(&self) -> bool {
        #[cfg(debug_assertions)]
        if self.drill_deadline.is_some() {
            return true;
        }
        self.lease.is_some() || self.watch.is_some()
    }

    pub(super) fn active(&self) -> bool {
        !self.pending.is_empty() || self.watch.is_some()
    }

    pub(super) fn poll(
        &mut self,
        listener: &UnixListener,
        executable: &TrustedExecutable,
        state: &KylverState,
    ) {
        #[cfg(debug_assertions)]
        self.drill_deadline
            .take_if(|deadline| Instant::now() >= *deadline || state.capture_blocked());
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
            if let Ok(Some(scope)) = result
                && executable.authenticates(&pending.peer)
            {
                self.inspect(state, pending.peer, scope);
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

    fn inspect(&mut self, state: &KylverState, mut peer: UnixStream, scope: InspectPanel) {
        let Some(lease) = self.lease.take_if(|lease| lease.scope == scope) else {
            send(&mut peer, Event::Revoked);
            return;
        };
        let Some(scene) = lease.observe(state) else {
            send(&mut peer, Event::Revoked);
            return;
        };
        if send(&mut peer, Event::Panel(scene)) {
            self.watch = Some(Watch { peer, lease });
        }
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use kylver_core::{Action, Size};
    use smithay::reexports::wayland_server::Display;

    #[test]
    fn broker_scene_stop_drill_is_one_shot_and_never_grants_a_lease() {
        let display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "stop-drill".into(),
            Size::new(800, 600),
            false,
            None,
            None,
            None,
        )
        .expect("state");
        let temp = tempfile::tempdir().expect("directory");
        let listener = UnixListener::bind(temp.path().join("listener")).expect("listener");
        listener.set_nonblocking(true).expect("nonblocking");
        let exe = std::env::current_exe().expect("binary");
        let executable = TrustedExecutable::sibling("kylver-broker", Some(&exe)).expect("peer");
        assert!(!Channel::with_drill(false).shows_badge());
        let mut channel = Channel::with_drill(true);
        channel.poll(&listener, &executable, &state);
        assert!(channel.shows_badge());
        let (client, server) = UnixStream::pair().expect("pair");
        let scope = InspectPanel {
            version: VERSION,
            grant: 1.try_into().expect("grant"),
            panel: 1.try_into().expect("panel"),
        };
        channel.inspect(&state, server, scope);
        assert!(matches!(
            read_frame::<Event>(&mut io::BufReader::new(client), FRAME_BYTES),
            Ok(Some(Event::Revoked))
        ));
        assert!(channel.cancel(&state));
        channel.poll(&listener, &executable, &state);
        assert!(!channel.shows_badge());
        assert!(!channel.cancel(&state));

        let mut expired = Channel::with_drill(true);
        expired.drill_deadline = Some(Instant::now());
        expired.poll(&listener, &executable, &state);
        assert!(!expired.shows_badge());

        let mut locked = Channel::with_drill(true);
        state.dispatch(Action::LockSession);
        locked.poll(&listener, &executable, &state);
        assert!(!locked.shows_badge());
    }
}
