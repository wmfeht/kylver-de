// SPDX-License-Identifier: MIT

use std::{ffi::CString, io::Write as _, os::fd::AsFd as _};

use kylver_core::{Rect, Size};
use kylver_gpu::{MemfdPanelHost, OutputTransform, VulkanHostContext};
use kylver_tokens::{ThemeStore, TransparencyMode, TransparencyRuleSection, WindowRuleStore};
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::{
    Proxy,
    backend::{
        ObjectData, ObjectId as ClientObjectId,
        protocol::{Argument, Message},
    },
    protocol::wl_shm::Format as ShmFormat,
};
use wayland_protocols::{
    wp::alpha_modifier::v1::client::{
        wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1,
        wp_alpha_modifier_v1::WpAlphaModifierV1,
    },
    xdg::shell::client::{
        xdg_popup::XdgPopup, xdg_positioner::XdgPositioner, xdg_surface::XdgSurface,
        xdg_toplevel::XdgToplevel, xdg_wm_base::XdgWmBase,
    },
};

use super::window_transparency::{argb_solid, make_trans_rule, render_frame_readback};
use super::*;
use crate::backend::{
    damage::{DamageElementKey, OutputDamageTracker},
    scene::{
        damage_snapshot::{DamageSnapshotInput, build_output_damage_snapshot},
        hdr_resolve::OutputHdrFrameState,
        layer_surfaces::{push_layer_surface_blockers, test_helpers::TestLayerClient},
        scanout::resolve_scanout_window_opacity,
        types::{OutputRenderTargetSpec, ResolvedSurfaceBuffer, SyncedSurfaceBuffers},
        window_layout::{VisibleWindowQuery, collect_visible_windows_for_output_into},
    },
};
use crate::ssd_input::SsdCursorIcon;

const DIMS: (u32, u32) = (320, 200);

#[derive(Default)]
struct AlphaXdgClient {
    compositor: Option<WlCompositor>,
    subcompositor: Option<WlSubcompositor>,
    shm: Option<ClientWlShm>,
    wm_base: Option<XdgWmBase>,
    alpha_mgr: Option<WpAlphaModifierV1>,
}

