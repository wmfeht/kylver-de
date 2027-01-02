// SPDX-License-Identifier: MIT

use std::{fs::File, os::fd::AsFd as _, os::unix::net::UnixStream, path::PathBuf, sync::Arc};

use kylver_core::{
    Action, Rect, ResizeEdges, Size, WindowId,
    rules::{InitialPlacement, PlacementSource},
};
use kylver_protocol::ipc::WindowSummary;
use kylver_tokens::{
    WindowRuleStore,
    hdr::MatchPattern,
    rules::{
        PlacementRuleSection, RuleMeta, RuleSourceLayer, TransparencyMode, TransparencyRuleSection,
        WindowRule, WindowRuleConfig, WindowRuleMatch,
    },
};
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::{
    reexports::wayland_server::{Client as ServerClient, Display},
    wayland::security_context::SecurityContext,
};
use wayland_client::{
    Connection, EventQueue, QueueHandle,
    protocol::{
        wl_buffer, wl_compositor::WlCompositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::xdg::{
    shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
    toplevel_tag::v1::client::xdg_toplevel_tag_manager_v1::XdgToplevelTagManagerV1,
};

use super::{
    ClientState, KylverState,
    pointer_focus::wayland::{ack_configure, dispatch_event},
    test_state,
};
use crate::toplevel_tag::{
    MAX_TOPLEVEL_DESCRIPTION_BYTES, MAX_TOPLEVEL_TAG_BYTES, sanitize_toplevel_description,
    sanitize_toplevel_tag, surface_toplevel_record,
};

#[derive(Default)]
struct TagClient {
    compositor: Option<WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    tag_mgr: Option<XdgToplevelTagManagerV1>,
    tag_mgr_version: Option<u32>,
    last_configure_states: Vec<u32>,
    last_configure_size: (i32, i32),
    configure_count: u32,
}

dispatch_event!(
    TagClient,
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
                "xdg_toplevel_tag_manager_v1" => {
                    client.tag_mgr_version = Some(version);
                    client.tag_mgr = Some(proxy.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
);
dispatch_event!(TagClient, xdg_surface::XdgSurface, |_, surf, ev, _| {
    ack_configure(surf, ev)
});
dispatch_event!(
    TagClient,
    xdg_toplevel::XdgToplevel,
    |client, _top, ev, _| {
        if let xdg_toplevel::Event::Configure {
            width,
            height,
            states,
        } = ev
        {
            client.last_configure_size = (width, height);
            client.last_configure_states = states
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| u32::from_ne_bytes(*c))
                .collect();
            client.configure_count += 1;
        }
    }
);
wayland_client::delegate_noop!(TagClient: ignore WlCompositor);
wayland_client::delegate_noop!(TagClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(TagClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(TagClient: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(TagClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(TagClient: ignore xdg_wm_base::XdgWmBase);
wayland_client::delegate_noop!(TagClient: ignore XdgToplevelTagManagerV1);

fn pump_client(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    eq: &mut EventQueue<TagClient>,
    client: &mut TagClient,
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
    data: ClientState,
) -> (ServerClient, Connection, EventQueue<TagClient>, TagClient) {
    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(data))
        .expect("insert client");
    let conn = Connection::from_socket(client_sock).expect("client connection");
    let mut eq = conn.new_event_queue::<TagClient>();
    let qh = eq.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = TagClient::default();
    pump_client(display, state, &conn, &mut eq, &mut client);
    (server_client, conn, eq, client)
}

fn make_toplevel(
    client: &TagClient,
    qh: &QueueHandle<TagClient>,
) -> (
    wl_surface::WlSurface,
    xdg_surface::XdgSurface,
    xdg_toplevel::XdgToplevel,
) {
    let compositor = client.compositor.as_ref().expect("wl_compositor");
    let wm_base = client.wm_base.as_ref().expect("xdg_wm_base");
    let wl_surface = compositor.create_surface(qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&wl_surface, qh, ());
    let toplevel = xdg_surface.get_toplevel(qh, ());
    (wl_surface, xdg_surface, toplevel)
}

fn attach_shm_buffer(
    client: &TagClient,
    qh: &QueueHandle<TagClient>,
    wl_surface: &wl_surface::WlSurface,
    width: i32,
    height: i32,
) -> wl_buffer::WlBuffer {
    let shm = client.shm.as_ref().expect("wl_shm");
    let memfd = memfd_create(c"kylver-tag-test", MemfdFlags::CLOEXEC).expect("memfd_create");
    let file = File::from(memfd);
    let len = width * height * 4;
    file.set_len(u64::try_from(len).expect("positive len"))
        .expect("set_len");
    let pool = shm.create_pool(file.as_fd(), len, qh, ());
    let buf = pool.create_buffer(
        0,
        width,
        height,
        width * 4,
        wl_shm::Format::Argb8888,
        qh,
        (),
    );
    wl_surface.attach(Some(&buf), 0, 0);
    wl_surface.commit();
    buf
}

fn make_placement_rule(
    filename: &str,
    priority: i32,
    matcher: WindowRuleMatch,
    floating: bool,
    centered: bool,
    initial_size: Option<[u32; 2]>,
) -> WindowRule {
    WindowRule {
        filename: filename.to_owned(),
        path: PathBuf::from(filename),
        layer: RuleSourceLayer::User,
        config: WindowRuleConfig {
            rule: RuleMeta {
                id: filename
                    .strip_suffix(".toml")
                    .unwrap_or(filename)
                    .to_owned(),
                label: String::new(),
                enabled: true,
                priority,
            },
            matcher,
            placement: Some(PlacementRuleSection {
                floating: Some(floating),
                centered: Some(centered),
                workspace: None,
                output: None,
                initial_size,
            }),
            transparency: None,
            hdr: None,
        },
    }
}

fn make_tag_transparency_rule(filename: &str, tag: &str, opacity: f32) -> WindowRule {
    WindowRule {
        filename: filename.to_owned(),
        path: PathBuf::from(filename),
        layer: RuleSourceLayer::User,
        config: WindowRuleConfig {
            rule: RuleMeta {
                id: filename
                    .strip_suffix(".toml")
                    .unwrap_or(filename)
                    .to_owned(),
                label: String::new(),
                enabled: true,
                priority: 0,
            },
            matcher: WindowRuleMatch {
                tag: Some(MatchPattern::Exact(tag.to_owned())),
                ..WindowRuleMatch::default()
            },
            placement: None,
            transparency: Some(TransparencyRuleSection {
                mode: Some(TransparencyMode::Compositor),
                opacity: Some(opacity),
                ..TransparencyRuleSection::default()
            }),
            hdr: None,
        },
    }
}

fn repo_rules_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../rules")
}

fn single_window_id(state: &KylverState) -> WindowId {
    let ids: Vec<WindowId> = state.core.window_order().to_vec();
    assert_eq!(ids.len(), 1, "expected exactly 1 window");
    ids[0]
}

fn is_tiled_state(states: &[u32]) -> bool {
    let tiled_left = xdg_toplevel::State::TiledLeft as u32;
    let tiled_right = xdg_toplevel::State::TiledRight as u32;
    let tiled_top = xdg_toplevel::State::TiledTop as u32;
    let tiled_bottom = xdg_toplevel::State::TiledBottom as u32;
    states.contains(&tiled_left)
        && states.contains(&tiled_right)
        && states.contains(&tiled_top)
        && states.contains(&tiled_bottom)
}

#[test]
fn global_advertised_to_regular_and_sandboxed_clients() {
    let (mut display, mut state) = test_state("tag-globals", Size::new(1280, 720));
    let (reg_srv, _reg_conn, _reg_eq, reg_client) =
        connect_client(&mut display, &mut state, ClientState::default());
    assert_eq!(reg_client.tag_mgr_version, Some(1));
    assert!(reg_client.tag_mgr.is_some());

    let mut sandbox_data = ClientState::default();
    sandbox_data.security_context = Some(SecurityContext {
        sandbox_engine: Some("flatpak".to_owned()),
        app_id: Some("org.example.Sandbox".to_owned()),
        instance_id: Some("inst-1".to_owned()),
        creator_client_id: reg_srv.id(),
    });
    let (_sb_srv, _sb_conn, _sb_eq, sb_client) =
        connect_client(&mut display, &mut state, sandbox_data);
    assert_eq!(sb_client.tag_mgr_version, Some(1));
    assert!(sb_client.tag_mgr.is_some());
}

#[test]
fn sanitize_enforces_bounds_control_chars_and_preserves_unicode() {
    assert_eq!(sanitize_toplevel_tag(""), None);
    assert_eq!(sanitize_toplevel_tag("   "), None);
    assert_eq!(
        sanitize_toplevel_tag("  main window  "),
        Some("main window".to_owned())
    );
    assert_eq!(
        sanitize_toplevel_tag("e-mail composer"),
        Some("e-mail composer".to_owned())
    );
    assert_eq!(sanitize_toplevel_tag("bad\ntag"), None);
    assert_eq!(sanitize_toplevel_tag("bad\x1b[31m"), None);
    assert_eq!(sanitize_toplevel_tag("bad\0tag"), None);
    let max_tag = "a".repeat(MAX_TOPLEVEL_TAG_BYTES);
    assert_eq!(sanitize_toplevel_tag(&max_tag), Some(max_tag.clone()));
    assert_eq!(sanitize_toplevel_tag(&format!("{max_tag}b")), None);

    assert_eq!(sanitize_toplevel_description(""), None);
    assert_eq!(
        sanitize_toplevel_description("設定ウィンドウ"),
        Some("設定ウィンドウ".to_owned())
    );
    assert_eq!(sanitize_toplevel_description("line1\r\nline2"), None);
    let max_desc = "d".repeat(MAX_TOPLEVEL_DESCRIPTION_BYTES);
    assert_eq!(
        sanitize_toplevel_description(&max_desc),
        Some(max_desc.clone())
    );
    assert_eq!(sanitize_toplevel_description(&format!("{max_desc}x")), None);
}

#[test]
fn tag_and_description_remain_independent_and_survive_manager_destroy() {
    let (mut display, mut state) = test_state("tag-independence", Size::new(1280, 720));
    let (_srv, conn, mut eq, mut client) =
        connect_client(&mut display, &mut state, ClientState::default());
    let qh = eq.handle();
    let tag_mgr = client.tag_mgr.clone().expect("tag manager");
    let (wl_surface, _xdg_surface, toplevel) = make_toplevel(&client, &qh);

    tag_mgr.set_toplevel_tag(&toplevel, "settings".to_owned());
    tag_mgr.set_toplevel_description(&toplevel, "Preferences Window".to_owned());
    wl_surface.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let win_id = single_window_id(&state);
    let summary = &state.window_summaries()[0];
    assert_eq!(summary.tag.as_deref(), Some("settings"));
    assert_eq!(summary.description.as_deref(), Some("Preferences Window"));

    let json = serde_json::to_value(summary).expect("serialize summary");
    assert_eq!(json["tag"], "settings");
    assert_eq!(json["description"], "Preferences Window");
    let roundtrip: WindowSummary = serde_json::from_value(json).expect("deserialize summary");
    assert_eq!(roundtrip.tag.as_deref(), Some("settings"));
    assert_eq!(roundtrip.description.as_deref(), Some("Preferences Window"));

    let untagged_json = serde_json::to_value(WindowSummary::default()).expect("serialize empty");
    assert!(untagged_json.get("tag").is_none());
    assert!(untagged_json.get("description").is_none());

    tag_mgr.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let after_destroy = &state.window_summaries()[0];
    assert_eq!(after_destroy.tag.as_deref(), Some("settings"));
    assert_eq!(
        after_destroy.description.as_deref(),
        Some("Preferences Window")
    );
    assert_eq!(state.toplevel_tag.window_tag(win_id), "settings");

    let _registry2 = conn.display().get_registry(&qh, ());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let tag_mgr2 = client.tag_mgr.clone().expect("rebound tag manager");
    tag_mgr2.set_toplevel_tag(&toplevel, String::new());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let after_clear_tag = &state.window_summaries()[0];
    assert_eq!(after_clear_tag.tag, None);
    assert_eq!(
        after_clear_tag.description.as_deref(),
        Some("Preferences Window")
    );

    tag_mgr2.set_toplevel_description(&toplevel, "   ".to_owned());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let after_clear_desc = &state.window_summaries()[0];
    assert_eq!(after_clear_desc.tag, None);
    assert_eq!(after_clear_desc.description, None);
}

#[test]
fn pre_commit_tag_rule_applies_on_initial_configure_and_post_map_updates_reevaluate() {
    let (mut display, mut state) = test_state("tag-rules-flow", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    state.set_rules_store(WindowRuleStore::in_memory(vec![
        make_placement_rule(
            "pip.toml",
            0,
            WindowRuleMatch {
                tag: Some(MatchPattern::Exact("picture-in-picture".to_owned())),
                ..WindowRuleMatch::default()
            },
            true,
            true,
            Some([480, 270]),
        ),
        make_placement_rule(
            "inspector.toml",
            0,
            WindowRuleMatch {
                tag: Some(MatchPattern::Exact("inspector".to_owned())),
                ..WindowRuleMatch::default()
            },
            true,
            true,
            Some([640, 400]),
        ),
        make_tag_transparency_rule("dim-pip.toml", "picture-in-picture", 0.75),
    ]));

    let (_srv, conn, mut eq, mut client) =
        connect_client(&mut display, &mut state, ClientState::default());
    let qh = eq.handle();
    let tag_mgr = client.tag_mgr.clone().expect("tag manager");
    let (wl_surface, _xdg_surface, toplevel) = make_toplevel(&client, &qh);
    tag_mgr.set_toplevel_tag(&toplevel, "picture-in-picture".to_owned());
    wl_surface.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let win_id = single_window_id(&state);
    assert!(!is_tiled_state(&client.last_configure_states));
    assert_eq!(client.last_configure_size, (480, 270));
    assert!(state.core.window(win_id).expect("win").floating);
    assert_eq!(
        state.window_placement_source(win_id),
        PlacementSource::TagRule
    );
    assert_eq!(
        state
            .transparency_rule_match_for_window(win_id)
            .expect("tag transparency rule")
            .0
            .id(),
        "dim-pip"
    );

    let _buf = attach_shm_buffer(&client, &qh, &wl_surface, 480, 270);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let cfg_before_desc = client.configure_count;
    tag_mgr.set_toplevel_description(&toplevel, "Picture in Picture".to_owned());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(client.configure_count, cfg_before_desc);

    let insets = crate::ssd_input::floating_window_ssd_insets(
        &state,
        win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    tag_mgr.set_toplevel_tag(&toplevel, "inspector".to_owned());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let win = state.core.window(win_id).expect("inspector win");
    assert!(win.floating);
    assert_eq!(
        win.desired_pose.rect.width,
        640.0 + insets.left + insets.right
    );
    assert_eq!(
        win.desired_pose.rect.height,
        400.0 + insets.top + insets.bottom
    );
    assert!(state.transparency_rule_match_for_window(win_id).is_none());

    tag_mgr.set_toplevel_tag(&toplevel, String::new());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(
        !state
            .core
            .window(win_id)
            .expect("tiled after clear")
            .floating
    );
    assert_eq!(
        state.window_placement_source(win_id),
        PlacementSource::Default
    );

    tag_mgr.set_toplevel_tag(&toplevel, "picture-in-picture".to_owned());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let refloated = state.core.window(win_id).expect("refloated");
    assert!(refloated.floating);
    assert_eq!(
        refloated.desired_pose.rect.width,
        480.0 + insets.left + insets.right
    );
    assert_eq!(
        state.window_placement_source(win_id),
        PlacementSource::TagRule
    );
}

#[test]
fn tag_rule_overrides_bundled_settings_default_and_yields_to_user_and_session_restore() {
    let (mut display, mut state) = test_state("tag-precedence", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    state.reload_rules_from_dirs(vec![repo_rules_dir()], None);
    let mut rules = state.rules_store.rules().to_vec();
    rules.push(make_placement_rule(
        "main-tiled.toml",
        0,
        WindowRuleMatch {
            tag: Some(MatchPattern::Exact("main".to_owned())),
            ..WindowRuleMatch::default()
        },
        false,
        false,
        None,
    ));
    rules.push(make_placement_rule(
        "pip-float.toml",
        0,
        WindowRuleMatch {
            tag: Some(MatchPattern::Exact("pip".to_owned())),
            ..WindowRuleMatch::default()
        },
        true,
        true,
        Some([400, 225]),
    ));
    state.set_rules_store(WindowRuleStore::in_memory(rules));

    let (_srv, conn, mut eq, mut client) =
        connect_client(&mut display, &mut state, ClientState::default());
    let qh = eq.handle();
    let tag_mgr = client.tag_mgr.clone().expect("tag manager");
    let (wl_surface, _xdg_surface, toplevel) = make_toplevel(&client, &qh);
    toplevel.set_app_id("org.kylver.Settings".to_owned());
    wl_surface.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let win_id = single_window_id(&state);
    assert!(
        state
            .core
            .window(win_id)
            .expect("settings default")
            .floating
    );
    assert_eq!(state.window_placement_source(win_id), PlacementSource::Rule);
    let _buf = attach_shm_buffer(&client, &qh, &wl_surface, 1200, 760);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    tag_mgr.set_toplevel_tag(&toplevel, "main".to_owned());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(
        !state
            .core
            .window(win_id)
            .expect("overridden by tag rule")
            .floating
    );
    assert_eq!(
        state.window_placement_source(win_id),
        PlacementSource::TagRule
    );

    tag_mgr.set_toplevel_tag(&toplevel, String::new());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(
        state
            .core
            .window(win_id)
            .expect("restored to settings default")
            .floating
    );
    assert_eq!(state.window_placement_source(win_id), PlacementSource::Rule);

    state.dispatch(Action::ToggleFloating { id: win_id });
    assert_eq!(
        state.window_placement_source(win_id),
        PlacementSource::UserOverride
    );
    tag_mgr.set_toplevel_tag(&toplevel, "pip".to_owned());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(
        !state
            .core
            .window(win_id)
            .expect("user override must not be clobbered")
            .floating
    );
    assert_eq!(state.toplevel_tag.window_tag(win_id), "pip");

    state.record_window_placement(win_id, PlacementSource::SessionRestore, None);
    let _ = state.reevaluate_placement_for_tag(win_id);
    assert!(
        !state
            .core
            .window(win_id)
            .expect("session restore must not be clobbered")
            .floating
    );
    assert_eq!(
        state.window_placement_source(win_id),
        PlacementSource::SessionRestore
    );

    let server_toplevel = match state.windows.get(&win_id) {
        Some(crate::xwayland::ManagedWindow::Wayland(t)) => t.clone(),
        _ => panic!("expected wayland window"),
    };
    let restored = InitialPlacement::Float {
        centered: false,
        center_on_parent: false,
        initial_size: Some(Size::new(500, 300)),
    };
    let out_id = state.core.output_for_window(win_id).expect("output");
    let (resolved, source, _) = state.resolve_surface_placement_with_source(
        &server_toplevel,
        out_id,
        false,
        Some(restored),
    );
    assert_eq!(resolved, restored);
    assert_eq!(source, PlacementSource::SessionRestore);
}

#[test]
fn move_override_fullscreen_guard_unmap_remap_and_destroy_cleanup() {
    let (mut display, mut state) = test_state("tag-lifecycle", Size::new(1600, 900));
    state.set_rules_store(WindowRuleStore::in_memory(vec![make_placement_rule(
        "pip.toml",
        0,
        WindowRuleMatch {
            tag: Some(MatchPattern::Exact("pip".to_owned())),
            ..WindowRuleMatch::default()
        },
        true,
        true,
        Some([400, 225]),
    )]));

    let (_srv, conn, mut eq, mut client) =
        connect_client(&mut display, &mut state, ClientState::default());
    let qh = eq.handle();
    let tag_mgr = client.tag_mgr.clone().expect("tag manager");
    let (wl_surface, xdg_surface, toplevel) = make_toplevel(&client, &qh);
    tag_mgr.set_toplevel_tag(&toplevel, "pip".to_owned());
    wl_surface.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let win_id = single_window_id(&state);
    let server_wl = match state.windows.get(&win_id) {
        Some(crate::xwayland::ManagedWindow::Wayland(t)) => t.wl_surface().clone(),
        _ => panic!("expected wayland window"),
    };
    let _buf = attach_shm_buffer(&client, &qh, &wl_surface, 400, 225);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(state.core.window(win_id).expect("floating").floating);

    state.dispatch(Action::SetFullscreen {
        id: win_id,
        fullscreen: true,
    });
    tag_mgr.set_toplevel_tag(&toplevel, String::new());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(state.core.window(win_id).expect("stays fs").fullscreen);

    state.dispatch(Action::SetFullscreen {
        id: win_id,
        fullscreen: false,
    });
    tag_mgr.set_toplevel_tag(&toplevel, "pip".to_owned());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let custom_rect = Rect::new(50.0, 80.0, 420.0, 250.0);
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: custom_rect,
    });
    state.dispatch(Action::BeginMove {
        window: win_id,
        pointer: (100.0, 100.0),
    });
    state.dispatch(Action::EndGrab);
    assert_eq!(
        state.window_placement_source(win_id),
        PlacementSource::UserOverride
    );
    tag_mgr.set_toplevel_tag(&toplevel, String::new());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(
        state
            .core
            .window(win_id)
            .expect("manual move protects float state")
            .floating
    );

    tag_mgr.set_toplevel_tag(&toplevel, "pip".to_owned());
    wl_surface.attach(None, 0, 0);
    wl_surface.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(state.core.window_order().is_empty());
    assert_eq!(
        surface_toplevel_record(&server_wl).tag.as_deref(),
        Some("pip")
    );
    assert!(!state.window_placement_sources.contains_key(&win_id));

    let _buf2 = attach_shm_buffer(&client, &qh, &wl_surface, 400, 225);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let remapped_id = single_window_id(&state);
    assert!(state.core.window(remapped_id).expect("remapped").floating);
    assert_eq!(state.toplevel_tag.window_tag(remapped_id), "pip");

    toplevel.destroy();
    xdg_surface.destroy();
    wl_surface.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(state.core.window_order().is_empty());
    assert_eq!(surface_toplevel_record(&server_wl).tag, None);
    assert_eq!(surface_toplevel_record(&server_wl).description, None);
    assert!(state.window_placement_sources.is_empty());
    assert!(state.window_placement_rule_ids.is_empty());
}

#[test]
fn multiple_windows_can_share_tag_independently() {
    let (mut display, mut state) = test_state("tag-shared", Size::new(1600, 900));
    let (_srv, conn, mut eq, mut client) =
        connect_client(&mut display, &mut state, ClientState::default());
    let qh = eq.handle();
    let tag_mgr = client.tag_mgr.clone().expect("tag manager");

    let (s1, _x1, t1) = make_toplevel(&client, &qh);
    let (s2, _x2, t2) = make_toplevel(&client, &qh);
    tag_mgr.set_toplevel_tag(&t1, "workspace-tool".to_owned());
    tag_mgr.set_toplevel_tag(&t2, "workspace-tool".to_owned());
    s1.commit();
    s2.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let summaries = state.window_summaries();
    assert_eq!(summaries.len(), 2);
    assert!(
        summaries
            .iter()
            .all(|s| s.tag.as_deref() == Some("workspace-tool"))
    );

    tag_mgr.set_toplevel_tag(&t1, String::new());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let after = state.window_summaries();
    let tagged_count = after
        .iter()
        .filter(|s| s.tag.as_deref() == Some("workspace-tool"))
        .count();
    let cleared_count = after.iter().filter(|s| s.tag.is_none()).count();
    assert_eq!(tagged_count, 1);
    assert_eq!(cleared_count, 1);
}

#[test]
fn begin_resize_detaching_sole_tiled_window_records_user_override() {
    let (mut display, mut state) = test_state("tag-resize-detach", Size::new(1600, 900));
    state.set_rules_store(WindowRuleStore::in_memory(vec![make_placement_rule(
        "tiled.toml",
        0,
        WindowRuleMatch {
            tag: Some(MatchPattern::Exact("tiled".to_owned())),
            ..WindowRuleMatch::default()
        },
        false,
        false,
        None,
    )]));
    let (_srv, conn, mut eq, mut client) =
        connect_client(&mut display, &mut state, ClientState::default());
    let qh = eq.handle();
    let tag_mgr = client.tag_mgr.clone().expect("tag manager");

    let (wl_surface, _xdg_surface, toplevel) = make_toplevel(&client, &qh);
    wl_surface.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let win_id = single_window_id(&state);
    let _buf = attach_shm_buffer(&client, &qh, &wl_surface, 640, 480);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let rect = state.core.window(win_id).expect("window").desired_pose.rect;
    state.dispatch(Action::BeginResize {
        window: win_id,
        pointer: (rect.x + rect.width, rect.y + rect.height),
        edges: Some(ResizeEdges::BOTTOM_RIGHT),
    });
    state.dispatch(Action::EndGrab);
    assert!(state.core.window(win_id).expect("floated").floating);
    assert_eq!(
        state.window_placement_source(win_id),
        PlacementSource::UserOverride
    );

    tag_mgr.set_toplevel_tag(&toplevel, "tiled".to_owned());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(
        state.core.window(win_id).expect("stays floating").floating,
        "tag rule must not clobber window floated by BeginResize"
    );
}

#[test]
fn noop_grab_and_toggle_while_fullscreen_or_stashed_do_not_stamp_user_override() {
    let (mut display, mut state) = test_state("tag-noop-override", Size::new(1600, 900));
    state.set_rules_store(WindowRuleStore::in_memory(vec![make_placement_rule(
        "pip.toml",
        0,
        WindowRuleMatch {
            tag: Some(MatchPattern::Exact("pip".to_owned())),
            ..WindowRuleMatch::default()
        },
        true,
        true,
        Some([420, 260]),
    )]));
    let (_srv, conn, mut eq, mut client) =
        connect_client(&mut display, &mut state, ClientState::default());
    let qh = eq.handle();
    let tag_mgr = client.tag_mgr.clone().expect("tag manager");

    let (wl_surface, _xdg_surface, toplevel) = make_toplevel(&client, &qh);
    tag_mgr.set_toplevel_tag(&toplevel, "pip".to_owned());
    wl_surface.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let win_id = single_window_id(&state);
    let _buf = attach_shm_buffer(&client, &qh, &wl_surface, 420, 260);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(
        state.window_placement_source(win_id),
        PlacementSource::TagRule
    );

    state.dispatch(Action::SetFullscreen {
        id: win_id,
        fullscreen: true,
    });
    state.dispatch(Action::BeginMove {
        window: win_id,
        pointer: (200.0, 200.0),
    });
    state.dispatch(Action::BeginResize {
        window: win_id,
        pointer: (400.0, 400.0),
        edges: Some(ResizeEdges::BOTTOM_RIGHT),
    });
    assert_eq!(
        state.window_placement_source(win_id),
        PlacementSource::TagRule
    );
    state.dispatch(Action::SetFullscreen {
        id: win_id,
        fullscreen: false,
    });

    state.dispatch(Action::StashWindow(win_id));
    state.dispatch(Action::ToggleFloating { id: win_id });
    state.dispatch(Action::BeginMove {
        window: win_id,
        pointer: (200.0, 200.0),
    });
    assert_eq!(
        state.window_placement_source(win_id),
        PlacementSource::TagRule
    );
    let ws = state.core.window(win_id).expect("stashed").workspace;
    state.dispatch(Action::UnstashWindow {
        id: win_id,
        target_workspace: ws,
    });

    tag_mgr.set_toplevel_tag(&toplevel, String::new());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(
        !state.core.window(win_id).expect("unstashed").floating,
        "clearing tag after unstash must still re-evaluate placement"
    );
}

#[test]
fn sanitize_rejects_oversized_padded_control_and_bidi_chars_before_trim() {
    let padded_over = format!(" {} ", "a".repeat(MAX_TOPLEVEL_TAG_BYTES));
    assert_eq!(sanitize_toplevel_tag(&padded_over), None);
    let desc_over = format!(" {} ", "d".repeat(MAX_TOPLEVEL_DESCRIPTION_BYTES));
    assert_eq!(sanitize_toplevel_description(&desc_over), None);
    for bad in [
        "\nfoo",
        "foo\n",
        "\tfoo",
        "foo\t",
        "a\u{2028}b",
        "a\u{2029}b",
        "a\u{202E}b",
        "a\u{2066}b",
        "a\u{200F}b",
    ] {
        assert_eq!(sanitize_toplevel_tag(bad), None, "tag {bad:?}");
        assert_eq!(sanitize_toplevel_description(bad), None, "desc {bad:?}");
    }
    assert_eq!(sanitize_toplevel_tag("  ok  ").as_deref(), Some("ok"));
}

#[test]
fn end_grab_detach_and_floating_layout_grab_stamp_user_override() {
    let (mut display, mut state) = test_state("tag-endgrab-floatws", Size::new(1600, 900));
    state.set_rules_store(WindowRuleStore::in_memory(vec![make_placement_rule(
        "tiled.toml",
        0,
        WindowRuleMatch {
            tag: Some(MatchPattern::Exact("tiled".to_owned())),
            ..WindowRuleMatch::default()
        },
        false,
        false,
        None,
    )]));
    let (_srv, conn, mut eq, mut client) =
        connect_client(&mut display, &mut state, ClientState::default());
    let qh = eq.handle();
    let tag_mgr = client.tag_mgr.clone().expect("tag manager");

    let (wl_surface, _xdg_surface, toplevel) = make_toplevel(&client, &qh);
    wl_surface.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let win_id = single_window_id(&state);
    let _buf = attach_shm_buffer(&client, &qh, &wl_surface, 640, 480);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    state.dispatch(Action::BeginMove {
        window: win_id,
        pointer: (200.0, 200.0),
    });
    state.dispatch(Action::UpdateGrab {
        pointer: (220.0, 220.0),
    });
    state.dispatch(Action::EndGrab);
    assert!(state.core.window(win_id).expect("detached").floating);
    assert_eq!(
        state.window_placement_source(win_id),
        PlacementSource::UserOverride
    );
    tag_mgr.set_toplevel_tag(&toplevel, "tiled".to_owned());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(state.core.window(win_id).expect("stays floating").floating);

    // Floating-layout workspace grab also stamps UserOverride even while win.floating stays false.
    let mut layouts = state.core.available_layouts().to_vec();
    if !layouts.iter().any(|id| id == "kylver.floating") {
        layouts.push("kylver.floating".to_owned());
    }
    let default_layout = layouts
        .first()
        .cloned()
        .unwrap_or_else(|| "kylver.master".to_owned());
    state.dispatch(Action::SetAvailableLayouts {
        layouts,
        default_layout,
    });
    state.dispatch(Action::SwitchWorkspace(2));
    state.dispatch(Action::SetWorkspaceLayout("kylver.floating".into()));
    assert!(state.core.is_workspace_floating_layout(2));
    let (wl_s2, _xdg_s2, _tl_s2) = make_toplevel(&client, &qh);
    wl_s2.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let win2 = *state
        .core
        .window_order()
        .iter()
        .find(|&&id| id != win_id)
        .expect("second window");
    let _buf2 = attach_shm_buffer(&client, &qh, &wl_s2, 500, 400);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(
        !state
            .core
            .window(win2)
            .expect("floating layout win")
            .floating
    );
    state.dispatch(Action::BeginMove {
        window: win2,
        pointer: (100.0, 100.0),
    });
    assert_eq!(
        state.window_placement_source(win2),
        PlacementSource::UserOverride
    );
    state.dispatch(Action::EndGrab);
}

#[test]
fn rule_id_suppressed_for_restore_and_modal_and_guards_block_reeval() {
    let (mut display, mut state) = test_state("tag-guards-and-ruleid", Size::new(1600, 900));
    let mut rule_a = make_placement_rule(
        "rule-a.toml",
        0,
        WindowRuleMatch {
            tag: Some(MatchPattern::Exact("a".to_owned())),
            ..WindowRuleMatch::default()
        },
        true,
        true,
        None,
    );
    rule_a.config.rule.id = "shared-id".to_owned();
    let mut rule_b = make_placement_rule(
        "rule-b.toml",
        0,
        WindowRuleMatch {
            tag: Some(MatchPattern::Exact("b".to_owned())),
            ..WindowRuleMatch::default()
        },
        true,
        false,
        None,
    );
    rule_b.config.rule.id = "shared-id".to_owned();
    state.set_rules_store(WindowRuleStore::in_memory(vec![rule_a, rule_b]));

    let input = kylver_core::rules::WindowRuleInput {
        tag: "a",
        ..kylver_core::rules::WindowRuleInput::default()
    };
    let (_, src_restore, rid_restore) = state.resolve_placement_decision_for_inputs(
        input,
        kylver_core::rules::DialogSignals::default(),
        Some(InitialPlacement::Tiled),
    );
    assert_eq!(src_restore, PlacementSource::SessionRestore);
    assert_eq!(rid_restore, None);

    let (_, src_modal, rid_modal) = state.resolve_placement_decision_for_inputs(
        input,
        kylver_core::rules::DialogSignals {
            is_modal: true,
            ..kylver_core::rules::DialogSignals::default()
        },
        None,
    );
    assert_eq!(src_modal, PlacementSource::Default);
    assert_eq!(rid_modal, None);

    let (_srv, conn, mut eq, mut client) =
        connect_client(&mut display, &mut state, ClientState::default());
    let qh = eq.handle();
    let tag_mgr = client.tag_mgr.clone().expect("tag manager");
    let (wl_surface, _xdg_surface, toplevel) = make_toplevel(&client, &qh);
    tag_mgr.set_toplevel_tag(&toplevel, "a".to_owned());
    wl_surface.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let win_id = single_window_id(&state);
    let _buf = attach_shm_buffer(&client, &qh, &wl_surface, 400, 300);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let rect_a = state.core.window(win_id).expect("win a").desired_pose.rect;
    assert!(rect_a.x > 0.0);

    // Distinct files sharing [rule] id still re-evaluate centered change when initial_size is None.
    tag_mgr.set_toplevel_tag(&toplevel, "b".to_owned());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let rect_b = state.core.window(win_id).expect("win b").desired_pose.rect;
    assert_eq!(rect_b.x, 0.0);

    // Locked, overview, and active-grab guards prevent re-evaluation mutating state.
    state.dispatch(Action::LockSession);
    tag_mgr.set_toplevel_tag(&toplevel, String::new());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(
        state
            .core
            .window(win_id)
            .expect("locked stays floating")
            .floating
    );
    state.dispatch(Action::SessionUnlocked);

    state.dispatch(Action::OpenOverview);
    assert!(!state.reevaluate_placement_for_tag(win_id));
    state.dispatch(Action::CloseOverview {
        mode: kylver_core::CloseOverviewMode::Cancel,
    });

    state.dispatch(Action::BeginMove {
        window: win_id,
        pointer: (100.0, 100.0),
    });
    assert!(!state.reevaluate_placement_for_tag(win_id));
    assert_eq!(state.core.grabbed_window(), Some(win_id));
    state.dispatch(Action::CancelGrab);
}

#[test]
fn pending_float_to_tiled_tag_change_reconciles_client_maximize() {
    let (mut display, mut state) = test_state("tag-pending-max", Size::new(1600, 900));
    state.set_rules_store(WindowRuleStore::in_memory(vec![
        make_placement_rule(
            "float.toml",
            0,
            WindowRuleMatch {
                tag: Some(MatchPattern::Exact("float".to_owned())),
                ..WindowRuleMatch::default()
            },
            true,
            true,
            Some([500, 320]),
        ),
        make_placement_rule(
            "tiled.toml",
            0,
            WindowRuleMatch {
                tag: Some(MatchPattern::Exact("tiled".to_owned())),
                ..WindowRuleMatch::default()
            },
            false,
            false,
            None,
        ),
    ]));
    let (_srv, conn, mut eq, mut client) =
        connect_client(&mut display, &mut state, ClientState::default());
    let qh = eq.handle();
    let tag_mgr = client.tag_mgr.clone().expect("tag manager");
    let (wl_surface, _xdg_surface, toplevel) = make_toplevel(&client, &qh);
    tag_mgr.set_toplevel_tag(&toplevel, "float".to_owned());
    toplevel.set_maximized();
    wl_surface.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let win_id = single_window_id(&state);
    assert!(state.core.window(win_id).expect("float").floating);
    assert!(state.core.window(win_id).expect("max").maximized);

    tag_mgr.set_toplevel_tag(&toplevel, "tiled".to_owned());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let win = state.core.window(win_id).expect("tiled");
    assert!(!win.floating);
    assert!(!win.maximized);
}

#[test]
fn float_to_float_centered_change_without_initial_size_preserves_existing_rect_size() {
    let (mut display, mut state) = test_state("tag-nosize-recenter", Size::new(1600, 900));
    state.set_rules_store(WindowRuleStore::in_memory(vec![
        make_placement_rule(
            "panel.toml",
            0,
            WindowRuleMatch {
                tag: Some(MatchPattern::Exact("panel".to_owned())),
                ..WindowRuleMatch::default()
            },
            true,
            false,
            Some([520, 300]),
        ),
        make_placement_rule(
            "nosize-center.toml",
            0,
            WindowRuleMatch {
                tag: Some(MatchPattern::Exact("nosize-center".to_owned())),
                ..WindowRuleMatch::default()
            },
            true,
            true,
            None,
        ),
    ]));
    let (_srv, conn, mut eq, mut client) =
        connect_client(&mut display, &mut state, ClientState::default());
    let qh = eq.handle();
    let tag_mgr = client.tag_mgr.clone().expect("tag manager");

    let (wl_surface, _xdg_surface, toplevel) = make_toplevel(&client, &qh);
    wl_surface.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let win_id = single_window_id(&state);
    let _buf = attach_shm_buffer(&client, &qh, &wl_surface, 640, 420);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    tag_mgr.set_toplevel_tag(&toplevel, "panel".to_owned());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let panel_rect = state
        .core
        .window(win_id)
        .expect("panel")
        .floating_rect
        .expect("panel rect");
    assert_eq!(panel_rect.x, 0.0);
    assert_eq!(panel_rect.y, 0.0);

    // Client has not yet committed a 520x300 buffer; recentering must keep panel_rect's size.
    tag_mgr.set_toplevel_tag(&toplevel, "nosize-center".to_owned());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let recentered = state
        .core
        .window(win_id)
        .expect("recentered")
        .floating_rect
        .expect("recentered rect");
    assert_eq!(recentered.width, panel_rect.width);
    assert_eq!(recentered.height, panel_rect.height);
    assert!(recentered.x > 0.0);
    assert!(recentered.y > 0.0);
}

fn write_layered_rule(dir: &std::path::Path, name: &str, priority: i32, matcher: &str) {
    let body = format!(
        "[rule]\npriority = {priority}\n\n[match]\n{matcher}\n\n[placement]\nfloating = false\n\n[transparency]\nopacity = 0.8\n"
    );
    std::fs::write(dir.join(name), body).expect("write rule");
}

fn assert_winning_rule(state: &KylverState, id: WindowId, expected: &str) {
    let placement = state.window_placement_rule_id(id).expect("placement rule");
    assert!(
        placement.ends_with(expected),
        "placement won by {placement}"
    );
    let (transparency, _) = state
        .transparency_rule_match_for_window(id)
        .expect("transparency rule");
    assert!(
        transparency.path.ends_with(expected),
        "transparency won by {}",
        transparency.path.display()
    );
}

#[test]
fn loaded_source_layer_then_priority_decide_placement_and_transparency() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (sys_dir, user_dir) = (tmp.path().join("sys"), tmp.path().join("user"));
    std::fs::create_dir_all(&sys_dir).expect("mkdir sys");
    std::fs::create_dir_all(&user_dir).expect("mkdir user");
    let app = "app_id = { mode = \"exact\", value = \"org.test.App\" }";
    let tag = "tag = { mode = \"exact\", value = \"pip\" }";
    let any_app = "app_id = { mode = \"glob\", value = \"org.test.*\" }";
    write_layered_rule(&sys_dir, "z-sys.toml", 100, app);
    write_layered_rule(&sys_dir, "z-sys-tag.toml", 100, tag);
    write_layered_rule(&user_dir, "a-user.toml", -10, any_app);

    let (mut display, mut state) = test_state("rule-layer-precedence", Size::new(1600, 900));
    state.reload_rules_from_dirs(vec![sys_dir, user_dir.clone()], Some(user_dir.clone()));
    assert!(state.rules_store.last_errors().is_empty());

    let (_srv, conn, mut eq, mut client) =
        connect_client(&mut display, &mut state, ClientState::default());
    let qh = eq.handle();
    let tag_mgr = client.tag_mgr.clone().expect("tag manager");
    let (wl_surface, _xdg_surface, toplevel) = make_toplevel(&client, &qh);
    toplevel.set_app_id("org.test.App".to_owned());
    wl_surface.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let win_id = single_window_id(&state);
    let _buf = attach_shm_buffer(&client, &qh, &wl_surface, 400, 300);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_winning_rule(&state, win_id, "user/a-user.toml");

    write_layered_rule(&user_dir, "b-user-tag.toml", -20, tag);
    assert!(state.rules_store.reload().is_empty());
    tag_mgr.set_toplevel_tag(&toplevel, "pip".to_owned());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_winning_rule(&state, win_id, "user/a-user.toml");

    write_layered_rule(&user_dir, "b-user-tag.toml", -10, tag);
    assert!(state.rules_store.reload().is_empty());
    let _ = state.reevaluate_placement_for_tag(win_id);
    assert_winning_rule(&state, win_id, "user/b-user-tag.toml");
}
