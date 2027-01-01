// SPDX-License-Identifier: MIT

use std::{os::unix::net::UnixStream, sync::Arc};

use kylver_core::{Action, Rect, Size};
use kylver_tokens::{
    RuleMeta, RuleSourceLayer, ThemeStore, TransparencyMode, TransparencyRuleSection, WindowRule,
    WindowRuleConfig, WindowRuleMatch, WindowRuleStore, hdr::MatchPattern,
};
use smithay::{
    reexports::wayland_server::{
        Client as ServerClient, Display, protocol::wl_surface::WlSurface as ServerSurface,
    },
    utils::{Logical, Rectangle},
    wayland::{
        compositor::{RectangleKind, RegionAttributes},
        security_context::SecurityContext,
    },
};
use wayland_client::{
    Connection, EventQueue, Proxy, QueueHandle,
    backend::protocol::ProtocolError,
    protocol::{
        wl_compositor::WlCompositor, wl_region::WlRegion, wl_registry, wl_shm, wl_shm_pool,
        wl_subcompositor::WlSubcompositor, wl_subsurface::WlSubsurface, wl_surface,
    },
};
use wayland_protocols::{
    ext::background_effect::v1::client::{
        ext_background_effect_manager_v1::{self, Capability, ExtBackgroundEffectManagerV1},
        ext_background_effect_surface_v1::{self, ExtBackgroundEffectSurfaceV1},
    },
    xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};

use super::{
    ClientState, KylverState,
    pointer_focus::wayland::{ack_configure, dispatch_event},
    test_state,
};
use crate::background_effect::{
    MAX_BLUR_REGION_RECTS, resolve_clipped_region_rects, surface_blur_rects_and_id,
    surface_has_effective_blur_region,
};

#[derive(Default)]
struct BgEffectClient {
    compositor: Option<WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    subcompositor: Option<WlSubcompositor>,
    bg_effect_mgr: Option<ExtBackgroundEffectManagerV1>,
    bg_effect_version: Option<u32>,
    capabilities: Vec<Capability>,
}