impl wayland_client::Dispatch<WlRegistry, ()> for AlphaXdgClient {
    fn event(
        state: &mut Self,
        reg: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(reg.bind(name, version.min(6), qh, ())),
                "wl_subcompositor" => {
                    state.subcompositor = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
                "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
                "wp_alpha_modifier_v1" => {
                    state.alpha_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl wayland_client::Dispatch<XdgSurface, ()> for AlphaXdgClient {
    fn event(
        _: &mut Self,
        xdg: &XdgSurface,
        event: wayland_protocols::xdg::shell::client::xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wayland_protocols::xdg::shell::client::xdg_surface::Event::Configure { serial } =
            event
        {
            xdg.ack_configure(serial);
        }
    }
}

delegate_noop!(AlphaXdgClient: ignore WlCompositor);
delegate_noop!(AlphaXdgClient: ignore WlSubcompositor);
delegate_noop!(AlphaXdgClient: ignore WlSubsurface);
delegate_noop!(AlphaXdgClient: ignore ClientWlShm);
delegate_noop!(AlphaXdgClient: ignore ClientWlShmPool);
delegate_noop!(AlphaXdgClient: ignore ClientWlBuffer);
delegate_noop!(AlphaXdgClient: ignore WlSurface);
delegate_noop!(AlphaXdgClient: ignore XdgWmBase);
delegate_noop!(AlphaXdgClient: ignore XdgToplevel);
delegate_noop!(AlphaXdgClient: ignore XdgPositioner);
delegate_noop!(AlphaXdgClient: ignore XdgPopup);
delegate_noop!(AlphaXdgClient: ignore WpAlphaModifierV1);
delegate_noop!(AlphaXdgClient: ignore WpAlphaModifierSurfaceV1);

struct AlphaWindow {
    _srv: smithay::reexports::wayland_server::Client,
    conn: Connection,
    eq: EventQueue<AlphaXdgClient>,
    client: AlphaXdgClient,
    surf: WlSurface,
    xdg: XdgSurface,
    _toplevel: XdgToplevel,
    _pool: ClientWlShmPool,
    _buf: ClientWlBuffer,
    _file: std::fs::File,
    alpha_obj: Option<WpAlphaModifierSurfaceV1>,
    sub_handles: Vec<(
        WlSurface,
        WlSubsurface,
        ClientWlShmPool,
        ClientWlBuffer,
        std::fs::File,
    )>,
    popup_handles: Vec<(
        WlSurface,
        XdgSurface,
        XdgPopup,
        ClientWlShmPool,
        ClientWlBuffer,
        std::fs::File,
    )>,
    win_id: WindowId,
}

impl AlphaWindow {
    fn spawn(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        app_id: &str,
        size: (i32, i32),
        format: ShmFormat,
        pixels: &[u8],
    ) -> Self {
        Self::spawn_with_settle(display, state, app_id, size, format, pixels, true)
    }

    fn spawn_with_settle(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        app_id: &str,
        size: (i32, i32),
        format: ShmFormat,
        pixels: &[u8],
        settle: bool,
    ) -> Self {
        let (s_sock, c_sock) = UnixStream::pair().expect("socketpair");
        let srv = display
            .handle()
            .insert_client(s_sock, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(c_sock).expect("conn");
        let mut eq = conn.new_event_queue::<AlphaXdgClient>();
        let qh = eq.handle();
        let mut client = AlphaXdgClient::default();
        let _reg = conn.display().get_registry(&qh, ());
        pump_wayland_client((display, state), (&conn, &mut eq, &mut client), 4);

        let memfd = memfd_create(c"kylver-alpha-scene", MemfdFlags::CLOEXEC).expect("memfd");
        let mut file = std::fs::File::from(memfd);
        file.write_all(pixels).expect("write shm");
        let pool = client.shm.as_ref().expect("shm").create_pool(
            file.as_fd(),
            pixels.len() as i32,
            &qh,
            (),
        );
        let buf = pool.create_buffer(0, size.0, size.1, size.0 * 4, format, &qh, ());
        let surf = client
            .compositor
            .as_ref()
            .expect("comp")
            .create_surface(&qh, ());
        let xdg = client
            .wm_base
            .as_ref()
            .expect("wm")
            .get_xdg_surface(&surf, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.to_owned());
        surf.commit();
        pump_wayland_client((display, state), (&conn, &mut eq, &mut client), 4);

        surf.attach(Some(&buf), 0, 0);
        surf.damage_buffer(0, 0, size.0, size.1);
        surf.commit();
        pump_wayland_client((display, state), (&conn, &mut eq, &mut client), 4);

        let win_id = *state.core.window_order().last().expect("mapped window");
        set_window_csd_decoration_mode(state, win_id);
        if settle {
            settle_springs(state, 180);
        }

        Self {
            _srv: srv,
            conn,
            eq,
            client,
            surf,
            xdg,
            _toplevel: toplevel,
            _pool: pool,
            _buf: buf,
            _file: file,
            alpha_obj: None,
            sub_handles: Vec::new(),
            popup_handles: Vec::new(),
            win_id,
        }
    }

    fn set_multiplier(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        factor: u32,
    ) {
        let qh = self.eq.handle();
        let mgr = self.client.alpha_mgr.as_ref().expect("alpha_mgr").clone();
        let obj = self
            .alpha_obj
            .get_or_insert_with(|| mgr.get_surface(&self.surf, &qh, ()));
        obj.set_multiplier(factor);
        self.surf.commit();
        pump_wayland_client(
            (display, state),
            (&self.conn, &mut self.eq, &mut self.client),
            4,
        );
    }

    fn destroy_modifier(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        if let Some(obj) = self.alpha_obj.take() {
            obj.destroy();
            self.surf.commit();
            pump_wayland_client(
                (display, state),
                (&self.conn, &mut self.eq, &mut self.client),
                4,
            );
        }
    }

    fn add_subsurface(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        pos: (i32, i32),
        size: (i32, i32),
        pixels: &[u8],
    ) -> WpAlphaModifierSurfaceV1 {
        let qh = self.eq.handle();
        let memfd = memfd_create(c"kylver-alpha-sub", MemfdFlags::CLOEXEC).expect("memfd");
        let mut file = std::fs::File::from(memfd);
        file.write_all(pixels).expect("write shm");
        let pool = self.client.shm.as_ref().expect("shm").create_pool(
            file.as_fd(),
            pixels.len() as i32,
            &qh,
            (),
        );
        let buf = pool.create_buffer(0, size.0, size.1, size.0 * 4, ShmFormat::Argb8888, &qh, ());
        let sub_surf = self
            .client
            .compositor
            .as_ref()
            .expect("comp")
            .create_surface(&qh, ());
        let sub = self
            .client
            .subcompositor
            .as_ref()
            .expect("subcomp")
            .get_subsurface(&sub_surf, &self.surf, &qh, ());
        sub.set_desync();
        sub.set_position(pos.0, pos.1);
        let alpha = self
            .client
            .alpha_mgr
            .as_ref()
            .expect("alpha_mgr")
            .get_surface(&sub_surf, &qh, ());
        sub_surf.attach(Some(&buf), 0, 0);
        sub_surf.damage_buffer(0, 0, size.0, size.1);
        sub_surf.commit();
        self.surf.commit();
        pump_wayland_client(
            (display, state),
            (&self.conn, &mut self.eq, &mut self.client),
            4,
        );
        self.sub_handles.push((sub_surf, sub, pool, buf, file));
        alpha
    }

    fn set_subsurface_multiplier(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        idx: usize,
        alpha: &WpAlphaModifierSurfaceV1,
        factor: u32,
    ) {
        alpha.set_multiplier(factor);
        self.sub_handles[idx].0.commit();
        pump_wayland_client(
            (display, state),
            (&self.conn, &mut self.eq, &mut self.client),
            4,
        );
    }

    fn add_popup(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        size: (i32, i32),
        pixels: &[u8],
    ) -> WpAlphaModifierSurfaceV1 {
        let qh = self.eq.handle();
        let memfd = memfd_create(c"kylver-alpha-popup", MemfdFlags::CLOEXEC).expect("memfd");
        let mut file = std::fs::File::from(memfd);
        file.write_all(pixels).expect("write shm");
        let pool = self.client.shm.as_ref().expect("shm").create_pool(
            file.as_fd(),
            pixels.len() as i32,
            &qh,
            (),
        );
        let buf = pool.create_buffer(0, size.0, size.1, size.0 * 4, ShmFormat::Argb8888, &qh, ());
        let psurf = self
            .client
            .compositor
            .as_ref()
            .expect("comp")
            .create_surface(&qh, ());
        let pxdg = self
            .client
            .wm_base
            .as_ref()
            .expect("wm")
            .get_xdg_surface(&psurf, &qh, ());
        let pos = self
            .client
            .wm_base
            .as_ref()
            .expect("wm")
            .create_positioner(&qh, ());
        pos.set_size(size.0, size.1);
        pos.set_anchor_rect(10, 10, 10, 10);
        let popup = pxdg.get_popup(Some(&self.xdg), &pos, &qh, ());
        psurf.commit();
        pump_wayland_client(
            (display, state),
            (&self.conn, &mut self.eq, &mut self.client),
            4,
        );

        let alpha = self
            .client
            .alpha_mgr
            .as_ref()
            .expect("alpha_mgr")
            .get_surface(&psurf, &qh, ());
        psurf.attach(Some(&buf), 0, 0);
        psurf.damage_buffer(0, 0, size.0, size.1);
        psurf.commit();
        pump_wayland_client(
            (display, state),
            (&self.conn, &mut self.eq, &mut self.client),
            4,
        );
        self.popup_handles
            .push((psurf, pxdg, popup, pool, buf, file));
        alpha
    }

    fn set_popup_multiplier(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        idx: usize,
        alpha: &WpAlphaModifierSurfaceV1,
        factor: u32,
    ) {
        alpha.set_multiplier(factor);
        self.popup_handles[idx].0.commit();
        pump_wayland_client(
            (display, state),
            (&self.conn, &mut self.eq, &mut self.client),
            4,
        );
    }
}

fn new_red_state(display: &mut Display<KylverState>, dims: (u32, u32)) -> KylverState {
    let mut tokens = SemanticTokens::dark_default();
    tokens.surface.base = Rgba::from_rgb8(240, 0, 0);
    tokens.space.inner_gap = 0.0;
    tokens.space.outer_gap = 0.0;
    tokens.transparency.backdrop_blur = 0.0;
    tokens.transparency.frosted_glass = false;
    tokens.effects.shadow_blur = 0.0;
    tokens.border.base = Rgba::from_rgba8(0, 0, 0, 0);
    tokens.border.accent = Rgba::from_rgba8(0, 0, 0, 0);
    tokens.roundness = 0.0;

    KylverState::new_with_theme_store(
        display.handle(),
        "kylver-alpha-scene-test".to_owned(),
        Size::new(dims.0 as i32, dims.1 as i32),
        true,
        None,
        None,
        None,
        ThemeStore::new(tokens),
    )
    .expect("state")
}

fn assert_approx_rgb(actual: [u8; 4], expected: [u8; 3], tol: i32, label: &str) {
    for c in 0..3 {
        let diff = (i32::from(actual[c]) - i32::from(expected[c])).abs();
        assert!(
            diff <= tol,
            "{label}: channel {c} expected ~{} got {actual:?}",
            expected[c]
        );
    }
}

#[test]
fn gpu_scene_multiplies_argb_and_xrgb_windows_and_respects_rule_precedence() {
    let _gpu = scene_gpu_guard();
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = new_red_state(&mut display, DIMS);
    let blue_argb = argb_solid((DIMS.0 as i32, DIMS.1 as i32), [255, 0, 0, 255]);
    let mut win = AlphaWindow::spawn(
        &mut display,
        &mut state,
        "alpha-argb",
        (DIMS.0 as i32, DIMS.1 as i32),
        ShmFormat::Argb8888,
        &blue_argb,
    );

    let ctx = VulkanHostContext::new().expect("ctx");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("scene_host");

    // 50% ARGB window over solid red (240, 0, 0).
    win.set_multiplier(&mut display, &mut state, 0x8000_0000);
    let (_, rgba_half) = render_frame_readback(&mut scene_host, &mut state, &mut panel_host, DIMS);
    assert_approx_rgb(
        pixel_at(&rgba_half, DIMS.0, 160, 100),
        [120, 0, 128],
        8,
        "argb 0.5",
    );

    // 0% ARGB window reveals red backdrop completely.
    win.set_multiplier(&mut display, &mut state, 0);
    let (_, rgba_zero) = render_frame_readback(&mut scene_host, &mut state, &mut panel_host, DIMS);
    assert_approx_rgb(
        pixel_at(&rgba_zero, DIMS.0, 160, 100),
        [240, 0, 0],
        6,
        "argb 0.0",
    );

    // Compositor opacity rule (1.0) overrides client 0.25 multiplier.
    win.set_multiplier(&mut display, &mut state, 0x4000_0000);
    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "comp-opaque",
        "alpha-argb",
        TransparencyRuleSection {
            mode: Some(TransparencyMode::Compositor),
            opacity: Some(1.0),
            unfocused_multiplier: Some(1.0),
            blur: None,
            fullscreen_exempt: true,
        },
    )]));
    let (_, rgba_rule_1) =
        render_frame_readback(&mut scene_host, &mut state, &mut panel_host, DIMS);
    assert_approx_rgb(
        pixel_at(&rgba_rule_1, DIMS.0, 160, 100),
        [0, 0, 255],
        6,
        "compositor rule 1.0 overrides 0.25",
    );

    // Compositor opacity rule (0.75) overrides client 0.25 multiplier (must be ~0.75, not 0.19).
    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "comp-75",
        "alpha-argb",
        TransparencyRuleSection {
            mode: Some(TransparencyMode::Compositor),
            opacity: Some(0.75),
            unfocused_multiplier: Some(1.0),
            blur: None,
            fullscreen_exempt: true,
        },
    )]));
    let (_, rgba_rule_75) =
        render_frame_readback(&mut scene_host, &mut state, &mut panel_host, DIMS);
    assert_approx_rgb(
        pixel_at(&rgba_rule_75, DIMS.0, 160, 100),
        [60, 0, 191],
        8,
        "compositor rule 0.75 overrides 0.25",
    );

    // Native rule mode lets client 0.5 apply cleanly.
    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "native-mode",
        "alpha-argb",
        TransparencyRuleSection {
            mode: Some(TransparencyMode::Native),
            opacity: None,
            unfocused_multiplier: None,
            blur: None,
            fullscreen_exempt: true,
        },
    )]));
    win.set_multiplier(&mut display, &mut state, 0x8000_0000);
    let (_, rgba_native) =
        render_frame_readback(&mut scene_host, &mut state, &mut panel_host, DIMS);
    assert_approx_rgb(
        pixel_at(&rgba_native, DIMS.0, 160, 100),
        [120, 0, 128],
        8,
        "native mode lets client 0.5 apply",
    );

    // XRGB8888 buffer (0x00 in alpha/X byte!) still multiplies by alpha modifier over red backdrop.
    drop(win);
    let mut xrgb_display: Display<KylverState> = Display::new().expect("display");
    let mut xrgb_state = new_red_state(&mut xrgb_display, DIMS);
    let blue_xrgb = argb_solid((DIMS.0 as i32, DIMS.1 as i32), [255, 0, 0, 0]);
    let mut xrgb_win = AlphaWindow::spawn(
        &mut xrgb_display,
        &mut xrgb_state,
        "alpha-xrgb",
        (DIMS.0 as i32, DIMS.1 as i32),
        ShmFormat::Xrgb8888,
        &blue_xrgb,
    );
    xrgb_win.set_multiplier(&mut xrgb_display, &mut xrgb_state, 0x8000_0000);
    let (_, rgba_xrgb) =
        render_frame_readback(&mut scene_host, &mut xrgb_state, &mut panel_host, DIMS);
    assert_approx_rgb(
        pixel_at(&rgba_xrgb, DIMS.0, 160, 100),
        [120, 0, 128],
        8,
        "xrgb8888 with 0x00 alpha byte multiplied by 0.5",
    );
}

