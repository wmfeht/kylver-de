// SPDX-License-Identifier: MIT

//! Trusted shell observing launcher commands and hosting the overlay.
use kylver_compositor::state::ClientState;
use kylver_protocol::{
    shm_ring::{FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingWriter},
    wayland::client::{
        kylver_shell_manager_v1::{
            self, KeyboardInteractivity, KylverShellManagerV1, PanelLayer, PanelRole,
        },
        kylver_shell_panel_v1::KylverShellPanelV1,
    },
};
use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, el};
use std::{os::unix::net::UnixStream, sync::Arc};

use super::{Client, Server};
use smithay::reexports::wayland_server::Client as ServerClient;
use wayland_client::{
    Connection, QueueHandle,
    protocol::{
        wl_compositor::WlCompositor,
        wl_registry::{self, WlRegistry},
        wl_surface::WlSurface,
    },
};

pub(crate) type Shell = Client<TrustedShellClient>;
#[derive(Default)]
pub(crate) struct TrustedShellClient {
    compositor: Option<WlCompositor>,
    shell_mgr: Option<KylverShellManagerV1>,
    pub(crate) launcher_commands: Vec<(String, String)>,
}

wayland_client::delegate_noop!(TrustedShellClient: ignore WlCompositor);
wayland_client::delegate_noop!(TrustedShellClient: ignore WlSurface);
wayland_client::delegate_noop!(TrustedShellClient: ignore KylverShellPanelV1);
dispatch!(
    TrustedShellClient,
    WlRegistry,
    (),
    |client, registry, event, _, qh| client.registry_event(event, registry, qh)
);
impl TrustedShellClient {
    fn registry_event(
        &mut self,
        event: wl_registry::Event,
        registry: &WlRegistry,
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
                    self.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "kylver_shell_manager_v1" => {
                    self.shell_mgr = Some(registry.bind(name, version.min(5), qh, ()));
                }
                _ => {}
            }
        }
    }
}

dispatch!(TrustedShellClient, KylverShellManagerV1, manager_event);
impl TrustedShellClient {
    fn manager_event(&mut self, event: kylver_shell_manager_v1::Event) {
        if let kylver_shell_manager_v1::Event::LauncherCommand { action, route } = event {
            self.launcher_commands.push((action, route));
        }
    }
}

pub(crate) struct MountedOverlayPanel {
    _surface: WlSurface,
    _panel: KylverShellPanelV1,
    _ring: ShmRingWriter,
}

#[derive(Clone)]
struct SolidPanelModel {
    bg: Color,
}

fn solid_panel_view(model: &SolidPanelModel, _cx: &mut Cx<SolidPanelModel>) -> El {
    el().w_full().h_full().fill(model.bg)
}

pub(crate) struct OverlayPanelSpec<'a> {
    pub(crate) panel_key: &'a str,
    pub(crate) geom: (i32, i32, u32, u32),
    pub(crate) bg: Color,
}

impl Shell {
    pub(crate) fn connect_shell(server: &mut Server) -> (ServerClient, Self) {
        let (shell_srv, shell_cli) = UnixStream::pair().expect("shell pair");
        let shell_server_client = server
            .display
            .handle()
            .insert_client(shell_srv, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell client");
        let shell_conn = Connection::from_socket(shell_cli).expect("shell conn");
        let shell_q = shell_conn.new_event_queue::<TrustedShellClient>();
        let shell_qh = shell_q.handle();
        let _shell_reg = shell_conn.display().get_registry(&shell_qh, ());
        let shell_client = TrustedShellClient::default();

        let mut shell = Self {
            conn: shell_conn,
            queue: shell_q,
            events: shell_client,
        };
        shell.pump(server);
        assert!(
            shell.events.shell_mgr.is_some(),
            "trusted shell must bind kylver_shell_manager_v1"
        );

        (shell_server_client, shell)
    }

    pub(crate) fn mount_overlay_panel(
        &mut self,
        server: &mut Server,
        spec: OverlayPanelSpec<'_>,
    ) -> MountedOverlayPanel {
        let qh = self.queue.handle();
        let comp = self.events.compositor.clone().expect("shell wl_compositor");
        let mgr = self
            .events
            .shell_mgr
            .clone()
            .expect("kylver_shell_manager_v1");
        let surface = comp.create_surface(&qh, ());
        let panel = mgr.create_panel(
            &surface,
            None,
            PanelRole::Panel,
            PanelLayer::Overlay,
            spec.panel_key.to_owned(),
            &qh,
            (),
        );
        panel.set_geometry(spec.geom.0, spec.geom.1, spec.geom.2, spec.geom.3);
        panel.set_keyboard_interactivity(KeyboardInteractivity::None);
        panel.set_visible(1);

        let ring = commit_overlay(&panel, &spec);
        surface.commit();
        self.pump(server);
        MountedOverlayPanel {
            _surface: surface,
            _panel: panel,
            _ring: ring,
        }
    }
}

fn commit_overlay(panel: &KylverShellPanelV1, spec: &OverlayPanelSpec<'_>) -> ShmRingWriter {
    let mut rt = Runtime::new(
        SolidPanelModel { bg: spec.bg },
        solid_panel_view,
        (spec.geom.2 as f32, spec.geom.3 as f32),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    rt.set_transparent(true);
    let _ = rt.frame(0.0);

    let atlas_h = u32::try_from(rt.text.atlas.data.len() / (rune::text::ATLAS_SIZE as usize))
        .expect("atlas height fits u32");
    let layout =
        RingLayout::new(1024, rune::text::ATLAS_SIZE, atlas_h.max(256)).expect("ring layout");
    let ring = ShmRingWriter::create("e2e-overlay", layout).expect("shm ring");
    let raw_instances: &[u8] = bytemuck::cast_slice(&rt.instances);
    let inst_count = ring
        .write_slot_instances(0, raw_instances)
        .expect("write slot instances");
    panel.attach_ring(ring.as_fd(), ring.byte_size_u32());
    let meta = FrameCommitMeta {
        slot_idx: 0,
        frame_seq: 1,
        instance_count: inst_count,
        atlas_dirty_y_start: 0,
        atlas_dirty_y_end: 0,
        atlas_width: rune::text::ATLAS_SIZE,
        atlas_height: atlas_h,
        glass: PanelGlassSpec {
            blur_px: 0,
            opacity_u8: 255,
        },
        wants_next_frame: false,
    };
    panel.commit_frame(
        meta.slot_idx,
        meta.frame_seq,
        meta.instance_count,
        meta.atlas_dirty_y_start,
        meta.atlas_dirty_y_end,
        meta.atlas_width,
        meta.atlas_height,
        meta.glass.blur_px,
        u32::from(meta.glass.opacity_u8),
        u32::from(meta.wants_next_frame),
    );
    ring
}
