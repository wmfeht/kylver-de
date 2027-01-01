// SPDX-License-Identifier: MIT

use std::{os::unix::net::UnixStream, sync::Arc};

use kylver_core::{Action, Size};
use kylver_tokens::{
    RuleMeta, RuleSourceLayer, TransparencyMode, TransparencyRuleSection, WindowRule,
    WindowRuleConfig, WindowRuleMatch, WindowRuleStore, hdr::MatchPattern,
};
use smithay::{
    reexports::wayland_server::{
        Client as ServerClient, Display, protocol::wl_surface::WlSurface as ServerSurface,
    },
    wayland::security_context::SecurityContext,
};
use wayland_client::{
    Connection, EventQueue, Proxy, QueueHandle,
    backend::protocol::ProtocolError,
    protocol::{
        wl_compositor::WlCompositor, wl_registry, wl_shm, wl_shm_pool,
        wl_subcompositor::WlSubcompositor, wl_subsurface::WlSubsurface, wl_surface,
    },
};
use wayland_protocols::{
    wp::alpha_modifier::v1::client::{
        wp_alpha_modifier_surface_v1::{self, WpAlphaModifierSurfaceV1},
        wp_alpha_modifier_v1::{self, WpAlphaModifierV1},
    },
    xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};

use super::{
    ClientState, KylverState,
    pointer_focus::wayland::{ack_configure, dispatch_event},
    test_state,
};
use crate::alpha_modifier::{multiplier_u32_to_f32, multiply_opacity, surface_alpha_multiplier};

#[derive(Default)]
struct AlphaClient {
    compositor: Option<WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    subcompositor: Option<WlSubcompositor>,
    alpha_mgr: Option<WpAlphaModifierV1>,
    alpha_version: Option<u32>,
}

