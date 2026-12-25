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

fn encode(
    scene: PanelScene,
    tree: PanelTree,
    #[cfg(debug_assertions)] launcher: bool,
) -> Option<Vec<u8>> {
    tree.validate(&scene).ok()?;
    let mut frame = Vec::new();
    #[cfg(debug_assertions)]
    if launcher {
        use kylver_protocol::ipc::broker::panel::ObservedLauncher;

        let mut launcher = ObservedPanel { scene, tree };
        launcher.tree.restrict_to_launcher();
        write_frame(
            &mut frame,
            &ObservedLauncher { launcher },
            OBSERVATION_BYTES,
        )
        .ok()?;
        return Some(frame);
    }
    write_frame(
        &mut frame,
        &ObservedPanel { scene, tree },
        OBSERVATION_BYTES,
    )
    .ok()?;
    Some(frame)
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
        let frame = encode(
            scene,
            tree,
            #[cfg(debug_assertions)]
            self.receipt
                .as_ref()
                .is_some_and(consent::Receipt::launcher),
        )?;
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

#[cfg(all(test, debug_assertions))]
#[test]
fn broker_scene_launcher_validates_before_filtering_and_uses_a_distinct_frame() {
    use kylver_protocol::{
        automation::NameStatus,
        ipc::broker::panel::{ObservedLauncher, PanelNode},
    };

    let scene = PanelScene {
        scope: InspectPanel {
            version: VERSION,
            grant: 7.try_into().expect("grant"),
            panel: 4.try_into().expect("panel"),
        },
        structural_revision: 2,
        shell_generation: 1,
        wl_surface_id: 3,
        output_id: 1,
        output_epoch: 2,
        origin_logical: [0, 0],
        size_logical: [800, 600],
        scale_120: 120,
        last_frame_seq: Some(9),
        routing: Default::default(),
    };
    let mut tree = PanelTree {
        wl_surface_id: scene.wl_surface_id,
        frame_seq: 9,
        semantic_revision: 7,
        size_logical: scene.size_logical,
        scale_120: scene.scale_120,
        nodes: vec![PanelNode {
            node: 1,
            depth: 2,
            role: "option".into(),
            name: Some("private title".into()),
            name_status: NameStatus::Ok,
            bounds_logical: [1., 2., 3., 4.],
            states: vec![],
            actions: vec!["click".into()],
        }],
    };
    let frame = encode(scene, tree.clone(), true).expect("launcher");
    assert!(read_frame::<ObservedPanel>(&mut &frame[..], OBSERVATION_BYTES).is_err());
    let observed = read_frame::<ObservedLauncher>(&mut &frame[..], OBSERVATION_BYTES)
        .expect("valid")
        .expect("frame");
    let node = &observed.launcher.tree.nodes[0];
    assert!(node.name.is_none() && node.actions.is_empty());
    assert_eq!(node.name_status, NameStatus::Missing);

    tree.nodes[0].role = "textinput".into();
    assert!(encode(scene, tree, true).is_none());
}