#[test]
fn gpu_scene_multiplies_subsurfaces_popups_and_animations_independently() {
    let _gpu = scene_gpu_guard();
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = new_red_state(&mut display, DIMS);
    let blue = argb_solid((DIMS.0 as i32, DIMS.1 as i32), [255, 0, 0, 255]);
    let green = argb_solid((80, 80), [0, 255, 0, 255]);
    let yellow = argb_solid((60, 60), [0, 255, 255, 255]);

    let mut win = AlphaWindow::spawn(
        &mut display,
        &mut state,
        "alpha-tree",
        (DIMS.0 as i32, DIMS.1 as i32),
        ShmFormat::Argb8888,
        &blue,
    );
    let sub_alpha = win.add_subsurface(&mut display, &mut state, (180, 40), (80, 80), &green);
    let popup_alpha = win.add_popup(&mut display, &mut state, (60, 60), &yellow);

    let ctx = VulkanHostContext::new().expect("ctx");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("scene_host");

    // Root 0.0 does not attenuate subsurface (1.0) or popup (1.0).
    win.set_multiplier(&mut display, &mut state, 0);
    let (_, rgba1) = render_frame_readback(&mut scene_host, &mut state, &mut panel_host, DIMS);
    assert_approx_rgb(
        pixel_at(&rgba1, DIMS.0, 120, 160),
        [240, 0, 0],
        6,
        "root 0.0",
    );
    assert_approx_rgb(
        pixel_at(&rgba1, DIMS.0, 220, 80),
        [0, 255, 0],
        6,
        "subsurface stays opaque",
    );
    assert_approx_rgb(
        pixel_at(&rgba1, DIMS.0, 30, 30),
        [255, 255, 0],
        6,
        "popup stays opaque",
    );

    // Subsurface 0.5 and popup 0.5 multiply over red backdrop independently.
    win.set_subsurface_multiplier(&mut display, &mut state, 0, &sub_alpha, 0x8000_0000);
    win.set_popup_multiplier(&mut display, &mut state, 0, &popup_alpha, 0x8000_0000);
    let (_, rgba2) = render_frame_readback(&mut scene_host, &mut state, &mut panel_host, DIMS);
    assert_approx_rgb(
        pixel_at(&rgba2, DIMS.0, 220, 80),
        [120, 128, 0],
        8,
        "subsurface 0.5 over red",
    );
    assert_approx_rgb(
        pixel_at(&rgba2, DIMS.0, 30, 30),
        [248, 128, 0],
        8,
        "popup 0.5 over red",
    );

    // Compositor window opacity rule overrides root AND subsurface, but popup still multiplies.
    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "rule-tree",
        "alpha-tree",
        TransparencyRuleSection {
            mode: Some(TransparencyMode::Compositor),
            opacity: Some(1.0),
            unfocused_multiplier: Some(1.0),
            blur: None,
            fullscreen_exempt: true,
        },
    )]));
    let (_, rgba3) = render_frame_readback(&mut scene_host, &mut state, &mut panel_host, DIMS);
    assert_approx_rgb(
        pixel_at(&rgba3, DIMS.0, 120, 160),
        [0, 0, 255],
        6,
        "ruled root forced opaque",
    );
    assert_approx_rgb(
        pixel_at(&rgba3, DIMS.0, 220, 80),
        [0, 255, 0],
        6,
        "ruled subsurface forced opaque",
    );
    assert_approx_rgb(
        pixel_at(&rgba3, DIMS.0, 30, 30),
        [128, 128, 128],
        8,
        "popup over ruled window still multiplies by 0.5",
    );

    // Clear state and verify a real mid-flight compositor fade animation multiplies with client alpha.
    drop(win);
    let mut fade_display: Display<KylverState> = Display::new().expect("display");
    let mut fade_state = new_red_state(&mut fade_display, DIMS);
    let mut fade_win = AlphaWindow::spawn_with_settle(
        &mut fade_display,
        &mut fade_state,
        "alpha-fade",
        (DIMS.0 as i32, DIMS.1 as i32),
        ShmFormat::Argb8888,
        &blue,
        false,
    );
    let mut pose_op = 0.0_f32;
    for _ in 0..30 {
        let _ = fade_state
            .reconciler
            .reconcile(&fade_state.core, 1.0 / 60.0);
        pose_op = fade_state
            .reconciler
            .visual_pose(fade_win.win_id)
            .map_or(0.0, |p| p.opacity);
        if pose_op >= 0.45 {
            break;
        }
    }
    assert!(
        (0.35..0.95).contains(&pose_op),
        "expected mid-flight fade opacity, got {pose_op}"
    );
    let (_, rgba_fade_1) =
        render_frame_readback(&mut scene_host, &mut fade_state, &mut panel_host, DIMS);
    let expected_1 = [
        (240.0 * (1.0 - pose_op)).round() as u8,
        0,
        (255.0 * pose_op).round() as u8,
    ];
    assert_approx_rgb(
        pixel_at(&rgba_fade_1, DIMS.0, 160, 100),
        expected_1,
        10,
        "mid-flight fade * client alpha 1.0",
    );

    fade_win.set_multiplier(&mut fade_display, &mut fade_state, 0x8000_0000);
    let (_, rgba_fade_half) =
        render_frame_readback(&mut scene_host, &mut fade_state, &mut panel_host, DIMS);
    let eff = pose_op * 0.5;
    let expected_half = [
        (240.0 * (1.0 - eff)).round() as u8,
        0,
        (255.0 * eff).round() as u8,
    ];
    assert_approx_rgb(
        pixel_at(&rgba_fade_half, DIMS.0, 160, 100),
        expected_half,
        10,
        "mid-flight fade * client alpha 0.5",
    );
}

