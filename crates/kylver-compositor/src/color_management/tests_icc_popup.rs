// SPDX-License-Identifier: MIT

use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use kylver_core::Size;
use kylver_core::hdr::icc::parse_icc_profile;
use smithay::reexports::wayland_server::Display;
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_registry::{self, WlRegistry},
    wl_shm::{Format as ShmFormat, WlShm},
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface as ClientWlSurface,
};
use wayland_client::{Connection, QueueHandle, delegate_dispatch, delegate_noop};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_surface_v1::WpColorManagementSurfaceV1,
    wp_color_manager_v1::{self, RenderIntent, WpColorManagerV1},
    wp_image_description_creator_icc_v1::WpImageDescriptionCreatorIccV1,
    wp_image_description_v1::{self, WpImageDescriptionV1},
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup::XdgPopup,
    xdg_positioner::{Anchor, Gravity, XdgPositioner},
    xdg_surface::XdgSurface,
    xdg_toplevel::XdgToplevel,
    xdg_wm_base::XdgWmBase,
};

use super::tests_icc::{encode_display_p3_v4, memfd_with_bytes};
use crate::backend::scene::visible_surface_icc_digests;
use crate::shell_protocol::test_client::{HandleEvent, TestDispatch, XdgTestClient};
use crate::state::{ClientState, KylverState};

#[derive(Default)]
struct PopupIccClient {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    cm_mgr: Option<WpColorManagerV1>,
    ready: u32,
}

delegate_dispatch!(PopupIccClient: [WlRegistry: ()] => TestDispatch);
delegate_dispatch!(PopupIccClient: [XdgWmBase: ()] => TestDispatch);
delegate_dispatch!(PopupIccClient: [XdgSurface: ()] => TestDispatch);
delegate_dispatch!(PopupIccClient: [WpImageDescriptionV1: ()] => TestDispatch);
delegate_dispatch!(PopupIccClient: [WpColorManagerV1: ()] => TestDispatch);

impl HandleEvent<WlRegistry> for PopupIccClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (reg, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => self.compositor = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_shm" => self.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "xdg_wm_base" => self.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
            "wp_color_manager_v1" => self.cm_mgr = Some(reg.bind(name, version.min(3), qh, ())),
            _ => {}
        }
    }
}

impl XdgTestClient for PopupIccClient {
    fn configured(&mut self) {}
}

impl HandleEvent<WpImageDescriptionV1> for PopupIccClient {
    fn handle(
        &mut self,
        event: wp_image_description_v1::Event,
        (): &(),
        _: (&WpImageDescriptionV1, &QueueHandle<Self>),
    ) {
        if matches!(event, wp_image_description_v1::Event::Ready2 { .. }) {
            self.ready += 1;
        }
    }
}

impl HandleEvent<WpColorManagerV1> for PopupIccClient {
    fn handle(
        &mut self,
        _: wp_color_manager_v1::Event,
        (): &(),
        _: (&WpColorManagerV1, &QueueHandle<Self>),
    ) {
    }
}

delegate_noop!(PopupIccClient: ignore WlCompositor);
delegate_noop!(PopupIccClient: ignore WlShm);
delegate_noop!(PopupIccClient: ignore WlShmPool);
delegate_noop!(PopupIccClient: ignore WlBuffer);
delegate_noop!(PopupIccClient: ignore ClientWlSurface);
delegate_noop!(PopupIccClient: ignore XdgToplevel);
delegate_noop!(PopupIccClient: ignore XdgPositioner);
delegate_noop!(PopupIccClient: ignore XdgPopup);
delegate_noop!(PopupIccClient: ignore WpColorManagementSurfaceV1);
delegate_noop!(PopupIccClient: ignore WpImageDescriptionCreatorIccV1);

struct PopupHarness {
    display: Display<KylverState>,
    state: KylverState,
    conn: Connection,
    eq: wayland_client::EventQueue<PopupIccClient>,
    cl: PopupIccClient,
}

