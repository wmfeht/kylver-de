// SPDX-License-Identifier: MIT

use std::{io::Write as _, os::fd::AsFd as _};

use kylver_core::{Action, Rect, Size};
use kylver_gpu::{MemfdPanelHost, OutputTransform, VulkanHostContext};
use kylver_tokens::{ThemeStore, TransparencyMode, TransparencyRuleSection, WindowRuleStore};
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::{
    Proxy,
    protocol::{wl_region::WlRegion, wl_shm::Format as ShmFormat},
};
use wayland_protocols::{
    ext::background_effect::v1::client::{
        ext_background_effect_manager_v1::{self, ExtBackgroundEffectManagerV1},
        ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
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
        layer_surfaces::test_helpers::TestLayerClient,
        scanout::resolve_scanout_window_opacity,
        types::{
            CLIENT_BACKDROP_ID_BIT, OutputRenderTargetSpec, ResolvedSurfaceBuffer,
            SyncedSurfaceBuffers,
        },
        window_layout::{VisibleWindowQuery, collect_visible_windows_for_output_into},
    },
};
use crate::ssd_input::SsdCursorIcon;

const DIMS: (u32, u32) = (320, 200);

#[derive(Default)]
struct BgXdgClient {
    compositor: Option<WlCompositor>,
    shm: Option<ClientWlShm>,
    wm_base: Option<XdgWmBase>,
    bg_mgr: Option<ExtBackgroundEffectManagerV1>,
}

