// SPDX-License-Identifier: MIT

mod queries;

use super::*;
use kylver_broker::scene::SceneWatch;
use kylver_protocol::ipc::broker::{TrustedExecutable, panel::PanelTree};
use kylver_shell_core::{BarEdge, PanelDriver, ShellDispatcher};
use kylver_shell_harness::{HarnessConfig, HarnessMode, OfflinePanels, fixtures::FixtureProfile};

const WATCH_TTL: Duration = Duration::from_secs(5);
const BLUETOOTH: &str = "Bluetooth · Connected\nSony WH-1000XM5 · 85%";

fn offline_bar() -> OfflinePanels {
    OfflinePanels::new(HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Rich),
        viewport_size: (1920., 1080.),
        edge: Some(BarEdge::Top),
        floating: Some(false),
        extensions_dir: Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions")),
        embedded_fonts: true,
        ..HarnessConfig::default()
    })
    .expect("offline shell")
}

impl Scene {
    fn render_bar(&mut self, panels: &mut OfflinePanels) -> PanelTree {
        let bar = &mut panels.bar;
        bar.observe_next_frame(self.bar_surface_id);
        let frame = bar
            .step_frame(0.016, &ShellDispatcher::noop())
            .expect("render")
            .expect("requested frame");
        assert!(frame.instance_count > 0);
        if bar.take_ring_reattach() {
            self.bar.attach_ring(bar.ring_fd(), bar.ring_byte_size());
        }
        self.bar.commit_frame(
            frame.slot_idx,
            frame.frame_seq,
            frame.instance_count,
            frame.atlas_dirty_y_start,
            frame.atlas_dirty_y_end,
            frame.atlas_width,
            frame.atlas_height,
            frame.glass.blur_px,
            u32::from(frame.glass.opacity_u8),
            u32::from(frame.wants_next_frame),
        );
        self.pump_bar();
        let panel = self.panel_mut();
        assert_eq!(
            panel.ring_layout.as_ref(),
            Some(bar.cpu_runtime().ring_layout())
        );
        assert_eq!(panel.last_frame_seq, Some(frame.frame_seq));
        bar.on_frame_done(frame.slot_idx, frame.frame_seq);
        bar.panel_tree(self.bar_surface_id, frame.frame_seq)
            .expect("observed frame")
            .clone()
    }

    async fn observe_bar(&mut self, panels: &mut OfflinePanels) -> (PanelTree, SceneWatch) {
        self.bar.set_geometry(0, 0, 1920, 30);
        self.bar
            .attach_ring(panels.bar.ring_fd(), panels.bar.ring_byte_size());
        let tree = self.render_bar(panels);
        self.grant();
        let binary = env::current_exe().expect("test binary");
        let compositor = TrustedExecutable::sibling("kylver", Some(&binary)).expect("compositor");
        let socket = path(self.server.socket_path());
        let open = SceneWatch::open(&socket, compositor, self.scope, Instant::now() + WATCH_TTL);
        tokio::pin!(open);
        loop {
            tokio::select! {
                biased;
                result = &mut open => return (tree, result.expect("authenticated scene")),
                () = tokio::task::yield_now() => self.poll(),
            }
        }
    }
}

#[tokio::test]
async fn scoped_panel_matches_a_committed_rune_bar_until_the_next_frame() {
    let mut scene = Scene::new();
    let mut panels = offline_bar();
    let (tree, watch) = scene.observe_bar(&mut panels).await;
    let evidence = watch.current().expect("live");
    assert_eq!(evidence.scope, scene.scope);
    assert_eq!(
        evidence.shell_generation,
        scene.state.shell.manager_connect_seq()
    );
    assert_eq!(evidence.wl_surface_id, tree.wl_surface_id);
    assert_eq!(evidence.last_frame_seq, Some(tree.frame_seq));
    assert_eq!(evidence.origin_logical, [0, 0]);
    assert_eq!(evidence.size_logical, tree.size_logical);
    assert_eq!(evidence.scale_120, tree.scale_120);
    assert!(tree.nodes.iter().any(|node| {
        node.role == "button"
            && node.name.as_deref() == Some(BLUETOOTH)
            && node.actions.iter().any(|action| action == "click")
    }));

    let next = scene.render_bar(&mut panels);
    assert_ne!(next.frame_seq, tree.frame_seq);
    assert_eq!(
        scene.state.structural_revision,
        evidence.structural_revision
    );
    scene.poll();
    assert!(watch.current().is_none());
}