fn find_alpha_modifier_global(display: &mut Display<KylverState>, state: &mut KylverState) -> u32 {
    let (s_sock, c_sock) = UnixStream::pair().expect("socketpair");
    let _srv = display
        .handle()
        .insert_client(s_sock, Arc::new(ClientState::default()))
        .expect("insert");
    let conn = Connection::from_socket(c_sock).expect("conn");
    let mut eq = conn.new_event_queue::<GlobalProbe>();
    let mut probe = GlobalProbe::default();
    let _reg = conn.display().get_registry(&eq.handle(), ());
    for _ in 0..4 {
        let _ = conn.flush();
        let _ = display.dispatch_clients(state);
        let _ = display.flush_clients();
        if let Some(g) = conn.prepare_read() {
            let _ = g.read();
        }
        let _ = eq.dispatch_pending(&mut probe);
    }
    probe.alpha_global.expect("wp_alpha_modifier_v1 global")
}

#[derive(Default)]
struct GlobalProbe {
    alpha_global: Option<u32>,
}

impl wayland_client::Dispatch<WlRegistry, ()> for GlobalProbe {
    fn event(
        state: &mut Self,
        _: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
            && interface == "wp_alpha_modifier_v1"
        {
            state.alpha_global = Some(name);
        }
    }
}