impl wayland_client::Dispatch<WlRegistry, ()> for BgXdgClient {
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
                "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
                "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
                "ext_background_effect_manager_v1" => {
                    state.bg_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl wayland_client::Dispatch<XdgSurface, ()> for BgXdgClient {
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

impl wayland_client::Dispatch<ExtBackgroundEffectManagerV1, ()> for BgXdgClient {
    fn event(
        _: &mut Self,
        _: &ExtBackgroundEffectManagerV1,
        _: ext_background_effect_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(BgXdgClient: ignore WlCompositor);
delegate_noop!(BgXdgClient: ignore WlRegion);
delegate_noop!(BgXdgClient: ignore ClientWlShm);
delegate_noop!(BgXdgClient: ignore ClientWlShmPool);
delegate_noop!(BgXdgClient: ignore ClientWlBuffer);
delegate_noop!(BgXdgClient: ignore WlSurface);
delegate_noop!(BgXdgClient: ignore XdgWmBase);
delegate_noop!(BgXdgClient: ignore XdgToplevel);
delegate_noop!(BgXdgClient: ignore XdgPositioner);
delegate_noop!(BgXdgClient: ignore XdgPopup);
delegate_noop!(BgXdgClient: ignore ExtBackgroundEffectSurfaceV1);

fn configure_theme(state: &mut KylverState, frosted: bool, blur_px: f32) {
    let mut tokens = SemanticTokens::dark_default();
    tokens.space.inner_gap = 0.0;
    tokens.space.outer_gap = 0.0;
    tokens.effects.shadow_blur = 0.0;
    tokens.border.base = Rgba::from_rgba8(0, 0, 0, 0);
    tokens.border.accent = Rgba::from_rgba8(0, 0, 0, 0);
    tokens.roundness = 0.0;
    tokens.transparency.enabled = Some(true);
    tokens.transparency.frosted_glass = frosted;
    tokens.transparency.backdrop_blur = blur_px;
    state.theme_store = ThemeStore::new(tokens);
}

fn make_split_wallpaper(dir: &tempfile::TempDir) -> String {
    let path = dir.path().join("split.png");
    let img = image::RgbaImage::from_fn(DIMS.0, DIMS.1, |x, _| {
        if x < DIMS.0 / 2 {
            image::Rgba([0, 255, 0, 255])
        } else {
            image::Rgba([0, 0, 255, 255])
        }
    });
    img.save(&path).expect("save wallpaper");
    path.to_string_lossy().into_owned()
}

fn attach_wallpaper(state: &mut KylverState, scene: &mut StageBSceneHost, wp_path: String) {
    let mut tokens = state.theme_store.snapshot().tokens.clone();
    tokens.wallpaper = Some(wp_path);
    state.theme_store = ThemeStore::new(tokens);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let _ = scene.sync_wallpaper(state);
    while scene.has_active_wallpaper_animation() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
        let _ = scene.sync_wallpaper(state);
    }
}

fn force_csd(state: &KylverState, win_id: WindowId) {
    let Some(ManagedWindow::Wayland(tl)) = state.windows.get(&win_id) else {
        return;
    };
    with_states(tl.wl_surface(), |states| {
        if let Some(mutex) = states
            .data_map
            .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
            && let Ok(mut data) = mutex.lock()
        {
            data.current.decoration_mode = Some(
                smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode::ClientSide,
            );
        }
    });
}

struct BgTestWindow {
    _srv: smithay::reexports::wayland_server::Client,
    conn: Connection,
    eq: EventQueue<BgXdgClient>,
    client: BgXdgClient,
    surf: WlSurface,
    xdg: XdgSurface,
    _tl: XdgToplevel,
    _pool: ClientWlShmPool,
    _buf: ClientWlBuffer,
    effect: Option<ExtBackgroundEffectSurfaceV1>,
    win_id: WindowId,
    _popup_hold: Option<(
        WlSurface,
        XdgSurface,
        XdgPopup,
        ClientWlShmPool,
        ClientWlBuffer,
        ExtBackgroundEffectSurfaceV1,
    )>,
}

impl BgTestWindow {
    fn spawn(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        app_id: &str,
        size: (i32, i32),
        pixels: &[u8],
    ) -> Self {
        let (s_sock, c_sock) = UnixStream::pair().expect("socketpair");
        let srv = display
            .handle()
            .insert_client(s_sock, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(c_sock).expect("conn");
        let mut eq = conn.new_event_queue::<BgXdgClient>();
        let qh = eq.handle();
        let mut client = BgXdgClient::default();
        let _reg = conn.display().get_registry(&qh, ());
        pump_wayland_client((display, state), (&conn, &mut eq, &mut client), 6);

        let memfd = memfd_create(c"kylver-bg-scene", MemfdFlags::CLOEXEC).expect("memfd");
        let mut file = std::fs::File::from(memfd);
        file.write_all(pixels).expect("write shm");
        let pool = client.shm.as_ref().expect("shm").create_pool(
            file.as_fd(),
            pixels.len() as i32,
            &qh,
            (),
        );
        let buf = pool.create_buffer(0, size.0, size.1, size.0 * 4, ShmFormat::Argb8888, &qh, ());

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
        let tl = xdg.get_toplevel(&qh, ());
        tl.set_app_id(app_id.to_owned());
        surf.commit();
        pump_wayland_client((display, state), (&conn, &mut eq, &mut client), 4);

        surf.attach(Some(&buf), 0, 0);
        surf.damage_buffer(0, 0, size.0, size.1);
        surf.commit();
        pump_wayland_client((display, state), (&conn, &mut eq, &mut client), 6);

        let win_id = *state.core.window_order().last().expect("mapped window");
        force_csd(state, win_id);
        settle_springs(state, 180);

        Self {
            _srv: srv,
            conn,
            eq,
            client,
            surf,
            xdg,
            _tl: tl,
            _pool: pool,
            _buf: buf,
            effect: None,
            win_id,
            _popup_hold: None,
        }
    }

    fn set_blur_rects(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        adds: &[(i32, i32, i32, i32)],
        subs: &[(i32, i32, i32, i32)],
        commit: bool,
    ) {
        let qh = self.eq.handle();
        let comp = self.client.compositor.as_ref().expect("comp");
        let mgr = self.client.bg_mgr.as_ref().expect("bg_mgr");
        let effect = self
            .effect
            .get_or_insert_with(|| mgr.get_background_effect(&self.surf, &qh, ()));
        let region = comp.create_region(&qh, ());
        for &(x, y, w, h) in adds {
            region.add(x, y, w, h);
        }
        for &(x, y, w, h) in subs {
            region.subtract(x, y, w, h);
        }
        effect.set_blur_region(Some(&region));
        region.destroy();
        if commit {
            self.surf.commit();
        }
        pump_wayland_client(
            (display, state),
            (&self.conn, &mut self.eq, &mut self.client),
            6,
        );
    }

    fn clear_blur(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        if let Some(ref effect) = self.effect {
            effect.set_blur_region(None);
            self.surf.commit();
            pump_wayland_client(
                (display, state),
                (&self.conn, &mut self.eq, &mut self.client),
                6,
            );
        }
    }

    fn destroy_effect(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        commit: bool,
    ) {
        if let Some(effect) = self.effect.take() {
            effect.destroy();
            if commit {
                self.surf.commit();
            }
            pump_wayland_client(
                (display, state),
                (&self.conn, &mut self.eq, &mut self.client),
                6,
            );
        }
    }

    fn attach_popup_with_blur(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        rect: (i32, i32, i32, i32),
    ) {
        let qh = self.eq.handle();
        let comp = self.client.compositor.as_ref().expect("comp");
        let shm = self.client.shm.as_ref().expect("shm");
        let wm = self.client.wm_base.as_ref().expect("wm");
        let mgr = self.client.bg_mgr.as_ref().expect("bg_mgr");

        let pixels = argb_solid((rect.2, rect.3), [0, 0, 0, 0]);
        let memfd = memfd_create(c"kylver-bg-popup", MemfdFlags::CLOEXEC).expect("memfd");
        let mut file = std::fs::File::from(memfd);
        file.write_all(&pixels).expect("write popup");
        let pool = shm.create_pool(file.as_fd(), pixels.len() as i32, &qh, ());
        let buf = pool.create_buffer(0, rect.2, rect.3, rect.2 * 4, ShmFormat::Argb8888, &qh, ());

        let surf = comp.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surf, &qh, ());
        let pos = wm.create_positioner(&qh, ());
        pos.set_size(rect.2, rect.3);
        pos.set_anchor_rect(rect.0, rect.1, 1, 1);
        let popup = xdg.get_popup(Some(&self.xdg), &pos, &qh, ());
        let effect = mgr.get_background_effect(&surf, &qh, ());
        let region = comp.create_region(&qh, ());
        region.add(0, 0, rect.2, rect.3);
        effect.set_blur_region(Some(&region));
        region.destroy();
        surf.commit();
        pump_wayland_client(
            (display, state),
            (&self.conn, &mut self.eq, &mut self.client),
            4,
        );
        surf.attach(Some(&buf), 0, 0);
        surf.damage_buffer(0, 0, rect.2, rect.3);
        surf.commit();
        pump_wayland_client(
            (display, state),
            (&self.conn, &mut self.eq, &mut self.client),
            6,
        );
        self._popup_hold = Some((surf, xdg, popup, pool, buf, effect));
    }
}

fn new_scene_state() -> (Display<KylverState>, KylverState) {
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-bg-effect-scene".to_owned(),
        Size::new(DIMS.0 as i32, DIMS.1 as i32),
        true,
        None,
        None,
        None,
        ThemeStore::new(SemanticTokens::dark_default()),
    )
    .expect("state");
    configure_theme(&mut state, true, 20.0);
    (display, state)
}

fn is_blended_green_blue(px: [u8; 4]) -> bool {
    px[1] > 40 && px[2] > 40
}

fn is_crisp_green(px: [u8; 4]) -> bool {
    px[1] > 230 && px[2] < 20
}

fn is_crisp_blue(px: [u8; 4]) -> bool {
    px[2] > 230 && px[1] < 20
}

#[test]
fn tiled_window_blurs_only_requested_region_and_respects_cache_and_destroy() {
    let _gpu = scene_gpu_guard();
    let (mut display, mut state) = new_scene_state();
    let tmp = tempfile::tempdir().expect("tempdir");
    let wp_path = make_split_wallpaper(&tmp);
    let clear = argb_solid((DIMS.0 as i32, DIMS.1 as i32), [0, 0, 0, 0]);
    let mut win = BgTestWindow::spawn(
        &mut display,
        &mut state,
        "client-blur-tiled",
        (DIMS.0 as i32, DIMS.1 as i32),
        &clear,
    );

    let ctx = VulkanHostContext::new().expect("VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
    attach_wallpaper(&mut state, &mut scene, wp_path);

    win.set_blur_rects(&mut display, &mut state, &[(0, 0, 320, 100)], &[], true);
    let (rep1, rgba1) = render_frame_readback(&mut scene, &mut state, &mut panel_host, DIMS);
    assert!(rep1.blur_stats.blur_passes_executed >= 2);
    assert!(is_blended_green_blue(pixel_at(
        &rgba1,
        DIMS.0,
        DIMS.0 / 2,
        50
    )));
    assert!(is_crisp_green(pixel_at(
        &rgba1,
        DIMS.0,
        DIMS.0 / 2 - 2,
        160
    )));
    assert!(is_crisp_blue(pixel_at(&rgba1, DIMS.0, DIMS.0 / 2 + 2, 160)));

    let (rep2, _) = render_frame_readback(&mut scene, &mut state, &mut panel_host, DIMS);
    assert_eq!(rep2.blur_stats.blur_passes_executed, 0);
    assert!(rep2.blur_stats.backdrop_cache_hits >= 1);

    win.destroy_effect(&mut display, &mut state, false);
    let (_, rgba_before_commit) =
        render_frame_readback(&mut scene, &mut state, &mut panel_host, DIMS);
    assert!(is_blended_green_blue(pixel_at(
        &rgba_before_commit,
        DIMS.0,
        DIMS.0 / 2,
        50
    )));

    win.surf.commit();
    pump_wayland_client(
        (&mut display, &mut state),
        (&win.conn, &mut win.eq, &mut win.client),
        4,
    );
    let (rep_after, rgba_after) =
        render_frame_readback(&mut scene, &mut state, &mut panel_host, DIMS);
    assert_eq!(rep_after.blur_stats.blur_passes_executed, 0);
    assert!(is_crisp_green(pixel_at(
        &rgba_after,
        DIMS.0,
        DIMS.0 / 2 - 2,
        50
    )));
    assert!(is_crisp_blue(pixel_at(
        &rgba_after,
        DIMS.0,
        DIMS.0 / 2 + 2,
        50
    )));
}

#[test]
fn floating_window_subtracted_hole_stays_crisp_and_csd_geo_offset_aligns() {
    let _gpu = scene_gpu_guard();
    let (mut display, mut state) = new_scene_state();
    let tmp = tempfile::tempdir().expect("tempdir");
    let wp_path = make_split_wallpaper(&tmp);
    let clear = argb_solid((220, 140), [0, 0, 0, 0]);
    let mut win = BgTestWindow::spawn(
        &mut display,
        &mut state,
        "client-blur-float",
        (220, 140),
        &clear,
    );
    state.dispatch(Action::SetFloatingRect {
        id: win.win_id,
        rect: Rect::new(60.0, 40.0, 200.0, 120.0),
    });
    win.xdg.set_window_geometry(10, 10, 200, 120);
    win.set_blur_rects(
        &mut display,
        &mut state,
        &[(10, 10, 200, 120)],
        &[(70, 50, 80, 40)],
        true,
    );
    settle_springs(&mut state, 180);

    let ctx = VulkanHostContext::new().expect("VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
    attach_wallpaper(&mut state, &mut scene, wp_path);

    let (rep, rgba) = render_frame_readback(&mut scene, &mut state, &mut panel_host, DIMS);
    assert!(rep.blur_stats.blur_passes_executed >= 2);
    assert!(is_blended_green_blue(pixel_at(&rgba, DIMS.0, 160, 55)));
    assert!(is_crisp_green(pixel_at(&rgba, DIMS.0, 158, 100)));
    assert!(is_crisp_blue(pixel_at(&rgba, DIMS.0, 162, 100)));

    win.clear_blur(&mut display, &mut state);
    let (rep_clear, rgba_clear) =
        render_frame_readback(&mut scene, &mut state, &mut panel_host, DIMS);
    assert_eq!(rep_clear.blur_stats.blur_passes_executed, 0);
    assert!(is_crisp_green(pixel_at(&rgba_clear, DIMS.0, 158, 55)));
    assert!(is_crisp_blue(pixel_at(&rgba_clear, DIMS.0, 162, 55)));
}

#[test]
fn compositor_blur_rule_overrides_client_blur_without_double_blur() {
    let _gpu = scene_gpu_guard();
    let (mut display, mut state) = new_scene_state();
    let tmp = tempfile::tempdir().expect("tempdir");
    let wp_path = make_split_wallpaper(&tmp);
    let clear = argb_solid((DIMS.0 as i32, DIMS.1 as i32), [0, 0, 0, 0]);
    let mut win = BgTestWindow::spawn(
        &mut display,
        &mut state,
        "ruled-app",
        (DIMS.0 as i32, DIMS.1 as i32),
        &clear,
    );
    win.set_blur_rects(&mut display, &mut state, &[(0, 0, 320, 100)], &[], true);

    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "rule-blur-on",
        "ruled-app",
        TransparencyRuleSection {
            mode: Some(TransparencyMode::Native),
            opacity: None,
            unfocused_multiplier: None,
            blur: Some(true),
            fullscreen_exempt: true,
        },
    )]));

    let ctx = VulkanHostContext::new().expect("VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
    attach_wallpaper(&mut state, &mut scene, wp_path);

    let (rep_on, rgba_on) = render_frame_readback(&mut scene, &mut state, &mut panel_host, DIMS);
    assert_eq!(rep_on.blur_stats.blur_passes_executed, 2);
    assert!(is_blended_green_blue(pixel_at(
        &rgba_on,
        DIMS.0,
        DIMS.0 / 2,
        160
    )));
    assert!(
        scene
            .backdrop_blur
            .retain_cached_panels(|k| (k.panel_id & CLIENT_BACKDROP_ID_BIT) == 0)
            .is_empty()
    );

    let (op, opaque) = resolve_scanout_window_opacity(&state, win.win_id, 1.0, true);
    assert_eq!(op.to_bits(), 1.0_f32.to_bits());
    assert!(!opaque);

    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "rule-blur-off",
        "ruled-app",
        TransparencyRuleSection {
            mode: Some(TransparencyMode::Native),
            opacity: None,
            unfocused_multiplier: None,
            blur: Some(false),
            fullscreen_exempt: true,
        },
    )]));
    let (rep_off, rgba_off) = render_frame_readback(&mut scene, &mut state, &mut panel_host, DIMS);
    assert_eq!(rep_off.blur_stats.blur_passes_executed, 0);
    assert!(is_crisp_green(pixel_at(
        &rgba_off,
        DIMS.0,
        DIMS.0 / 2 - 2,
        50
    )));
    assert!(is_crisp_blue(pixel_at(
        &rgba_off,
        DIMS.0,
        DIMS.0 / 2 + 2,
        50
    )));
    assert!(resolve_scanout_window_opacity(&state, win.win_id, 1.0, true).1);
}