impl PopupHarness {
    fn new() -> Self {
        let display = Display::<KylverState>::new().expect("display");
        let mut dh = display.handle();
        let state = KylverState::new(
            dh.clone(),
            "kylver-icc-popup-test".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("state");
        let (server_sock, client_sock) = UnixStream::pair().expect("socketpair");
        dh.insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(client_sock).expect("conn");
        let eq = conn.new_event_queue::<PopupIccClient>();
        let qh = eq.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut harness = Self {
            display,
            state,
            conn,
            eq,
            cl: PopupIccClient::default(),
        };
        harness.roundtrip();
        harness
    }

    fn roundtrip(&mut self) {
        for _ in 0..4 {
            let _ = self.eq.flush();
            let _ = self.display.dispatch_clients(&mut self.state);
            let _ = self.display.flush_clients();
            let _ = self.eq.dispatch_pending(&mut self.cl);
            if let Some(guard) = self.eq.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.eq.dispatch_pending(&mut self.cl);
        }
    }

    fn settle_animations(&mut self) {
        for _ in 0..120 {
            if !self
                .state
                .reconciler
                .reconcile(&self.state.core, 1.0 / 60.0)
            {
                break;
            }
        }
    }
}

#[test]
fn visible_icc_digests_include_xdg_popup_of_visible_toplevel() {
    let mut h = PopupHarness::new();
    let qh = h.eq.handle();
    let comp = h.cl.compositor.clone().expect("compositor");
    let shm = h.cl.shm.clone().expect("shm");
    let wm = h.cl.wm_base.clone().expect("wm_base");
    let cm = h.cl.cm_mgr.clone().expect("cm_mgr");

    let top_surf = comp.create_surface(&qh, ());
    let top_xdg = wm.get_xdg_surface(&top_surf, &qh, ());
    let _top = top_xdg.get_toplevel(&qh, ());
    top_surf.commit();
    h.roundtrip();

    let shm_fd = memfd_with_bytes("icc-top-shm", &[255_u8; 4 * 4 * 4]);
    let pool = shm.create_pool(shm_fd.as_fd(), 64, &qh, ());
    let buf = pool.create_buffer(0, 4, 4, 16, ShmFormat::Argb8888, &qh, ());
    top_surf.attach(Some(&buf), 0, 0);
    top_surf.commit();
    h.roundtrip();
    h.settle_animations();
    assert_eq!(h.state.windows.len(), 1);

    let popup_surf = comp.create_surface(&qh, ());
    let popup_xdg = wm.get_xdg_surface(&popup_surf, &qh, ());
    let pos = wm.create_positioner(&qh, ());
    pos.set_size(120, 80);
    pos.set_anchor_rect(10, 10, 20, 20);
    pos.set_anchor(Anchor::BottomLeft);
    pos.set_gravity(Gravity::BottomRight);
    let _popup = popup_xdg.get_popup(Some(&top_xdg), &pos, &qh, ());

    let p3_bytes = encode_display_p3_v4();
    let p3_digest = parse_icc_profile(&p3_bytes).expect("P3").digest();
    let creator = cm.create_icc_creator(&qh, ());
    let fd = memfd_with_bytes("icc-popup", &p3_bytes);
    creator.set_icc_file(fd.as_fd(), 0, p3_bytes.len() as u32);
    let desc = creator.create(&qh, ());
    h.roundtrip();
    assert_eq!(h.cl.ready, 1);

    let cm_popup = cm.get_surface(&popup_surf, &qh, ());
    cm_popup.set_image_description(&desc, RenderIntent::Perceptual);
    desc.destroy();
    popup_surf.commit();
    h.roundtrip();
    let popup_buf = pool.create_buffer(0, 4, 4, 16, ShmFormat::Argb8888, &qh, ());
    popup_surf.attach(Some(&popup_buf), 0, 0);
    popup_surf.commit();
    h.roundtrip();
    assert!(h.conn.protocol_error().is_none());

    let out_id = h.state.primary_output().expect("primary").id;
    let visible = visible_surface_icc_digests(&h.state, out_id, None);
    assert!(visible.contains(&p3_digest));
}