dispatch_event!(
    BgEffectClient,
    wl_registry::WlRegistry,
    |client, proxy, event, qh| {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    client.compositor = Some(proxy.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    client.shm = Some(proxy.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" => {
                    client.wm_base = Some(proxy.bind(name, version.min(6), qh, ()));
                }
                "wl_subcompositor" => {
                    client.subcompositor = Some(proxy.bind(name, version.min(1), qh, ()));
                }
                "ext_background_effect_manager_v1" => {
                    client.bg_effect_version = Some(version);
                    client.bg_effect_mgr = Some(proxy.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
);
dispatch_event!(
    BgEffectClient,
    ExtBackgroundEffectManagerV1,
    |client, _, event, _| {
        if let ext_background_effect_manager_v1::Event::Capabilities { flags } = event
            && let wayland_client::WEnum::Value(cap) = flags
        {
            client.capabilities.push(cap);
        }
    }
);
dispatch_event!(BgEffectClient, xdg_surface::XdgSurface, |_, surf, ev, _| {
    ack_configure(surf, ev)
});
wayland_client::delegate_noop!(BgEffectClient: ignore WlCompositor);
wayland_client::delegate_noop!(BgEffectClient: ignore WlRegion);
wayland_client::delegate_noop!(BgEffectClient: ignore WlSubcompositor);
wayland_client::delegate_noop!(BgEffectClient: ignore WlSubsurface);
wayland_client::delegate_noop!(BgEffectClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(BgEffectClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(BgEffectClient: ignore wayland_client::protocol::wl_buffer::WlBuffer);
wayland_client::delegate_noop!(BgEffectClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(BgEffectClient: ignore xdg_wm_base::XdgWmBase);
wayland_client::delegate_noop!(BgEffectClient: ignore xdg_toplevel::XdgToplevel);
wayland_client::delegate_noop!(BgEffectClient: ignore ExtBackgroundEffectSurfaceV1);

fn pump_client(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    eq: &mut EventQueue<BgEffectClient>,
    client: &mut BgEffectClient,
) {
    for _ in 0..8 {
        let _ = conn.flush();
        let _ = display.dispatch_clients(state);
        let _ = display.flush_clients();
        let _ = eq.dispatch_pending(client);
        if let Some(guard) = conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = eq.dispatch_pending(client);
    }
}

fn connect_client(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    creator_client_id: Option<smithay::reexports::wayland_server::backend::ClientId>,
) -> (
    ServerClient,
    Connection,
    EventQueue<BgEffectClient>,
    BgEffectClient,
) {
    let (server_stream, client_stream) = UnixStream::pair().expect("socketpair");
    let client_data = if let Some(creator_client_id) = creator_client_id {
        Arc::new(ClientState::sandboxed(SecurityContext {
            app_id: Some("org.example.sandbox".to_owned()),
            instance_id: Some("inst-1".to_owned()),
            sandbox_engine: Some("flatpak".to_owned()),
            creator_client_id,
        }))
    } else {
        Arc::new(ClientState::default())
    };
    let server_client = display
        .handle()
        .insert_client(server_stream, client_data)
        .expect("insert client");
    let conn = Connection::from_socket(client_stream).expect("conn");
    let mut eq = conn.new_event_queue::<BgEffectClient>();
    let qh = eq.handle();
    let mut client = BgEffectClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump_client(display, state, &conn, &mut eq, &mut client);
    (server_client, conn, eq, client)
}

fn server_surface_for(
    display: &Display<KylverState>,
    server_client: &ServerClient,
    surf: &wl_surface::WlSurface,
) -> ServerSurface {
    server_client
        .object_from_protocol_id::<ServerSurface>(&display.handle(), surf.id().protocol_id())
        .expect("server wl_surface")
}

fn make_trans_rule(app_id: &str, blur: Option<bool>) -> WindowRule {
    WindowRule {
        filename: format!("{app_id}.toml"),
        path: std::path::PathBuf::from(format!("/mem/{app_id}.toml")),
        layer: RuleSourceLayer::User,
        config: WindowRuleConfig {
            rule: RuleMeta {
                id: format!("rule-{app_id}"),
                label: app_id.to_owned(),
                enabled: true,
                priority: 10,
            },
            matcher: WindowRuleMatch {
                app_id: Some(MatchPattern::Exact(app_id.to_owned())),
                ..WindowRuleMatch::default()
            },
            placement: None,
            transparency: Some(TransparencyRuleSection {
                mode: Some(TransparencyMode::Native),
                opacity: None,
                unfocused_multiplier: None,
                blur,
                fullscreen_exempt: true,
            }),
            hdr: None,
        },
    }
}

fn make_shm_buffer(
    conn: &Connection,
    qh: &QueueHandle<BgEffectClient>,
    shm: &wl_shm::WlShm,
    w: i32,
    h: i32,
) -> (
    std::fs::File,
    wl_shm_pool::WlShmPool,
    wayland_client::protocol::wl_buffer::WlBuffer,
) {
    use std::os::fd::AsFd as _;
    let len = (w * h * 4) as usize;
    let fd = rustix::fs::memfd_create(c"kylver-bg-effect-test", rustix::fs::MemfdFlags::CLOEXEC)
        .expect("memfd");
    let file = std::fs::File::from(fd);
    file.set_len(len as u64).expect("set_len");
    let pool = shm.create_pool(file.as_fd(), len as i32, qh, ());
    let buf = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, qh, ());
    let _ = conn;
    (file, pool, buf)
}

fn rect_area(rects: &[Rect]) -> f32 {
    rects.iter().map(|r| r.width * r.height).sum()
}

fn point_in_any(rects: &[Rect], x: f32, y: f32) -> bool {
    rects
        .iter()
        .any(|r| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height)
}

#[test]
fn region_resolver_handles_add_subtract_clip_and_overflow() {
    let attrs = RegionAttributes {
        rects: vec![
            (
                RectangleKind::Add,
                Rectangle::<i32, Logical>::new((-50, -50).into(), (200, 200).into()),
            ),
            (
                RectangleKind::Subtract,
                Rectangle::<i32, Logical>::new((20, 20).into(), (60, 60).into()),
            ),
            (
                RectangleKind::Add,
                Rectangle::<i32, Logical>::new((40, 40).into(), (10, 10).into()),
            ),
            (
                RectangleKind::Add,
                Rectangle::<i32, Logical>::new((0, 0).into(), (0, 50).into()),
            ),
        ],
    };
    let resolved = resolve_clipped_region_rects(&attrs, (100, 100));
    assert_eq!(
        rect_area(&resolved),
        100.0 * 100.0 - 60.0 * 60.0 + 10.0 * 10.0
    );
    assert!(point_in_any(&resolved, 5.0, 5.0));
    assert!(!point_in_any(&resolved, 25.0, 25.0));
    assert!(point_in_any(&resolved, 45.0, 45.0));
    assert!(!point_in_any(&resolved, 105.0, 5.0));

    let infinite = RegionAttributes {
        rects: vec![(
            RectangleKind::Add,
            Rectangle::<i32, Logical>::new((-100, -100).into(), (i32::MAX, i32::MAX).into()),
        )],
    };
    let clipped = resolve_clipped_region_rects(&infinite, (320, 240));
    assert_eq!(clipped, vec![Rect::new(0.0, 0.0, 320.0, 240.0)]);
    assert!(resolve_clipped_region_rects(&infinite, (0, 240)).is_empty());

    let mut dense = RegionAttributes::default();
    for y in 0..20 {
        for x in 0..20 {
            dense.rects.push((
                RectangleKind::Add,
                Rectangle::<i32, Logical>::new((x * 3, y * 3).into(), (2, 2).into()),
            ));
        }
    }
    assert!(resolve_clipped_region_rects(&dense, (100, 100)).len() <= MAX_BLUR_REGION_RECTS);
}

#[test]
fn global_advertised_to_regular_and_sandboxed_clients_and_emits_capabilities() {
    let (mut display, mut state) = test_state("kylver-bg-cap", Size::new(1280, 720));
    let (reg_server, _, _, regular) = connect_client(&mut display, &mut state, None);
    assert_eq!(regular.bg_effect_version, Some(1));
    assert_eq!(regular.capabilities, vec![Capability::Blur]);

    let (_, _, _, sandboxed) = connect_client(&mut display, &mut state, Some(reg_server.id()));
    assert_eq!(sandboxed.bg_effect_version, Some(1));
    assert_eq!(sandboxed.capabilities, vec![Capability::Blur]);

    let tmp = tempfile::tempdir().expect("tempdir");
    let theme_path = tmp.path().join("theme.toml");
    std::fs::write(
        &theme_path,
        "[transparency]\nfrosted_glass = false\nbackdrop_blur = 0.0\n",
    )
    .expect("write theme");
    state.theme_store = ThemeStore::load_from_paths(None, Some(theme_path.clone()));
    let _ = state.reload_theme();

    let (_s, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    assert_eq!(client.capabilities, vec![Capability::empty()]);

    std::fs::write(
        &theme_path,
        "[transparency]\nfrosted_glass = true\nbackdrop_blur = 16.0\n",
    )
    .expect("write theme");
    let _ = state.reload_theme();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(
        client.capabilities,
        vec![Capability::empty(), Capability::Blur]
    );
}

#[test]
fn duplicate_effect_raises_background_effect_exists() {
    let (mut display, mut state) = test_state("kylver-bg-dup", Size::new(1280, 720));
    let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let comp = client.compositor.as_ref().expect("compositor");
    let mgr = client.bg_effect_mgr.as_ref().expect("bg_effect_mgr");
    let surf = comp.create_surface(&qh, ());
    let _first = mgr.get_background_effect(&surf, &qh, ());
    let _dup = mgr.get_background_effect(&surf, &qh, ());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let err: ProtocolError = conn.protocol_error().expect("expected protocol error");
    assert_eq!(
        err.code,
        ext_background_effect_manager_v1::Error::BackgroundEffectExists as u32
    );
}

#[test]
fn set_blur_region_after_surface_destroy_raises_surface_destroyed() {
    for send_none in [false, true] {
        let (mut display, mut state) = test_state("kylver-bg-dead", Size::new(1280, 720));
        let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
        let qh = eq.handle();
        let comp = client.compositor.as_ref().expect("compositor").clone();
        let mgr = client
            .bg_effect_mgr
            .as_ref()
            .expect("bg_effect_mgr")
            .clone();
        let surf = comp.create_surface(&qh, ());
        let effect = mgr.get_background_effect(&surf, &qh, ());
        let region = comp.create_region(&qh, ());
        region.add(0, 0, 50, 50);
        surf.destroy();
        pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

        if send_none {
            effect.set_blur_region(None);
        } else {
            effect.set_blur_region(Some(&region));
        }
        pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

        let err = conn.protocol_error().expect("expected surface_destroyed");
        assert_eq!(
            err.code,
            ext_background_effect_surface_v1::Error::SurfaceDestroyed as u32
        );
    }
}

#[test]
fn destroy_after_surface_destroy_is_inert_and_manager_destroy_keeps_effect() {
    let (mut display, mut state) = test_state("kylver-bg-inert", Size::new(1280, 720));
    let (sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let comp = client.compositor.as_ref().expect("compositor").clone();
    let mgr = client
        .bg_effect_mgr
        .as_ref()
        .expect("bg_effect_mgr")
        .clone();
    let surf = comp.create_surface(&qh, ());
    let effect = mgr.get_background_effect(&surf, &qh, ());
    mgr.destroy();
    let region = comp.create_region(&qh, ());
    region.add(10, 10, 40, 20);
    effect.set_blur_region(Some(&region));
    region.destroy();
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let srv_surf = server_surface_for(&display, &sc, &surf);
    assert_eq!(
        surface_blur_rects_and_id(&srv_surf, (100, 100))
            .expect("blur active after manager destroy")
            .1
            .as_ref(),
        &[Rect::new(10.0, 10.0, 40.0, 20.0)]
    );

    surf.destroy();
    effect.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(conn.protocol_error().is_none());
}

#[test]
fn double_buffered_copy_semantics_none_clear_and_destroy_next_commit() {
    let (mut display, mut state) = test_state("kylver-bg-dbl", Size::new(1280, 720));
    let (sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let comp = client.compositor.as_ref().expect("compositor").clone();
    let mgr = client
        .bg_effect_mgr
        .as_ref()
        .expect("bg_effect_mgr")
        .clone();
    let surf = comp.create_surface(&qh, ());
    let effect = mgr.get_background_effect(&surf, &qh, ());

    let region = comp.create_region(&qh, ());
    region.add(0, 0, 80, 40);
    region.subtract(20, 10, 20, 20);
    effect.set_blur_region(Some(&region));
    region.add(20, 10, 20, 20);
    region.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let srv_surf = server_surface_for(&display, &sc, &surf);
    assert!(!surface_has_effective_blur_region(&srv_surf, (100, 100)));

    state.needs_redraw = false;
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(state.needs_redraw);
    let (_, rects) = surface_blur_rects_and_id(&srv_surf, (100, 100)).expect("committed blur");
    assert_eq!(rect_area(&rects), 80.0 * 40.0 - 20.0 * 20.0);
    assert!(!point_in_any(&rects, 25.0, 15.0));

    effect.set_blur_region(None);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(surface_has_effective_blur_region(&srv_surf, (100, 100)));

    state.needs_redraw = false;
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(state.needs_redraw);
    assert!(!surface_has_effective_blur_region(&srv_surf, (100, 100)));

    let region2 = comp.create_region(&qh, ());
    region2.add(5, 5, 30, 30);
    effect.set_blur_region(Some(&region2));
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(surface_has_effective_blur_region(&srv_surf, (100, 100)));

    effect.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(surface_has_effective_blur_region(&srv_surf, (100, 100)));

    state.needs_redraw = false;
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(state.needs_redraw);
    assert!(!surface_has_effective_blur_region(&srv_surf, (100, 100)));

    let effect2 = mgr.get_background_effect(&surf, &qh, ());
    let region3 = comp.create_region(&qh, ());
    region3.add(1, 2, 10, 10);
    effect2.set_blur_region(Some(&region3));
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(
        surface_blur_rects_and_id(&srv_surf, (100, 100))
            .expect("recreated effect")
            .1
            .as_ref(),
        &[Rect::new(1.0, 2.0, 10.0, 10.0)]
    );
    assert!(conn.protocol_error().is_none());
}

#[test]
fn synchronized_subsurface_defers_and_coalesces_blur_region_until_parent_commit() {
    let (mut display, mut state) = test_state("kylver-bg-sync", Size::new(1280, 720));
    let (sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let comp = client.compositor.as_ref().expect("compositor").clone();
    let subcomp = client
        .subcompositor
        .as_ref()
        .expect("subcompositor")
        .clone();
    let mgr = client
        .bg_effect_mgr
        .as_ref()
        .expect("bg_effect_mgr")
        .clone();
    let parent = comp.create_surface(&qh, ());
    let child = comp.create_surface(&qh, ());
    let sub = subcomp.get_subsurface(&child, &parent, &qh, ());
    sub.set_sync();
    let effect = mgr.get_background_effect(&child, &qh, ());

    let r1 = comp.create_region(&qh, ());
    r1.add(0, 0, 20, 20);
    effect.set_blur_region(Some(&r1));
    parent.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let srv_child = server_surface_for(&display, &sc, &child);
    assert!(!surface_has_effective_blur_region(&srv_child, (100, 100)));

    child.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(!surface_has_effective_blur_region(&srv_child, (100, 100)));

    let r2 = comp.create_region(&qh, ());
    r2.add(10, 15, 30, 25);
    effect.set_blur_region(Some(&r2));
    child.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(!surface_has_effective_blur_region(&srv_child, (100, 100)));

    let r3 = comp.create_region(&qh, ());
    r3.add(50, 50, 10, 10);
    effect.set_blur_region(Some(&r3));
    parent.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(
        surface_blur_rects_and_id(&srv_child, (100, 100))
            .expect("applied only committed child state on parent commit")
            .1
            .as_ref(),
        &[Rect::new(10.0, 15.0, 30.0, 25.0)]
    );

    child.commit();
    parent.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(
        surface_blur_rects_and_id(&srv_child, (100, 100))
            .expect("applied r3 once child committed")
            .1
            .as_ref(),
        &[Rect::new(50.0, 50.0, 10.0, 10.0)]
    );
}

#[test]
fn compositor_blur_rule_precedence_and_scanout_blur_predicate() {
    let (mut display, mut state) = test_state("kylver-bg-prec", Size::new(1280, 720));
    let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let comp = client.compositor.as_ref().expect("compositor").clone();
    let shm = client.shm.as_ref().expect("shm").clone();
    let wm = client.wm_base.as_ref().expect("wm_base").clone();
    let mgr = client
        .bg_effect_mgr
        .as_ref()
        .expect("bg_effect_mgr")
        .clone();

    let surf = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surf, &qh, ());
    let tl = xdg.get_toplevel(&qh, ());
    tl.set_app_id("bg-blur-app".to_owned());
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let (_file, _pool, buf) = make_shm_buffer(&conn, &qh, &shm, 100, 80);
    let effect = mgr.get_background_effect(&surf, &qh, ());
    let out_of_bounds = comp.create_region(&qh, ());
    out_of_bounds.add(200, 200, 20, 20);
    effect.set_blur_region(Some(&out_of_bounds));
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let win_id = *state.core.window_order().last().expect("mapped window");
    assert!(!state.window_has_effective_client_blur(win_id));

    let region = comp.create_region(&qh, ());
    region.add(0, 0, 100, 40);
    effect.set_blur_region(Some(&region));
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(state.window_has_effective_client_blur(win_id));
    assert!(!state.window_compositor_blur_overrides_client(win_id));

    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "bg-blur-app",
        Some(true),
    )]));
    assert!(state.window_compositor_blur_overrides_client(win_id));
    assert!(!state.window_has_effective_client_blur(win_id));

    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "bg-blur-app",
        Some(false),
    )]));
    assert!(state.window_compositor_blur_overrides_client(win_id));
    assert!(!state.window_has_effective_client_blur(win_id));

    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "bg-blur-app",
        None,
    )]));
    assert!(!state.window_compositor_blur_overrides_client(win_id));
    assert!(state.window_has_effective_client_blur(win_id));
    let _ = (xdg, tl);
    assert_eq!(state.core.window_order().len(), 1);
    let _ = Action::FocusWindow { id: win_id };
    let _ = Size::new(100, 80);
}