#[test]
fn xdg_popup_and_layer_surface_client_blur_and_damage_snapshot() {
    let _gpu = scene_gpu_guard();
    let (mut display, mut state) = new_scene_state();
    let tmp = tempfile::tempdir().expect("tempdir");
    let wp_path = make_split_wallpaper(&tmp);
    let clear = argb_solid((DIMS.0 as i32, DIMS.1 as i32), [0, 0, 0, 0]);
    let mut win = BgTestWindow::spawn(
        &mut display,
        &mut state,
        "popup-blur-app",
        (DIMS.0 as i32, DIMS.1 as i32),
        &clear,
    );
    win.attach_popup_with_blur(&mut display, &mut state, (120, 60, 80, 60));

    let ctx = VulkanHostContext::new().expect("VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
    attach_wallpaper(&mut state, &mut scene, wp_path);

    let (rep, rgba) = render_frame_readback(&mut scene, &mut state, &mut panel_host, DIMS);
    assert!(rep.blur_stats.blur_passes_executed >= 2);
    assert!(is_blended_green_blue(pixel_at(&rgba, DIMS.0, 160, 90)));
    assert!(is_crisp_green(pixel_at(&rgba, DIMS.0, 158, 160)));

    win.set_blur_rects(&mut display, &mut state, &[(0, 0, 100, 50)], &[], true);
    let out_id = state.core.focused_output();
    let mut visible = Vec::new();
    let mut seen = std::collections::HashSet::new();
    collect_visible_windows_for_output_into(
        &state,
        VisibleWindowQuery {
            output_id: out_id,
            target_workspace: state.core.active_workspace_on(out_id),
            logical_origin: (0.0, 0.0),
            only_window: None,
        },
        &mut visible,
        &mut seen,
    );
    let mut synced = SyncedSurfaceBuffers::default();
    let win_wl = state.windows[&win.win_id].wl_surface().expect("wl");
    synced.surfaces.insert(
        win_wl.id(),
        ResolvedSurfaceBuffer {
            texture_key: kylver_gpu::SceneTextureKey::ShmBuffer(kylver_gpu::ClientBufferId(1)),
            buffer_id: Some(kylver_gpu::ClientBufferId(1)),
            buffer_size: DIMS,
            surface_size: (DIMS.0 as i32, DIMS.1 as i32),
            src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
            commit: None,
            is_dmabuf: false,
            dmabuf_format: None,
            buffer_transform: OutputTransform::Normal,
            is_opaque: false,
            single_pixel_u32: None,
            held_buffer: None,
        },
    );
    let spec = OutputRenderTargetSpec::unscaled(out_id, DIMS);
    let hdr_ctx = OutputHdrFrameState::resolve(&state, spec, false);
    let tracker = OutputDamageTracker::new();
    let ssd_metrics = SsdMetrics::from_tokens(&SemanticTokens::dark_default());
    let snap_a = build_output_damage_snapshot(&DamageSnapshotInput {
        tracker: &tracker,
        state: &state,
        panel_host: &panel_host,
        synced: &synced,
        ordered_windows: &visible,
        window_ssd_specs: &std::collections::HashMap::new(),
        window_decorations: &std::collections::HashMap::new(),
        deco_view_ids: &std::collections::HashMap::new(),
        deco_content_revs: &std::collections::HashMap::new(),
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
    });
    let elem_a = snap_a
        .elements
        .iter()
        .find(|e| matches!(e.key, DamageElementKey::WindowSurface { window_id, .. } if window_id == win.win_id.0))
        .expect("window surface element");
    assert!(elem_a.blur_halo_bounds.expect("halo").width > 100);

    win.set_blur_rects(&mut display, &mut state, &[(20, 10, 140, 60)], &[], true);
    let snap_b = build_output_damage_snapshot(&DamageSnapshotInput {
        tracker: &tracker,
        state: &state,
        panel_host: &panel_host,
        synced: &synced,
        ordered_windows: &visible,
        window_ssd_specs: &std::collections::HashMap::new(),
        window_decorations: &std::collections::HashMap::new(),
        deco_view_ids: &std::collections::HashMap::new(),
        deco_content_revs: &std::collections::HashMap::new(),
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
    });
    let elem_b = snap_b
        .elements
        .iter()
        .find(|e| matches!(e.key, DamageElementKey::WindowSurface { window_id, .. } if window_id == win.win_id.0))
        .expect("window surface element");
    assert_ne!(elem_a.state_hash, elem_b.state_hash);
    assert_ne!(elem_a.blur_halo_bounds, elem_b.blur_halo_bounds);

    let (opaque_before, is_opaque_before) =
        resolve_scanout_window_opacity(&state, win.win_id, 1.0, true);
    assert_eq!(opaque_before.to_bits(), 1.0_f32.to_bits());
    assert!(!is_opaque_before);
    win.clear_blur(&mut display, &mut state);
    assert!(resolve_scanout_window_opacity(&state, win.win_id, 1.0, true).1);
}

#[test]
fn layer_shell_overlay_surface_client_blur_renders_and_tracks_damage_halo() {
    use smithay::reexports::wayland_protocols::ext::background_effect::v1::server::{
        ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1 as ServerBgMgr,
        ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1 as ServerBgSurf,
    };
    use std::ffi::CString;
    use wayland_client::backend::{
        ObjectData, ObjectId as ClientObjectId,
        protocol::{Argument, Message},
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

    struct GlobalFinder(Arc<std::sync::Mutex<Option<u32>>>);
    impl ObjectData for GlobalFinder {
        fn event(
            self: Arc<Self>,
            _: &wayland_client::backend::Backend,
            msg: Message<ClientObjectId, std::os::unix::io::OwnedFd>,
        ) -> Option<Arc<dyn ObjectData>> {
            if msg.opcode == 0
                && let [
                    Argument::Uint(name),
                    Argument::Str(Some(iface)),
                    Argument::Uint(_),
                ] = msg.args.as_slice()
                && iface.to_bytes() == b"ext_background_effect_manager_v1"
            {
                *self
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(*name);
            }
            None
        }
        fn destroyed(&self, _: ClientObjectId) {}
    }

    let _gpu = scene_gpu_guard();
    let (mut display, mut state) = new_scene_state();
    let tmp = tempfile::tempdir().expect("tempdir");
    let wp_path = make_split_wallpaper(&tmp);
    let mut layer_client = TestLayerClient::connect(&mut display, &mut state);

    let found_global = Arc::new(std::sync::Mutex::new(None));
    let finder_reg = layer_client
        .conn
        .backend()
        .send_request(
            Message {
                sender_id: layer_client.conn.display().id(),
                opcode: 1,
                args: vec![Argument::NewId(ClientObjectId::null())].into(),
            },
            Some(Arc::new(GlobalFinder(Arc::clone(&found_global)))),
            Some((wl_registry::WlRegistry::interface(), 1)),
        )
        .expect("get_registry");
    layer_client.pump(&mut display, &mut state);
    let bg_global_name = found_global
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .expect("ext_background_effect_manager_v1 global");
    let bg_mgr_id = layer_client
        .conn
        .backend()
        .send_request(
            Message {
                sender_id: finder_reg,
                opcode: 0,
                args: vec![
                    Argument::Uint(bg_global_name),
                    Argument::Str(Some(Box::new(
                        CString::new("ext_background_effect_manager_v1").expect("cstr"),
                    ))),
                    Argument::Uint(1),
                    Argument::NewId(ClientObjectId::null()),
                ]
                .into(),
            },
            Some(Arc::new(NoopObj)),
            Some((ServerBgMgr::interface(), 1)),
        )
        .expect("bind ext_background_effect_manager_v1");

    let qh = layer_client.queue.handle();
    let (layer_wl, _, layer_id) =
        layer_client.create_mapped_layer(&mut display, &mut state, 3, "blur-overlay", DIMS, 0);
    let clear = argb_solid((DIMS.0 as i32, DIMS.1 as i32), [0, 0, 0, 0]);
    let memfd = memfd_create(c"kylver-layer-clear", MemfdFlags::CLOEXEC).expect("memfd");
    let mut file = std::fs::File::from(memfd);
    file.write_all(&clear).expect("write clear");
    let pool = layer_client.globals.shm.as_ref().expect("shm").create_pool(
        file.as_fd(),
        clear.len() as i32,
        &qh,
        (),
    );
    let clear_buf = pool.create_buffer(
        0,
        DIMS.0 as i32,
        DIMS.1 as i32,
        DIMS.0 as i32 * 4,
        ShmFormat::Argb8888,
        &qh,
        (),
    );
    layer_wl.attach(Some(&clear_buf), 0, 0);
    layer_wl.damage_buffer(0, 0, DIMS.0 as i32, DIMS.1 as i32);
    layer_wl.commit();
    layer_client.pump(&mut display, &mut state);

    let bg_surf_id = layer_client
        .conn
        .backend()
        .send_request(
            Message {
                sender_id: bg_mgr_id,
                opcode: 1,
                args: vec![
                    Argument::NewId(ClientObjectId::null()),
                    Argument::Object(layer_wl.id()),
                ]
                .into(),
            },
            Some(Arc::new(NoopObj)),
            Some((ServerBgSurf::interface(), 1)),
        )
        .expect("get_background_effect");
    let comp = layer_client
        .globals
        .compositor
        .as_ref()
        .expect("comp")
        .clone();
    let region_id = layer_client
        .conn
        .backend()
        .send_request(
            Message {
                sender_id: comp.id(),
                opcode: 1,
                args: vec![Argument::NewId(ClientObjectId::null())].into(),
            },
            Some(Arc::new(NoopObj)),
            Some((WlRegion::interface(), 6)),
        )
        .expect("create_region");
    let _ = layer_client.conn.backend().send_request(
        Message {
            sender_id: region_id.clone(),
            opcode: 1,
            args: vec![
                Argument::Int(0),
                Argument::Int(0),
                Argument::Int(DIMS.0 as i32),
                Argument::Int(90),
            ]
            .into(),
        },
        None,
        None,
    );
    let _ = layer_client.conn.backend().send_request(
        Message {
            sender_id: bg_surf_id,
            opcode: 1,
            args: vec![Argument::Object(region_id.clone())].into(),
        },
        None,
        None,
    );
    let _ = layer_client.conn.backend().send_request(
        Message {
            sender_id: region_id,
            opcode: 0,
            args: Vec::new().into(),
        },
        None,
        None,
    );
    layer_wl.commit();
    layer_client.pump(&mut display, &mut state);

    let ctx = VulkanHostContext::new().expect("VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
    attach_wallpaper(&mut state, &mut scene, wp_path);

    let (rep, rgba) = render_frame_readback(&mut scene, &mut state, &mut panel_host, DIMS);
    assert!(rep.blur_stats.blur_passes_executed >= 2);
    assert!(is_blended_green_blue(pixel_at(
        &rgba,
        DIMS.0,
        DIMS.0 / 2,
        45
    )));
    assert!(is_crisp_green(pixel_at(&rgba, DIMS.0, DIMS.0 / 2 - 2, 160)));
    assert!(is_crisp_blue(pixel_at(&rgba, DIMS.0, DIMS.0 / 2 + 2, 160)));

    let out_id = state.core.focused_output();
    let mut synced = SyncedSurfaceBuffers::default();
    let srv_layer_wl = state
        .layer_shell
        .record(layer_id)
        .expect("layer record")
        .wl_surface
        .clone();
    synced.surfaces.insert(
        srv_layer_wl.id(),
        ResolvedSurfaceBuffer {
            texture_key: kylver_gpu::SceneTextureKey::ShmBuffer(kylver_gpu::ClientBufferId(2)),
            buffer_id: Some(kylver_gpu::ClientBufferId(2)),
            buffer_size: DIMS,
            surface_size: (DIMS.0 as i32, DIMS.1 as i32),
            src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
            commit: None,
            is_dmabuf: false,
            dmabuf_format: None,
            buffer_transform: OutputTransform::Normal,
            is_opaque: false,
            single_pixel_u32: None,
            held_buffer: None,
        },
    );
    let spec = OutputRenderTargetSpec::unscaled(out_id, DIMS);
    let hdr_ctx = OutputHdrFrameState::resolve(&state, spec, false);
    let tracker = OutputDamageTracker::new();
    let ssd_metrics = SsdMetrics::from_tokens(&SemanticTokens::dark_default());
    let snap = build_output_damage_snapshot(&DamageSnapshotInput {
        tracker: &tracker,
        state: &state,
        panel_host: &panel_host,
        synced: &synced,
        ordered_windows: &[],
        window_ssd_specs: &std::collections::HashMap::new(),
        window_decorations: &std::collections::HashMap::new(),
        deco_view_ids: &std::collections::HashMap::new(),
        deco_content_revs: &std::collections::HashMap::new(),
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
    });
    let layer_elem = snap
        .elements
        .iter()
        .find(|e| matches!(e.key, DamageElementKey::LayerSurface { layer_id: id, .. } if id == layer_id.0))
        .expect("layer damage element");
    assert!(layer_elem.blur_halo_bounds.expect("layer halo").height > 90);
}

#[test]
fn popup_blur_is_gated_on_isolation_and_active_keys_skip_faded_surfaces() {
    use crate::backend::scene::client_blur::{
        ActiveClientBlurQuery, fill_active_client_backdrop_keys,
    };
    use crate::backend::scene::types::client_backdrop_panel_id;
    use crate::background_effect::surface_blur_rects_and_id;

    let (mut display, mut state) = new_scene_state();
    let clear = argb_solid((DIMS.0 as i32, DIMS.1 as i32), [0, 0, 0, 0]);
    let mut win = BgTestWindow::spawn(
        &mut display,
        &mut state,
        "popup-gate-app",
        (DIMS.0 as i32, DIMS.1 as i32),
        &clear,
    );
    win.set_blur_rects(&mut display, &mut state, &[(0, 0, 100, 50)], &[], true);
    win.attach_popup_with_blur(&mut display, &mut state, (120, 60, 80, 60));

    let out_id = state.core.focused_output();
    let mut visible = Vec::new();
    let mut seen = std::collections::HashSet::new();
    collect_visible_windows_for_output_into(
        &state,
        VisibleWindowQuery {
            output_id: out_id,
            target_workspace: state.core.active_workspace_on(out_id),
            logical_origin: (0.0, 0.0),
            only_window: None,
        },
        &mut visible,
        &mut seen,
    );
    let win_wl = state.windows[&win.win_id].wl_surface().expect("wl");
    let popup_wl = smithay::desktop::PopupManager::popups_for_surface(&win_wl)
        .next()
        .expect("popup")
        .0
        .wl_surface()
        .clone();
    let mut synced = SyncedSurfaceBuffers::default();
    let make_resolved = |id: u64, size: (u32, u32)| ResolvedSurfaceBuffer {
        texture_key: kylver_gpu::SceneTextureKey::ShmBuffer(kylver_gpu::ClientBufferId(id)),
        buffer_id: Some(kylver_gpu::ClientBufferId(id)),
        buffer_size: size,
        surface_size: (size.0 as i32, size.1 as i32),
        src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
        commit: None,
        is_dmabuf: false,
        dmabuf_format: None,
        buffer_transform: OutputTransform::Normal,
        is_opaque: false,
        single_pixel_u32: None,
        held_buffer: None,
    };
    synced.surfaces.insert(win_wl.id(), make_resolved(1, DIMS));
    synced
        .surfaces
        .insert(popup_wl.id(), make_resolved(2, (80, 60)));

    let win_effect_id = surface_blur_rects_and_id(&win_wl, (DIMS.0 as i32, DIMS.1 as i32))
        .expect("win blur")
        .0;
    let popup_effect_id = surface_blur_rects_and_id(&popup_wl, (80, 60))
        .expect("popup blur")
        .0;
    let win_panel_id = client_backdrop_panel_id(win_effect_id);
    let popup_panel_id = client_backdrop_panel_id(popup_effect_id);

    let active_keys_for =
        |state: &KylverState,
         synced: &SyncedSurfaceBuffers,
         windows: &[crate::backend::scene::window_layout::OrderedVisibleWindow]| {
            let mut keys = std::collections::HashSet::new();
            fill_active_client_backdrop_keys(
                &mut keys,
                &ActiveClientBlurQuery {
                    state,
                    synced,
                    ordered_windows: windows,
                    output_id_raw: out_id.0,
                    scene_output_id: out_id,
                    has_fullscreen: false,
                    overview_active: false,
                },
            );
            keys
        };

    let normal_keys = active_keys_for(&state, &synced, &visible);
    assert!(normal_keys.iter().any(|k| k.panel_id == win_panel_id));
    assert!(normal_keys.iter().any(|k| k.panel_id == popup_panel_id));

    let orig_opacity = visible[0].pose.opacity;
    visible[0].pose.opacity = 0.01;
    let faded_keys = active_keys_for(&state, &synced, &visible);
    visible[0].pose.opacity = orig_opacity;
    assert!(faded_keys.is_empty());

    let mut layer_client = TestLayerClient::connect(&mut display, &mut state);
    let (layer_wl, _, layer_id) =
        layer_client.create_mapped_layer(&mut display, &mut state, 3, "fade-layer", DIMS, 0);
    let srv_layer_wl = state
        .layer_shell
        .record(layer_id)
        .expect("layer record")
        .wl_surface
        .clone();
    let _ = layer_wl;
    synced
        .surfaces
        .insert(srv_layer_wl.id(), make_resolved(3, DIMS));
    let layer_attrs = {
        let mut attrs = smithay::wayland::compositor::RegionAttributes::default();
        attrs.rects.push((
            smithay::wayland::compositor::RectangleKind::Add,
            smithay::utils::Rectangle::new((0, 0).into(), (80, 60).into()),
        ));
        attrs
    };
    crate::background_effect::set_test_blur_region(&srv_layer_wl, 9999, layer_attrs);
    let layer_panel_id = client_backdrop_panel_id(9999);
    assert!(
        active_keys_for(&state, &synced, &[])
            .iter()
            .any(|k| k.panel_id == layer_panel_id)
    );

    crate::alpha_modifier::set_test_alpha_multiplier(&srv_layer_wl, Some(0));
    assert!(
        active_keys_for(&state, &synced, &[])
            .iter()
            .all(|k| k.panel_id != layer_panel_id)
    );

    let ctx = VulkanHostContext::new().expect("VulkanHostContext");
    let panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let spec = OutputRenderTargetSpec::unscaled(out_id, DIMS);
    let hdr_ctx = OutputHdrFrameState::resolve(&state, spec, false);
    let tracker = OutputDamageTracker::new();
    let ssd_metrics = SsdMetrics::from_tokens(&SemanticTokens::dark_default());
    let snap = |isolating: bool| {
        build_output_damage_snapshot(&DamageSnapshotInput {
            tracker: &tracker,
            state: &state,
            panel_host: &panel_host,
            synced: &synced,
            ordered_windows: &visible,
            window_ssd_specs: &std::collections::HashMap::new(),
            window_decorations: &std::collections::HashMap::new(),
            deco_view_ids: &std::collections::HashMap::new(),
            deco_content_revs: &std::collections::HashMap::new(),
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
            isolating_window: isolating,
            is_workspace_sliding: false,
            hdr_ctx: &hdr_ctx,
        })
    };
    let popup_halo = |s: &crate::backend::damage::OutputSceneSnapshot| {
        s.elements
            .iter()
            .find(|e| matches!(e.key, DamageElementKey::PopupSurface(_)))
            .expect("popup damage element")
            .blur_halo_bounds
    };
    assert!(popup_halo(&snap(false)).is_some());
    assert!(popup_halo(&snap(true)).is_none());
}