dispatch_event!(
    AlphaClient,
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
                "wp_alpha_modifier_v1" => {
                    client.alpha_version = Some(version);
                    client.alpha_mgr = Some(proxy.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
);
dispatch_event!(AlphaClient, xdg_surface::XdgSurface, |_, surf, ev, _| {
    ack_configure(surf, ev)
});
wayland_client::delegate_noop!(AlphaClient: ignore WlCompositor);
wayland_client::delegate_noop!(AlphaClient: ignore WlSubcompositor);
wayland_client::delegate_noop!(AlphaClient: ignore WlSubsurface);
wayland_client::delegate_noop!(AlphaClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(AlphaClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(AlphaClient: ignore wayland_client::protocol::wl_buffer::WlBuffer);
wayland_client::delegate_noop!(AlphaClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(AlphaClient: ignore xdg_wm_base::XdgWmBase);
wayland_client::delegate_noop!(AlphaClient: ignore xdg_toplevel::XdgToplevel);
wayland_client::delegate_noop!(AlphaClient: ignore WpAlphaModifierV1);
wayland_client::delegate_noop!(AlphaClient: ignore WpAlphaModifierSurfaceV1);

fn pump_client(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    eq: &mut EventQueue<AlphaClient>,
    client: &mut AlphaClient,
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
    EventQueue<AlphaClient>,
    AlphaClient,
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
    let mut eq = conn.new_event_queue::<AlphaClient>();
    let qh = eq.handle();
    let mut client = AlphaClient::default();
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

fn make_trans_rule(app_id: &str, section: TransparencyRuleSection) -> WindowRule {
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
            transparency: Some(section),
            hdr: None,
        },
    }
}

fn make_shm_buffer(
    qh: &QueueHandle<AlphaClient>,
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
    let fd = rustix::fs::memfd_create(c"kylver-alpha-mod-test", rustix::fs::MemfdFlags::CLOEXEC)
        .expect("memfd");
    let file = std::fs::File::from(fd);
    file.set_len(len as u64).expect("set_len");
    let pool = shm.create_pool(file.as_fd(), len as i32, qh, ());
    let buf = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, qh, ());
    (file, pool, buf)
}

#[test]
fn multiplier_conversion_and_opacity_math_clamp_and_sanitize() {
    assert_eq!(multiplier_u32_to_f32(0), 0.0);
    assert_eq!(multiplier_u32_to_f32(u32::MAX), 1.0);
    assert!((multiplier_u32_to_f32(0x8000_0000) - 0.5).abs() < 1e-6);
    assert!((multiplier_u32_to_f32(u32::MAX / 2) - 0.5).abs() < 1e-6);
    assert!(multiplier_u32_to_f32(1) > 0.0);
    assert!(multiplier_u32_to_f32(1) < 1e-6);
    assert!(multiplier_u32_to_f32(0xFFFF_F000) < 1.0);

    assert_eq!(multiply_opacity(0.5, 0.5), 0.25);
    assert_eq!(multiply_opacity(1.5, 0.5), 0.5);
    assert_eq!(multiply_opacity(f32::NAN, 0.5), 0.0);
    assert_eq!(multiply_opacity(0.8, f32::NAN), 0.8);
    assert_eq!(multiply_opacity(0.8, 2.0), 0.8);
    assert_eq!(multiply_opacity(0.8, -1.0), 0.0);
}

#[test]
fn global_advertised_to_regular_and_sandboxed_clients() {
    let (mut display, mut state) = test_state("kylver-alpha-global", Size::new(1280, 720));
    let (reg_server, _reg_conn, _reg_eq, regular) = connect_client(&mut display, &mut state, None);
    assert_eq!(regular.alpha_version, Some(1));
    assert!(regular.alpha_mgr.is_some());

    let (_sbx_server, _sbx_conn, _sbx_eq, sandboxed) =
        connect_client(&mut display, &mut state, Some(reg_server.id()));
    assert_eq!(sandboxed.alpha_version, Some(1));
    assert!(sandboxed.alpha_mgr.is_some());
}

#[test]
fn duplicate_get_surface_raises_already_constructed() {
    let (mut display, mut state) = test_state("kylver-alpha-dup", Size::new(1280, 720));
    let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let comp = client.compositor.as_ref().expect("compositor");
    let mgr = client.alpha_mgr.as_ref().expect("alpha_mgr");
    let surf = comp.create_surface(&qh, ());
    let _first = mgr.get_surface(&surf, &qh, ());
    let _dup = mgr.get_surface(&surf, &qh, ());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let err: ProtocolError = conn.protocol_error().expect("expected protocol error");
    assert_eq!(
        err.code,
        wp_alpha_modifier_v1::Error::AlreadyConstructed as u32
    );
}

#[test]
fn set_multiplier_after_surface_destroy_raises_no_surface() {
    let (mut display, mut state) = test_state("kylver-alpha-nosurf", Size::new(1280, 720));
    let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let comp = client.compositor.as_ref().expect("compositor").clone();
    let mgr = client.alpha_mgr.as_ref().expect("alpha_mgr").clone();
    let surf = comp.create_surface(&qh, ());
    let alpha = mgr.get_surface(&surf, &qh, ());
    surf.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    alpha.set_multiplier(0x8000_0000);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let err = conn.protocol_error().expect("expected no_surface");
    assert_eq!(
        err.code,
        wp_alpha_modifier_surface_v1::Error::NoSurface as u32
    );
}

#[test]
fn destroy_after_surface_destroy_is_inert_and_manager_destroy_keeps_object() {
    let (mut display, mut state) = test_state("kylver-alpha-inert", Size::new(1280, 720));
    let (sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let comp = client.compositor.as_ref().expect("compositor").clone();
    let mgr = client.alpha_mgr.as_ref().expect("alpha_mgr").clone();
    let surf = comp.create_surface(&qh, ());
    let alpha = mgr.get_surface(&surf, &qh, ());
    mgr.destroy();
    alpha.set_multiplier(0x4000_0000);
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let srv_surf = server_surface_for(&display, &sc, &surf);
    assert!(
        (surface_alpha_multiplier(&srv_surf) - multiplier_u32_to_f32(0x4000_0000)).abs() < 1e-6
    );
    assert!(conn.protocol_error().is_none());

    surf.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    alpha.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let err = conn
        .protocol_error()
        .expect("expected no_surface on destroy");
    assert_eq!(
        err.code,
        wp_alpha_modifier_surface_v1::Error::NoSurface as u32
    );
}

#[test]
fn double_buffered_commit_dirty_tracking_destroy_reset_and_recreate() {
    let (mut display, mut state) = test_state("kylver-alpha-db", Size::new(1280, 720));
    let (sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let comp = client.compositor.as_ref().expect("compositor").clone();
    let mgr = client.alpha_mgr.as_ref().expect("alpha_mgr").clone();
    let surf = comp.create_surface(&qh, ());
    let alpha = mgr.get_surface(&surf, &qh, ());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let srv_surf = server_surface_for(&display, &sc, &surf);

    assert_eq!(surface_alpha_multiplier(&srv_surf), 1.0);

    state.needs_redraw = false;
    alpha.set_multiplier(u32::MAX);
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(!state.needs_redraw);
    assert_eq!(surface_alpha_multiplier(&srv_surf), 1.0);

    alpha.set_multiplier(0x8000_0000);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(surface_alpha_multiplier(&srv_surf), 1.0);

    state.needs_redraw = false;
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(state.needs_redraw);
    assert!((surface_alpha_multiplier(&srv_surf) - 0.5).abs() < 1e-6);

    state.needs_redraw = false;
    alpha.set_multiplier(0x8000_0000);
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(!state.needs_redraw);

    alpha.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!((surface_alpha_multiplier(&srv_surf) - 0.5).abs() < 1e-6);

    state.needs_redraw = false;
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(state.needs_redraw);
    assert_eq!(surface_alpha_multiplier(&srv_surf), 1.0);

    let alpha2 = mgr.get_surface(&surf, &qh, ());
    alpha2.set_multiplier(0x4000_0000);
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(
        (surface_alpha_multiplier(&srv_surf) - multiplier_u32_to_f32(0x4000_0000)).abs() < 1e-6
    );

    // Destroy and immediately recreate before committing: new object takes ownership cleanly.
    alpha2.destroy();
    let alpha3 = mgr.get_surface(&surf, &qh, ());
    alpha3.set_multiplier(0x2000_0000);
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(
        (surface_alpha_multiplier(&srv_surf) - multiplier_u32_to_f32(0x2000_0000)).abs() < 1e-6
    );
    assert!(conn.protocol_error().is_none());
}

#[test]
fn synchronized_subsurface_gates_uncommitted_multiplier_on_parent_commit() {
    let (mut display, mut state) = test_state("kylver-alpha-sync", Size::new(1280, 720));
    let (sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let comp = client.compositor.as_ref().expect("compositor").clone();
    let subcomp = client
        .subcompositor
        .as_ref()
        .expect("subcompositor")
        .clone();
    let mgr = client.alpha_mgr.as_ref().expect("alpha_mgr").clone();
    let parent = comp.create_surface(&qh, ());
    let child = comp.create_surface(&qh, ());
    let sub = subcomp.get_subsurface(&child, &parent, &qh, ());
    sub.set_sync();
    let alpha = mgr.get_surface(&child, &qh, ());

    alpha.set_multiplier(0x4000_0000);
    parent.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let srv_child = server_surface_for(&display, &sc, &child);
    assert_eq!(surface_alpha_multiplier(&srv_child), 1.0);

    child.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(surface_alpha_multiplier(&srv_child), 1.0);

    alpha.set_multiplier(0x8000_0000);
    child.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(surface_alpha_multiplier(&srv_child), 1.0);

    alpha.set_multiplier(0x2000_0000);
    parent.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(
        (surface_alpha_multiplier(&srv_child) - multiplier_u32_to_f32(0x8000_0000)).abs() < 1e-6
    );

    child.commit();
    parent.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(
        (surface_alpha_multiplier(&srv_child) - multiplier_u32_to_f32(0x2000_0000)).abs() < 1e-6
    );

    alpha.destroy();
    parent.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(
        (surface_alpha_multiplier(&srv_child) - multiplier_u32_to_f32(0x2000_0000)).abs() < 1e-6
    );

    child.commit();
    parent.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(surface_alpha_multiplier(&srv_child), 1.0);

    sub.set_desync();
    let alpha2 = mgr.get_surface(&child, &qh, ());
    alpha2.set_multiplier(0x6000_0000);
    child.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(
        (surface_alpha_multiplier(&srv_child) - multiplier_u32_to_f32(0x6000_0000)).abs() < 1e-6
    );
}

#[test]
fn compositor_opacity_rule_precedence_and_non_opaque_predicate() {
    let (mut display, mut state) = test_state("kylver-alpha-prec", Size::new(1280, 720));
    let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let comp = client.compositor.as_ref().expect("compositor").clone();
    let subcomp = client
        .subcompositor
        .as_ref()
        .expect("subcompositor")
        .clone();
    let shm = client.shm.as_ref().expect("shm").clone();
    let wm = client.wm_base.as_ref().expect("wm_base").clone();
    let mgr = client.alpha_mgr.as_ref().expect("alpha_mgr").clone();

    let surf = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surf, &qh, ());
    let tl = xdg.get_toplevel(&qh, ());
    tl.set_app_id("alpha-prec-app".to_owned());
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let (_file, _pool, buf) = make_shm_buffer(&qh, &shm, 100, 80);
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let win_id = *state.core.window_order().last().expect("mapped window");
    assert!(!state.window_has_non_opaque_client_alpha(win_id));

    // Unmapped subsurface with alpha < 1.0 must not flag non-opaque.
    let sub_surf = comp.create_surface(&qh, ());
    let sub = subcomp.get_subsurface(&sub_surf, &surf, &qh, ());
    sub.set_desync();
    let sub_alpha = mgr.get_surface(&sub_surf, &qh, ());
    sub_alpha.set_multiplier(0x8000_0000);
    sub_surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(!state.window_has_non_opaque_client_alpha(win_id));

    // Once mapped with a buffer, subsurface alpha < 1.0 flags the window tree non-opaque.
    let (_sfile, _spool, sbuf) = make_shm_buffer(&qh, &shm, 20, 20);
    sub_surf.attach(Some(&sbuf), 0, 0);
    sub_surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(state.window_has_non_opaque_client_alpha(win_id));

    // Compositor opacity rule (even opacity = 1.0) overrides client alpha modifier.
    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "alpha-prec-app",
        TransparencyRuleSection {
            mode: Some(TransparencyMode::Compositor),
            opacity: Some(1.0),
            unfocused_multiplier: Some(1.0),
            blur: None,
            fullscreen_exempt: true,
        },
    )]));
    assert!(
        state
            .resolve_window_transparency_for_current_state(win_id)
            .overrides_client_alpha_modifier()
    );
    assert!(!state.window_has_non_opaque_client_alpha(win_id));

    // Native mode rule defers opacity to the client.
    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "alpha-prec-app",
        TransparencyRuleSection {
            mode: Some(TransparencyMode::Native),
            opacity: None,
            unfocused_multiplier: None,
            blur: Some(true),
            fullscreen_exempt: true,
        },
    )]));
    assert!(
        !state
            .resolve_window_transparency_for_current_state(win_id)
            .overrides_client_alpha_modifier()
    );
    assert!(state.window_has_non_opaque_client_alpha(win_id));

    // Fullscreen-exempt compositor rule stops overriding while fullscreen.
    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "alpha-prec-app",
        TransparencyRuleSection {
            mode: Some(TransparencyMode::Compositor),
            opacity: Some(0.8),
            unfocused_multiplier: None,
            blur: None,
            fullscreen_exempt: true,
        },
    )]));
    state.dispatch(Action::FocusWindow { id: win_id });
    assert!(!state.window_has_non_opaque_client_alpha(win_id));
    state.dispatch(Action::ToggleFullscreen);
    assert!(state.window_has_non_opaque_client_alpha(win_id));

    // Non-exempt compositor rule keeps overriding while fullscreen.
    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "alpha-prec-app",
        TransparencyRuleSection {
            mode: Some(TransparencyMode::Compositor),
            opacity: Some(0.8),
            unfocused_multiplier: None,
            blur: None,
            fullscreen_exempt: false,
        },
    )]));
    assert!(!state.window_has_non_opaque_client_alpha(win_id));

    // Near-1.0 factor (u32::MAX - 500) still flags non-opaque when unruled.
    state.dispatch(Action::ToggleFullscreen);
    state.set_rules_store(WindowRuleStore::in_memory(Vec::new()));
    sub_alpha.destroy();
    sub_surf.commit();
    let root_alpha = mgr.get_surface(&surf, &qh, ());
    root_alpha.set_multiplier(u32::MAX - 500);
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(state.window_has_non_opaque_client_alpha(win_id));
}

#[test]
fn alpha_modified_cursor_surface_is_rejected_from_hw_cursor_fast_path() {
    let (mut display, mut state) = test_state("kylver-alpha-cursor", Size::new(1280, 720));
    let (sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let comp = client.compositor.as_ref().expect("compositor").clone();
    let shm = client.shm.as_ref().expect("shm").clone();
    let mgr = client.alpha_mgr.as_ref().expect("alpha_mgr").clone();

    let surf = comp.create_surface(&qh, ());
    let (_file, _pool, buf) = make_shm_buffer(&qh, &shm, 16, 16);
    let alpha = mgr.get_surface(&surf, &qh, ());
    alpha.set_multiplier(0x8000_0000);
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let srv_surf = server_surface_for(&display, &sc, &surf);
    assert!(crate::backend::scene::inspect_shm_cursor_surface(&srv_surf, 120).is_none());
}