#[test]
fn layer_surface_alpha_modifier_updates_blocker_opacity_and_damage_hash() {
    use smithay::reexports::wayland_protocols::wp::alpha_modifier::v1::server::{
        wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1 as ServerAlphaSurf,
        wp_alpha_modifier_v1::WpAlphaModifierV1 as ServerAlphaMgr,
    };

    struct NoopObj;
    impl ObjectData for NoopObj {
        fn event(
            self: Arc<Self>,
            _: &wayland_client::backend::Backend,
            _: Message<ClientObjectId, std::os::unix::io::OwnedFd>,
        ) -> Option<Arc<dyn ObjectData>> {
            None
        }
        fn destroyed(&self, _: ClientObjectId) {}
    }

    let (mut display, mut state) =
        super::super::layer_surfaces::test_helpers::make_state(Size::new(640, 480));
    let alpha_name = find_alpha_modifier_global(&mut display, &mut state);
    let out_id = state.core.focused_output();
    let mut lc = TestLayerClient::connect(&mut display, &mut state);
    let (layer_wl, _ls_id, layer_id) =
        lc.create_mapped_layer(&mut display, &mut state, 3, "alpha-ov", (200, 60), 0);

    let caps = super::lock_and_ime::unscaled_scanout_caps((640, 480));

    let mut blockers_opaque = Vec::new();
    push_layer_surface_blockers(&state, out_id, false, &caps, &mut blockers_opaque);
    assert_eq!(blockers_opaque[0].opacity_u8, u8::MAX);

    let reg = lc.globals.registry.as_ref().expect("registry");
    let mgr_id = lc
        .conn
        .backend()
        .send_request(
            Message {
                sender_id: reg.id(),
                opcode: 0,
                args: vec![
                    Argument::Uint(alpha_name),
                    Argument::Str(Some(Box::new(
                        CString::new("wp_alpha_modifier_v1").expect("cstr"),
                    ))),
                    Argument::Uint(1),
                    Argument::NewId(ClientObjectId::null()),
                ]
                .into(),
            },
            Some(Arc::new(NoopObj)),
            Some((ServerAlphaMgr::interface(), 1)),
        )
        .expect("bind wp_alpha_modifier_v1");
    let alpha_id = lc
        .conn
        .backend()
        .send_request(
            Message {
                sender_id: mgr_id,
                opcode: 1,
                args: vec![
                    Argument::NewId(ClientObjectId::null()),
                    Argument::Object(layer_wl.id()),
                ]
                .into(),
            },
            Some(Arc::new(NoopObj)),
            Some((ServerAlphaSurf::interface(), 1)),
        )
        .expect("get_surface");
    let send_set_mult = |lc: &TestLayerClient, factor: u32| {
        lc.conn
            .backend()
            .send_request(
                Message {
                    sender_id: alpha_id.clone(),
                    opcode: 1,
                    args: vec![Argument::Uint(factor)].into(),
                },
                None,
                None,
            )
            .expect("set_multiplier");
    };

    let server_layer_wl = state
        .layer_shell
        .record(layer_id)
        .expect("record")
        .wl_surface
        .clone();
    let mut synced = SyncedSurfaceBuffers::default();
    synced.surfaces.insert(
        server_layer_wl.id(),
        ResolvedSurfaceBuffer {
            texture_key: kylver_gpu::SceneTextureKey::ShmBuffer(kylver_gpu::ClientBufferId(77)),
            buffer_id: Some(kylver_gpu::ClientBufferId(77)),
            buffer_size: (200, 60),
            surface_size: (200, 60),
            src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
            commit: None,
            is_dmabuf: false,
            dmabuf_format: None,
            buffer_transform: OutputTransform::Normal,
            is_opaque: true,
            single_pixel_u32: None,
            held_buffer: None,
        },
    );
    let spec = OutputRenderTargetSpec {
        output_id: out_id,
        logical_rect: Rect::new(0.0, 0.0, 640.0, 480.0),
        physical_size: (640, 480),
        scale: 1.0,
        transform: OutputTransform::Normal,
        mirror_source: None,
        target_encoding: kylver_gpu::OutputTargetEncoding::SdrSrgb,
        hdr_swap_rb: false,
        color_matrix: None,
    };
    let hdr_ctx = OutputHdrFrameState::resolve(&state, spec, false);
    let ctx = VulkanHostContext::new().expect("ctx");
    let panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let tracker = OutputDamageTracker::new();
    let ssd_metrics = SsdMetrics::from_tokens(&SemanticTokens::default());
    let snap = |state: &KylverState| {
        build_output_damage_snapshot(&DamageSnapshotInput {
            tracker: &tracker,
            state,
            panel_host: &panel_host,
            synced: &synced,
            ordered_windows: &[],
            window_ssd_specs: &HashMap::new(),
            window_decorations: &HashMap::new(),
            deco_view_ids: &HashMap::new(),
            deco_content_revs: &HashMap::new(),
            panel_specs: &[],
            ssd_metrics: &ssd_metrics,
            spec,
            src_origin: (0.0, 0.0),
            src_logical_size: [640.0, 480.0],
            scene_phys_size: (640, 480),
            scene_scale: 1.0,
            scene_transform: OutputTransform::Normal,
            px_per_logical: (1.0, 1.0),
            multi_output: false,
            scene_output_id: out_id,
            target_workspace: 1,
            theme_revision: 1,
            wallpaper_generations: [None, None],
            has_fullscreen: false,
            active_color_matrix: None,
            force_full_frame: false,
            software_cursor_metrics: None,
            ssd_hover_cursor: SsdCursorIcon::Default,
            overview_active: false,
            isolating_window: false,
            is_workspace_sliding: false,
            hdr_ctx: &hdr_ctx,
        })
    };
    let layer_hash = |s: &crate::backend::damage::OutputSceneSnapshot| {
        s.elements
            .iter()
            .find(|e| matches!(e.key, DamageElementKey::LayerSurface { layer_id: id, .. } if id == layer_id.0))
            .expect("layer element")
            .state_hash
    };
    let hash_before = layer_hash(&snap(&state));

    send_set_mult(&lc, 0x8000_0000);
    layer_wl.commit();
    lc.pump(&mut display, &mut state);

    let mut blockers_half = Vec::new();
    push_layer_surface_blockers(&state, out_id, false, &caps, &mut blockers_half);
    assert!(blockers_half[0].opacity_u8 > 0 && blockers_half[0].opacity_u8 < u8::MAX);
    assert_ne!(hash_before, layer_hash(&snap(&state)));

    send_set_mult(&lc, 0);
    layer_wl.commit();
    lc.pump(&mut display, &mut state);
    let mut blockers_zero = Vec::new();
    push_layer_surface_blockers(&state, out_id, false, &caps, &mut blockers_zero);
    assert_eq!(blockers_zero[0].opacity_u8, 0);
}

