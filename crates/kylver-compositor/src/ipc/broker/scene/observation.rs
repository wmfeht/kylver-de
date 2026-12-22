// SPDX-License-Identifier: MIT

use std::os::fd::AsFd;
use std::os::unix::net::UnixDatagram;

use kylver_protocol::ipc::broker::panel::{
    OBSERVATION_BYTES, ObservedPanel, PanelTree, TREE_BYTES,
};

use super::*;

pub(super) struct Reply {
    socket: UnixDatagram,
    deadline: Instant,
    buffer: Vec<u8>,
}

impl Reply {
    pub(super) fn request(
        state: &KylverState,
        scope: InspectPanel,
        deadline: Instant,
    ) -> Option<Self> {
        let panel = state.shell.panel(PanelId(scope.panel.get()))?;
        let (socket, sender) = UnixDatagram::pair().ok()?;
        socket.set_nonblocking(true).ok()?;
        if !state.shell.request_panel_observation(panel, sender.as_fd()) {
            return None;
        }
        Some(Self {
            socket,
            deadline,
            buffer: vec![0; TREE_BYTES + 1],
        })
    }

    fn receive(&mut self) -> io::Result<Option<PanelTree>> {
        let size = match self.socket.recv(&mut self.buffer) {
            Ok(n) if n <= TREE_BYTES => n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            _ => return Err(io::ErrorKind::InvalidData.into()),
        };
        let mut input = &self.buffer[..size];
        let tree = read_frame(&mut input, TREE_BYTES)
            .ok()
            .flatten()
            .ok_or(io::ErrorKind::InvalidData)?;
        if !input.is_empty()
            || !matches!(self.socket.recv(&mut [0]), Err(e) if e.kind() == io::ErrorKind::WouldBlock)
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Some(tree))
    }
}

impl Watch {
    pub(super) fn poll_observation(
        &mut self,
        state: &KylverState,
        executable: &TrustedExecutable,
    ) -> Option<()> {
        let reply = self.observation.as_mut()?;
        let (scene, panel) = self.lease.snapshot(state)?;
        let baseline = PanelScene {
            last_frame_seq: scene.last_frame_seq,
            ..self.scene
        };
        if Instant::now() >= reply.deadline || baseline != scene {
            return None;
        }
        let Some(tree) = reply.receive().ok()? else {
            return Some(());
        };
        if panel.pending_commit.is_some()
            || self.scene.last_frame_seq.is_some_and(|seq| {
                !(1..=i32::MAX as u32).contains(&tree.frame_seq.wrapping_sub(seq))
            })
        {
            return None;
        }
        tree.validate(&scene).ok()?;
        let mut frame = Vec::new();
        write_frame(
            &mut frame,
            &ObservedPanel { scene, tree },
            OBSERVATION_BYTES,
        )
        .ok()?;
        if !quiet(&mut self.peer, executable)
            || self.lease.observe(state) != Some(scene)
            || Instant::now() >= reply.deadline
            || self.peer.write(&frame).ok()? != frame.len()
        {
            return None;
        }
        self.scene = scene;
        self.observation = None;
        Some(())
    }
}
