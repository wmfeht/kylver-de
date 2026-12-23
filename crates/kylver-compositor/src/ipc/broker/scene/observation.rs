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
    #[cfg(debug_assertions)]
    fn retry_superseded(
        &mut self,
        state: &KylverState,
        scene: PanelScene,
        panel: &ShellPanelRecord,
        tree: &PanelTree,
    ) -> Option<()> {
        let receipt = self.receipt.as_mut()?;
        let acknowledged = scene.last_frame_seq?;
        if (tree.frame_seq != acknowledged && !advances(tree.frame_seq, acknowledged))
            || panel
                .pending_commit
                .as_ref()
                .is_some_and(|next| !advances(acknowledged, next.frame_seq))
        {
            return None;
        }
        tree.validate(&PanelScene {
            last_frame_seq: Some(tree.frame_seq),
            ..scene
        })
        .ok()?;
        // A new commit can overtake the reply to frame_done. Keep the original deadline and marker.
        receipt.refresh_deadline = Some(self.observation.take()?.deadline);
        self.scene = scene;
        self.refresh(state)
    }

    pub(super) fn poll_observation(
        &mut self,
        state: &KylverState,
        executable: &TrustedExecutable,
    ) -> Option<()> {
        let (scene, panel) = self.snapshot(state)?;
        let reply = self.observation.as_mut()?;
        if Instant::now() >= reply.deadline {
            return None;
        }
        let Some(tree) = reply.receive().ok()? else {
            return Some(());
        };
        if self
            .scene
            .last_frame_seq
            .is_some_and(|seq| !advances(seq, tree.frame_seq))
        {
            return None;
        }
        if panel.pending_commit.is_some() || scene.last_frame_seq != Some(tree.frame_seq) {
            #[cfg(debug_assertions)]
            return self.retry_superseded(state, scene, panel, &tree);
            #[cfg(not(debug_assertions))]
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
        #[cfg(debug_assertions)]
        if self.receipt.as_ref().is_some_and(|r| !r.current(state)) {
            return None;
        }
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