#[test]
fn damage_snapshot_and_scanout_track_alpha_modifier_and_rule_override() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = new_red_state(&mut display, DIMS);
    let pixels = argb_solid((100, 80), [255, 0, 0, 255]);
    let mut win = AlphaWindow::spawn(
        &mut display,
        &mut state,
        "alpha-dmg",
        (100, 80),
        ShmFormat::Argb8888,
        &pixels,
    );
    let sub_pixels = argb_solid((30, 30), [0, 255, 0, 255]);
    let sub_alpha = win.add_subsurface(&mut display, &mut state, (10, 10), (30, 30), &sub_pixels);
    let popup_pixels = argb_solid((40, 40), [0, 0, 255, 255]);
    let popup_alpha = win.add_popup(&mut display, &mut state, (40, 40), &popup_pixels);

    let wl_root = state
        .windows
        .get(&win.win_id)
        .expect("window")
        .wl_surface()
        .expect("wl");
    let mut synced = SyncedSurfaceBuffers::default();
    let mut next_id = 1_u64;
    for (surf, _) in collect_surface_tree_back_to_front(&wl_root, (0, 0)) {
        synced.surfaces.insert(
            surf.id(),
            ResolvedSurfaceBuffer {
                texture_key: kylver_gpu::SceneTextureKey::ShmBuffer(kylver_gpu::ClientBufferId(
                    next_id,
                )),
                buffer_id: Some(kylver_gpu::ClientBufferId(next_id)),
                buffer_size: (100, 80),
                surface_size: (100, 80),
                src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
                commit: None,
                is_dmabuf: false,
                dmabuf_format: None,
                buffer_transform: OutputTransform::Normal,
                is_opaque: true,
                single_pixel_u32: None,
                held_buffer: None,
            },
        );
        next_id += 1;
    }
    for (popup, _) in smithay::desktop::PopupManager::popups_for_surface(&wl_root) {
        let ps = popup.wl_surface();
        synced.surfaces.insert(
            ps.id(),
            ResolvedSurfaceBuffer {
                texture_key: kylver_gpu::SceneTextureKey::ShmBuffer(kylver_gpu::ClientBufferId(
                    next_id,
                )),
                buffer_id: Some(kylver_gpu::ClientBufferId(next_id)),
                buffer_size: (40, 40),
                surface_size: (40, 40),
                src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
                commit: None,
                is_dmabuf: false,
                dmabuf_format: None,
                buffer_transform: OutputTransform::Normal,
                is_opaque: true,
                single_pixel_u32: None,
                held_buffer: None,
            },
        );
        next_id += 1;
    }

    let out_id = state.core.focused_output();
    let spec = OutputRenderTargetSpec {
        output_id: out_id,
        logical_rect: Rect::new(0.0, 0.0, DIMS.0 as f32, DIMS.1 as f32),
        physical_size: DIMS,
        scale: 1.0,
        transform: OutputTransform::Normal,
        mirror_source: None,
        target_encoding: kylver_gpu::OutputTargetEncoding::SdrSrgb,
        hdr_swap_rb: false,
        color_matrix: None,
    };
    let hdr_ctx = OutputHdrFrameState::resolve(&state, spec, false);
    let ctx = VulkanHostContext::new().expect("ctx");
    let panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let tracker = OutputDamageTracker::new();
    let ssd_metrics = SsdMetrics::from_tokens(&SemanticTokens::default());

    let snap = |state: &KylverState| {
        let mut ordered = Vec::new();
        let mut seen = std::collections::HashSet::new();
        collect_visible_windows_for_output_into(
            state,
            VisibleWindowQuery {
                output_id: out_id,
                target_workspace: state.core.active_workspace_on(out_id),
                logical_origin: (0.0, 0.0),
                only_window: None,
            },
            &mut ordered,
            &mut seen,
        );
        build_output_damage_snapshot(&DamageSnapshotInput {
            tracker: &tracker,
            state,
            panel_host: &panel_host,
            synced: &synced,
            ordered_windows: &ordered,
            window_ssd_specs: &HashMap::new(),
            window_decorations: &HashMap::new(),
            deco_view_ids: &HashMap::new(),
            deco_content_revs: &HashMap::new(),
            panel_specs: &[],
            ssd_metrics: &ssd_metrics,
            spec,
            src_origin: (0.0, 0.0),
            src_logical_size: [DIMS.0 as f32, DIMS.1 as f32],
            scene_phys_size: DIMS,
            scene_scale: 1.0,
            scene_transform: OutputTransform::Normal,
            px_per_logical: (1.0, 1.0),
            multi_output: false,
            scene_output_id: out_id,
            target_workspace: 1,
            theme_revision: 1,
            wallpaper_generations: [None, None],
            has_fullscreen: false,
            active_color_matrix: None,
            force_full_frame: false,
            software_cursor_metrics: None,
            ssd_hover_cursor: SsdCursorIcon::Default,
            overview_active: false,
            isolating_window: false,
            is_workspace_sliding: false,
            hdr_ctx: &hdr_ctx,
        })
    };

    let target_win_id = win.win_id.0;
    let win_hash = |s: &crate::backend::damage::OutputSceneSnapshot| {
        s.elements
            .iter()
            .find(|e| matches!(e.key, DamageElementKey::WindowSurface { window_id, .. } if window_id == target_win_id))
            .expect("win element")
            .state_hash
    };
    let popup_hash = |s: &crate::backend::damage::OutputSceneSnapshot| {
        s.elements
            .iter()
            .find(|e| matches!(e.key, DamageElementKey::PopupSurface(_)))
            .expect("popup element")
            .state_hash
    };

    let s0 = snap(&state);
    assert_eq!(
        resolve_scanout_window_opacity(&state, win.win_id, 1.0, true),
        (1.0, true)
    );

    // Subsurface alpha < 1.0 blocks scanout even when root alpha == 1.0.
    win.set_subsurface_multiplier(&mut display, &mut state, 0, &sub_alpha, 0x8000_0000);
    assert_eq!(
        resolve_scanout_window_opacity(&state, win.win_id, 1.0, true),
        (1.0, false)
    );
    win.set_subsurface_multiplier(&mut display, &mut state, 0, &sub_alpha, u32::MAX);
    assert_eq!(
        resolve_scanout_window_opacity(&state, win.win_id, 1.0, true),
        (1.0, true)
    );

    // Root alpha multiplier changes damage hash and blocks scanout.
    win.set_multiplier(&mut display, &mut state, 0x8000_0000);
    let s1 = snap(&state);
    assert_ne!(win_hash(&s0), win_hash(&s1));
    let (op, opaque) = resolve_scanout_window_opacity(&state, win.win_id, 1.0, true);
    assert!((op - 0.5).abs() < 1e-6);
    assert!(!opaque);

    // Near-1.0 multiplier still marks is_opaque = false.
    win.set_multiplier(&mut display, &mut state, 0xFFFF_F000);
    let (op_near, opaque_near) = resolve_scanout_window_opacity(&state, win.win_id, 1.0, true);
    assert!(op_near < 1.0);
    assert!(!opaque_near);

    // Popup multiplier changes popup damage hash.
    win.set_popup_multiplier(&mut display, &mut state, 0, &popup_alpha, 0x8000_0000);
    let s2 = snap(&state);
    assert_ne!(popup_hash(&s1), popup_hash(&s2));

    // Compositor opacity rule (1.0) overrides client alpha in both damage hash and scanout.
    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "rule-dmg-opaque",
        "alpha-dmg",
        TransparencyRuleSection {
            mode: Some(TransparencyMode::Compositor),
            opacity: Some(1.0),
            unfocused_multiplier: Some(1.0),
            blur: None,
            fullscreen_exempt: true,
        },
    )]));
    let s3 = snap(&state);
    win.set_multiplier(&mut display, &mut state, 0x4000_0000);
    let s4 = snap(&state);
    assert_eq!(win_hash(&s3), win_hash(&s4));
    assert_eq!(
        resolve_scanout_window_opacity(&state, win.win_id, 1.0, true),
        (1.0, true)
    );

    // Removing rule and destroying modifier resets scanout eligibility to opaque.
    state.set_rules_store(WindowRuleStore::in_memory(Vec::new()));
    let (op_unruled, opaque_unruled) =
        resolve_scanout_window_opacity(&state, win.win_id, 1.0, true);
    assert!((op_unruled - 0.25).abs() < 1e-4);
    assert!(!opaque_unruled);
    win.destroy_modifier(&mut display, &mut state);
    assert_eq!(
        resolve_scanout_window_opacity(&state, win.win_id, 1.0, true),
        (1.0, true)
    );
}