#[test]
fn blur_region_caches_arc_preserves_tail_on_subtract_and_coalesces_for_client_cap() {
    let mut attrs = RegionAttributes::default();
    for i in 0..MAX_BLUR_REGION_RECTS {
        let x = ((i % 16) * 4) as i32;
        let y = ((i / 16) * 4) as i32;
        attrs.rects.push((
            RectangleKind::Add,
            Rectangle::<i32, Logical>::new((x, y).into(), (3, 3).into()),
        ));
    }
    attrs.rects.push((
        RectangleKind::Subtract,
        Rectangle::<i32, Logical>::new((1, 1).into(), (1, 1).into()),
    ));
    let resolved = resolve_clipped_region_rects(&attrs, (200, 200));
    assert!(resolved.len() <= MAX_BLUR_REGION_RECTS);
    // Tail rect at index 127 (x=60, y=28) must remain covered after subtracting inside rect 0.
    assert!(point_in_any(&resolved, 61.0, 29.0));
    assert!(crate::background_effect::coalesce_rects_to_cap(&resolved, 16).len() <= 16);

    let (mut display, mut state) = test_state("kylver-bg-cache-arc", Size::new(1280, 720));
    let (sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let comp = client.compositor.as_ref().expect("compositor").clone();
    let mgr = client
        .bg_effect_mgr
        .as_ref()
        .expect("bg_effect_mgr")
        .clone();
    let surf = comp.create_surface(&qh, ());
    let effect = mgr.get_background_effect(&surf, &qh, ());
    let region = comp.create_region(&qh, ());
    for i in 0..(crate::background_effect::MAX_RAW_BLUR_REGION_OPS + 100) {
        let x = ((i % 32) * 2) as i32;
        let y = ((i / 32) * 2) as i32;
        region.add(x, y, 1, 1);
    }
    effect.set_blur_region(Some(&region));
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let srv_surf = server_surface_for(&display, &sc, &surf);
    let (_, r1) = surface_blur_rects_and_id(&srv_surf, (100, 100)).expect("cached rects");
    let (_, r2) = surface_blur_rects_and_id(&srv_surf, (100, 100)).expect("cached rects 2");
    assert!(std::sync::Arc::ptr_eq(&r1, &r2));
}

#[test]
fn blur_rule_true_on_opaque_frosted_preset_uses_client_blur_radius() {
    let (mut display, mut state) = test_state("kylver-bg-opaque-rule", Size::new(1280, 720));
    let tmp = tempfile::tempdir().expect("tempdir");
    let theme_path = tmp.path().join("theme.toml");
    std::fs::write(
        &theme_path,
        "[transparency]\nenabled = false\nfrosted_glass = true\nbackdrop_blur = 16.0\n",
    )
    .expect("write theme");
    let theme = ThemeStore::load_from_paths(Some(theme_path), None);
    state.theme_store = theme;
    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "opaque-blur-app",
        Some(true),
    )]));

    let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let comp = client.compositor.as_ref().expect("compositor").clone();
    let wm = client.wm_base.as_ref().expect("wm_base").clone();
    let shm = client.shm.as_ref().expect("shm").clone();
    let surf = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surf, &qh, ());
    let tl = xdg.get_toplevel(&qh, ());
    tl.set_app_id("opaque-blur-app".to_owned());
    let (_file, _pool, buf) = make_shm_buffer(&conn, &qh, &shm, 100, 80);
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let win_id = *state.core.window_order().last().expect("mapped window");
    let eff = state.resolve_window_transparency_for_current_state(win_id);
    assert!(eff.blur_enabled);
    assert_eq!(eff.blur_px, 16);
    let _ = (xdg, tl);
}
