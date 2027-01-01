// SPDX-License-Identifier: MIT

use std::{
    os::unix::net::UnixStream,
    sync::Arc,
    time::{Duration, Instant},
};

use kylver_core::{Action, Size};
use kylver_protocol::wayland::{
    client::{
        kylver_portal_bridge_manager_v1::{
            InhibitFlag, KylverPortalBridgeManagerV1, WallpaperTarget,
        },
        kylver_portal_inhibit_v1::KylverPortalInhibitV1,
        kylver_portal_session_monitor_v1::{self, KylverPortalSessionMonitorV1, SessionState},
        kylver_portal_wallpaper_request_v1::{
            self, ErrorCode as WallpaperErrorCode, KylverPortalWallpaperRequestV1,
        },
    },
    server::kylver_portal_session_monitor_v1::SessionState as ServerSessionState,
};
use smithay::reexports::wayland_server::{Client, Display};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    protocol::{wl_compositor::WlCompositor, wl_registry, wl_seat::WlSeat, wl_surface::WlSurface},
};
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};

use crate::state::{ClientState, KylverState};

#[derive(Debug, Clone, PartialEq, Eq)]
enum WallpaperReply {
    Done,
    Failed(WallpaperErrorCode, String),
}

#[derive(Default)]
struct BridgeTestClient {
    manager: Option<KylverPortalBridgeManagerV1>,
    compositor: Option<WlCompositor>,
    seat: Option<WlSeat>,
    idle_inhibit_mgr: Option<ZwpIdleInhibitManagerV1>,
    session_states: Vec<SessionState>,
    screensaver_states: Vec<bool>,
    wallpaper_replies: Vec<WallpaperReply>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for BridgeTestClient {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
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
                "kylver_portal_bridge_manager_v1" if state.manager.is_none() => {
                    state.manager = Some(registry.bind(name, version.min(2), qh, ()));
                }
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "zwp_idle_inhibit_manager_v1" if state.idle_inhibit_mgr.is_none() => {
                    state.idle_inhibit_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<KylverPortalSessionMonitorV1, ()> for BridgeTestClient {
    fn event(
        state: &mut Self,
        _proxy: &KylverPortalSessionMonitorV1,
        event: kylver_portal_session_monitor_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            kylver_portal_session_monitor_v1::Event::StateChanged {
                state: WEnum::Value(next),
            } => state.session_states.push(next),
            kylver_portal_session_monitor_v1::Event::ScreensaverActiveChanged { active } => {
                state.screensaver_states.push(active != 0);
            }
            _ => {}
        }
    }
}

impl Dispatch<KylverPortalWallpaperRequestV1, ()> for BridgeTestClient {
    fn event(
        state: &mut Self,
        _proxy: &KylverPortalWallpaperRequestV1,
        event: kylver_portal_wallpaper_request_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            kylver_portal_wallpaper_request_v1::Event::Done => {
                state.wallpaper_replies.push(WallpaperReply::Done);
            }
            kylver_portal_wallpaper_request_v1::Event::Failed {
                code: WEnum::Value(code),
                message,
            } => {
                state
                    .wallpaper_replies
                    .push(WallpaperReply::Failed(code, message));
            }
            _ => {}
        }
    }
}

delegate_noop!(BridgeTestClient: ignore KylverPortalBridgeManagerV1);
delegate_noop!(BridgeTestClient: ignore KylverPortalInhibitV1);
delegate_noop!(BridgeTestClient: ignore WlCompositor);
delegate_noop!(BridgeTestClient: ignore WlSurface);
delegate_noop!(BridgeTestClient: ignore WlSeat);
delegate_noop!(BridgeTestClient: ignore ZwpIdleInhibitManagerV1);
delegate_noop!(BridgeTestClient: ignore ZwpIdleInhibitorV1);

struct BridgeFixture {
    display: Display<KylverState>,
    state: KylverState,
    _server_client: Client,
    conn: Connection,
    queue: EventQueue<BridgeTestClient>,
    qh: QueueHandle<BridgeTestClient>,
    client: BridgeTestClient,
    _registry: wl_registry::WlRegistry,
}

impl BridgeFixture {
    fn new(name: &str) -> Self {
        Self::new_with_store(name, None)
    }

    fn new_with_store(name: &str, theme_store: Option<kylver_tokens::ThemeStore>) -> Self {
        let display: Display<KylverState> = Display::new().expect("display");
        let state = match theme_store {
            Some(store) => KylverState::new_with_config_paths(
                display.handle(),
                name.to_owned(),
                Size::new(1280, 720),
                false,
                None,
                None,
                None,
                store,
                None,
                None,
            ),
            None => KylverState::new(
                display.handle(),
                name.to_owned(),
                Size::new(1280, 720),
                false,
                None,
                None,
                None,
            ),
        }
        .expect("state");
        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::trusted_portal()))
            .expect("insert client");
        let conn = Connection::from_socket(client_sock).expect("connect");
        let queue = conn.new_event_queue::<BridgeTestClient>();
        let qh = queue.handle();
        let client = BridgeTestClient::default();
        let _registry = conn.display().get_registry(&qh, ());
        let mut fixture = Self {
            display,
            state,
            _server_client,
            conn,
            queue,
            qh,
            client,
            _registry,
        };
        fixture.pump();
        fixture
    }

    fn dispatch_no_wait(&mut self) {
        let _ = self.conn.flush();
        self.display
            .dispatch_clients(&mut self.state)
            .expect("dispatch server");
        self.display.flush_clients().expect("flush server");
        if let Some(guard) = self.queue.prepare_read() {
            let _ = guard.read();
        }
        self.queue
            .dispatch_pending(&mut self.client)
            .expect("dispatch client");
    }

    fn pump(&mut self) {
        let Self {
            display,
            state,
            conn,
            queue,
            client,
            ..
        } = self;
        for _ in 0..4 {
            let _ = conn.flush();
            display.dispatch_clients(state).expect("dispatch server");
            let _ = state.poll_portal_wallpaper_requests();
            display.flush_clients().expect("flush server");
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(client).expect("dispatch client");
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while state.has_pending_portal_wallpaper_jobs() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            let _ = state.poll_portal_wallpaper_requests();
            display.flush_clients().expect("flush server");
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(client).expect("dispatch client");
        }
    }

    fn manager(&self) -> KylverPortalBridgeManagerV1 {
        self.client
            .manager
            .clone()
            .expect("kylver_portal_bridge_manager_v1 global")
    }
}

#[test]
fn portal_inhibit_honors_flags_snapshots_and_coexists_with_surface_inhibitor() {
    let mut fx = BridgeFixture::new("portal-bridge-flags");
    let mgr = fx.manager();

    let logout_only = mgr.create_inhibit_handle(
        "org.example.Logout".to_owned(),
        "unsaved work".to_owned(),
        InhibitFlag::Logout as u32 | InhibitFlag::UserSwitch as u32,
        &fx.qh,
        (),
    );
    fx.pump();
    assert!(!fx.state.idle_tracker.is_inhibited());
    assert!(fx.state.idle_tracker.has_portal_logout_inhibitor());
    assert!(fx.state.idle_tracker.has_portal_user_switch_inhibitor());
    assert!(!fx.state.idle_tracker.has_portal_suspend_inhibitor());
    assert!(!fx.state.idle_tracker.has_portal_idle_inhibitor());
    assert!(fx.state.compositor_snapshot().wayland_inhibitors.is_empty());

    let idle_handle = mgr.create_inhibit_handle(
        "org.mozilla.firefox".to_owned(),
        "video playback".to_owned(),
        InhibitFlag::Idle as u32,
        &fx.qh,
        (),
    );
    fx.pump();
    assert!(fx.state.idle_tracker.is_inhibited());
    assert!(fx.state.idle_tracker.has_portal_idle_inhibitor());
    assert_eq!(
        fx.state.compositor_snapshot().wayland_inhibitors,
        vec!["org.mozilla.firefox".to_owned()]
    );
    assert!(
        fx.state
            .public_compositor_snapshot()
            .wayland_inhibitors
            .is_empty()
    );

    let compositor = fx.client.compositor.clone().expect("wl_compositor");
    let surface = compositor.create_surface(&fx.qh, ());
    let surface_inhibitor = fx
        .client
        .idle_inhibit_mgr
        .clone()
        .expect("zwp_idle_inhibit_manager_v1")
        .create_inhibitor(&surface, &fx.qh, ());
    fx.pump();
    assert!(fx.state.idle_tracker.is_inhibited());
    assert_eq!(fx.state.idle_tracker.total_inhibitor_count(), 3);

    idle_handle.destroy();
    fx.pump();
    assert!(
        fx.state.idle_tracker.is_inhibited(),
        "surface inhibitor must keep idle inhibited after portal idle handle drops"
    );
    assert!(!fx.state.idle_tracker.has_portal_idle_inhibitor());

    let suspend_handle = mgr.create_inhibit_handle(
        "com.valvesoftware.Steam".to_owned(),
        "game active".to_owned(),
        InhibitFlag::Suspend as u32,
        &fx.qh,
        (),
    );
    fx.pump();
    assert!(fx.state.idle_tracker.has_portal_suspend_inhibitor());
    assert!(fx.state.idle_tracker.is_inhibited());

    surface_inhibitor.destroy();
    fx.pump();
    assert!(
        fx.state.idle_tracker.is_inhibited(),
        "portal Suspend inhibitor must keep idle inhibited after surface inhibitor drops"
    );
    assert_eq!(
        fx.state.compositor_snapshot().wayland_inhibitors,
        vec!["com.valvesoftware.Steam".to_owned()]
    );

    suspend_handle.destroy();
    logout_only.destroy();
    fx.pump();
    assert!(!fx.state.idle_tracker.is_inhibited());
    assert_eq!(fx.state.idle_tracker.portal_inhibitor_count(), 0);
    assert_eq!(fx.state.idle_tracker.total_inhibitor_count(), 0);
}

#[test]
fn portal_inhibit_cleans_up_deterministically_on_client_disconnect() {
    let mut fx = BridgeFixture::new("portal-bridge-disconnect");
    let mgr = fx.manager();
    let _inhibit = mgr.create_inhibit_handle(
        "org.videolan.VLC".to_owned(),
        "watching film".to_owned(),
        InhibitFlag::Idle as u32 | InhibitFlag::Suspend as u32,
        &fx.qh,
        (),
    );
    let _monitor = mgr.create_session_monitor(&fx.qh, ());
    fx.pump();

    assert!(fx.state.idle_tracker.is_inhibited());
    assert_eq!(fx.state.idle_tracker.portal_inhibitor_count(), 1);
    assert_eq!(fx.state.portal_bridge.monitor_count(), 1);

    let BridgeFixture {
        mut display,
        mut state,
        conn,
        queue,
        _registry,
        ..
    } = fx;
    drop(_inhibit);
    drop(_monitor);
    drop(mgr);
    drop(_registry);
    drop(queue);
    drop(conn);

    display.dispatch_clients(&mut state).expect("dispatch EOF");
    state.poll_idle_notifications(Instant::now() + Duration::from_secs(1));

    assert!(!state.idle_tracker.is_inhibited());
    assert_eq!(state.idle_tracker.portal_inhibitor_count(), 0);
    assert_eq!(state.portal_bridge.monitor_count(), 0);
}

#[test]
fn portal_inhibit_rejects_empty_and_unknown_flags_with_protocol_error() {
    for (label, bad_flags) in [("empty", 0_u32), ("unknown", 16_u32)] {
        let mut fx = BridgeFixture::new(&format!("portal-bridge-bad-flags-{label}"));
        let mgr = fx.manager();
        let _bad = mgr.create_inhibit_handle(
            "org.example.Bad".to_owned(),
            "bad flags".to_owned(),
            bad_flags,
            &fx.qh,
            (),
        );
        let _ = fx.conn.flush();
        fx.display
            .dispatch_clients(&mut fx.state)
            .expect("dispatch invalid_flags");
        fx.display.flush_clients().expect("flush protocol error");

        if let Some(guard) = fx.queue.prepare_read() {
            let _ = guard.read();
        }
        let _ = fx.queue.dispatch_pending(&mut fx.client);
        let protocol_err = fx
            .conn
            .protocol_error()
            .expect("expected invalid_flags protocol error from compositor");
        assert_eq!(protocol_err.code, 0);
        assert_eq!(protocol_err.object_interface, mgr.id().interface().name);
        assert_eq!(fx.state.idle_tracker.portal_inhibitor_count(), 0);
    }
}

#[test]
fn portal_session_monitor_emits_lifecycle_and_lock_transitions_and_tracks_responses() {
    let mut fx = BridgeFixture::new("portal-bridge-monitor");
    let mgr = fx.manager();
    let monitor = mgr.create_session_monitor(&fx.qh, ());
    fx.pump();

    assert_eq!(fx.client.session_states, vec![SessionState::Running]);
    assert_eq!(fx.client.screensaver_states, vec![false]);

    assert!(fx.state.begin_portal_query_end());
    fx.pump();
    assert_eq!(
        fx.client.session_states,
        vec![SessionState::Running, SessionState::QueryEnd]
    );
    assert!(!fx.state.portal_bridge.all_monitors_responded_query_end());

    monitor.query_end_response();
    fx.pump();
    assert!(fx.state.portal_bridge.all_monitors_responded_query_end());

    assert!(fx.state.cancel_portal_query_end());
    fx.pump();
    assert_eq!(
        fx.client.session_states,
        vec![
            SessionState::Running,
            SessionState::QueryEnd,
            SessionState::Running
        ]
    );

    fx.state.dispatch(Action::LockSession);
    fx.pump();
    assert_eq!(fx.client.screensaver_states, vec![false, true]);

    fx.state.dispatch(Action::Quit);
    fx.pump();
    assert_eq!(
        fx.state.portal_bridge.session_state(),
        ServerSessionState::Ending
    );
    assert_eq!(
        fx.client.session_states.last().copied(),
        Some(SessionState::Ending)
    );

    monitor.destroy();
    fx.pump();
    assert_eq!(fx.state.portal_bridge.monitor_count(), 0);
}

#[test]
fn portal_logout_inhibitor_removal_clears_cached_active_portal_flags() {
    let mut fx = BridgeFixture::new("portal-bridge-logout-clear");
    let mgr = fx.manager();
    let logout = mgr.create_inhibit_handle(
        "steam".to_owned(),
        "updating".to_owned(),
        InhibitFlag::Logout as u32,
        &fx.qh,
        (),
    );
    fx.pump();
    assert_eq!(
        fx.state.idle_tracker.active_portal_flags,
        InhibitFlag::Logout as u32
    );
    assert!(!fx.state.idle_tracker.is_inhibited());

    logout.destroy();
    fx.pump();
    assert_eq!(fx.state.idle_tracker.portal_inhibitor_count(), 0);
    assert_eq!(fx.state.idle_tracker.active_portal_flags, 0);
    assert!(fx.state.idle_tracker.active_portal_labels.is_empty());
}

fn save_solid_png(path: &std::path::Path, rgba: [u8; 4]) {
    let img = image::RgbaImage::from_pixel(16, 12, image::Rgba(rgba));
    img.save(path).expect("save solid png");
}

fn png_crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn oversized_png_header(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(17);
    ihdr.extend_from_slice(b"IHDR");
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    out.extend_from_slice(&13_u32.to_be_bytes());
    out.extend_from_slice(&ihdr);
    out.extend_from_slice(&png_crc32(&ihdr).to_be_bytes());
    out
}

#[test]
fn portal_wallpaper_applies_background_lockscreen_and_both_targets() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bg_a = tmp.path().join("bg-a.png");
    let lock_b = tmp.path().join("lock-b.png");
    let both_c = tmp.path().join("both-c.png");
    save_solid_png(&bg_a, [0x10, 0x20, 0x30, 0xff]);
    save_solid_png(&lock_b, [0x40, 0x50, 0x60, 0xff]);
    save_solid_png(&both_c, [0x70, 0x80, 0x90, 0xff]);

    let bg_a_canon = std::fs::canonicalize(&bg_a)
        .expect("canon a")
        .to_string_lossy()
        .into_owned();
    let lock_b_canon = std::fs::canonicalize(&lock_b)
        .expect("canon b")
        .to_string_lossy()
        .into_owned();
    let both_c_canon = std::fs::canonicalize(&both_c)
        .expect("canon c")
        .to_string_lossy()
        .into_owned();

    let mut fx = BridgeFixture::new("portal-bridge-wallpaper-targets");
    let mgr = fx.manager();

    let req1 = mgr.set_wallpaper(
        "org.example.Viewer".to_owned(),
        bg_a_canon.clone(),
        WallpaperTarget::Background,
        &fx.qh,
        (),
    );
    fx.pump();
    req1.destroy();
    assert_eq!(
        fx.client.wallpaper_replies.pop(),
        Some(WallpaperReply::Done)
    );
    assert_eq!(
        fx.state.theme_store.snapshot().tokens.wallpaper.as_deref(),
        Some(bg_a_canon.as_str())
    );
    assert_eq!(
        fx.state.lockscreen_wallpaper_path().as_deref(),
        Some(bg_a_canon.as_str())
    );
    assert!(fx.state.wallpaper_status_json()["lockscreen"].is_null());

    let req2 = mgr.set_wallpaper(
        "org.example.Viewer".to_owned(),
        lock_b_canon.clone(),
        WallpaperTarget::Lockscreen,
        &fx.qh,
        (),
    );
    fx.pump();
    req2.destroy();
    assert_eq!(
        fx.client.wallpaper_replies.pop(),
        Some(WallpaperReply::Done)
    );
    assert_eq!(
        fx.state.theme_store.snapshot().tokens.wallpaper.as_deref(),
        Some(bg_a_canon.as_str())
    );
    assert_eq!(
        fx.state.lockscreen_wallpaper_path().as_deref(),
        Some(lock_b_canon.as_str())
    );
    assert_eq!(
        fx.state.wallpaper_status_json()["lockscreen"]["path"].as_str(),
        Some(lock_b_canon.as_str())
    );

    let req3 = mgr.set_wallpaper(
        "org.example.Viewer".to_owned(),
        both_c_canon.clone(),
        WallpaperTarget::Both,
        &fx.qh,
        (),
    );
    fx.pump();
    req3.destroy();
    assert_eq!(
        fx.client.wallpaper_replies.pop(),
        Some(WallpaperReply::Done)
    );
    assert_eq!(
        fx.state.theme_store.snapshot().tokens.wallpaper.as_deref(),
        Some(both_c_canon.as_str())
    );
    assert_eq!(
        fx.state.lockscreen_wallpaper_path().as_deref(),
        Some(both_c_canon.as_str())
    );
    assert!(fx.state.wallpaper_status_json()["lockscreen"].is_null());
}

#[test]
fn portal_wallpaper_rejects_bad_paths_formats_and_keeps_sibling_handles_alive() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let valid_png = tmp.path().join("valid.png");
    save_solid_png(&valid_png, [0xaa, 0xbb, 0xcc, 0xff]);
    let link_png = tmp.path().join("link.png");
    std::os::unix::fs::symlink(&valid_png, &link_png).expect("symlink");
    let fake_png = tmp.path().join("fake.png");
    std::fs::write(&fake_png, b"not an image").expect("fake");
    let empty_png = tmp.path().join("empty.png");
    std::fs::write(&empty_png, b"").expect("empty");
    let txt_file = tmp.path().join("note.txt");
    std::fs::write(&txt_file, b"hello").expect("txt");
    let bomb_png = tmp.path().join("bomb.png");
    std::fs::write(&bomb_png, oversized_png_header(20_000, 20_000)).expect("bomb");

    let mut fx = BridgeFixture::new("portal-bridge-wallpaper-reject");
    let mgr = fx.manager();
    let inhibit = mgr.create_inhibit_handle(
        "mpv".to_owned(),
        "video".to_owned(),
        InhibitFlag::Idle as u32,
        &fx.qh,
        (),
    );

    let cases = [
        ("relative.png".to_owned(), WallpaperErrorCode::InvalidPath),
        (
            format!("{}/../valid.png", tmp.path().display()),
            WallpaperErrorCode::InvalidPath,
        ),
        (
            format!("{}/bad\nname.png", tmp.path().display()),
            WallpaperErrorCode::InvalidPath,
        ),
        (
            link_png.to_string_lossy().into_owned(),
            WallpaperErrorCode::InvalidPath,
        ),
        (
            txt_file.to_string_lossy().into_owned(),
            WallpaperErrorCode::UnsupportedFormat,
        ),
        (
            fake_png.to_string_lossy().into_owned(),
            WallpaperErrorCode::UnsupportedFormat,
        ),
        (
            empty_png.to_string_lossy().into_owned(),
            WallpaperErrorCode::UnsupportedFormat,
        ),
        (
            bomb_png.to_string_lossy().into_owned(),
            WallpaperErrorCode::UnsupportedFormat,
        ),
    ];

    for (path, expected_code) in cases {
        let req = mgr.set_wallpaper(
            "org.example.App".to_owned(),
            path.clone(),
            WallpaperTarget::Background,
            &fx.qh,
            (),
        );
        fx.pump();
        req.destroy();
        match fx.client.wallpaper_replies.pop() {
            Some(WallpaperReply::Failed(code, _)) => {
                assert_eq!(code, expected_code, "unexpected error code for {path}");
            }
            other => panic!("expected Failed({expected_code:?}) for {path}, got {other:?}"),
        }
    }

    assert!(fx.state.idle_tracker.has_portal_idle_inhibitor());
    inhibit.destroy();
    fx.pump();
    assert!(!fx.state.idle_tracker.has_portal_idle_inhibitor());
}

#[test]
fn portal_bridge_hidden_from_untrusted_and_shell_clients() {
    for client_state in [ClientState::default(), ClientState::trusted_shell()] {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "portal-bridge-hidden".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("state");
        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(client_state))
            .expect("insert client");
        let conn = Connection::from_socket(client_sock).expect("connect");
        let mut queue = conn.new_event_queue::<BridgeTestClient>();
        let qh = queue.handle();
        let mut client = BridgeTestClient::default();
        let _registry = conn.display().get_registry(&qh, ());
        for _ in 0..4 {
            let _ = conn.flush();
            display.dispatch_clients(&mut state).expect("dispatch");
            display.flush_clients().expect("flush");
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(&mut client).expect("client");
        }
        assert!(
            client.manager.is_none(),
            "kylver_portal_bridge_manager_v1 must be hidden from non-portal clients"
        );
    }
}

#[test]
fn portal_wallpaper_target_clears_per_monitor_outputs_and_span_lockscreen() {
    use kylver_tokens::{ThemeWallpaperSelection, WallpaperFit, WallpaperImage, WallpaperMode};

    let mut entry = ThemeWallpaperSelection {
        mode: WallpaperMode::PerMonitor,
        outputs: vec![kylver_tokens::OutputWallpaperEntry {
            monitor: kylver_tokens::MonitorSelector::by_connector("DP-1"),
            path: "/wp/old-dp1.png".to_owned(),
            fit: WallpaperFit::Cover,
        }],
        lockscreen: Some(WallpaperImage {
            path: "/wp/old-lock.png".to_owned(),
            fit: WallpaperFit::Cover,
        }),
        ..ThemeWallpaperSelection::default()
    };
    crate::state::apply_portal_wallpaper_target(
        &mut entry,
        crate::portal_bridge::PortalWallpaperTarget::Background,
        "/wp/new-bg.png",
    );
    assert_eq!(entry.mode, WallpaperMode::Same);
    assert!(entry.outputs.is_empty());
    assert_eq!(entry.path, "/wp/new-bg.png");
    assert_eq!(
        entry.lockscreen.as_ref().map(|l| l.path.as_str()),
        Some("/wp/old-lock.png")
    );

    entry.mode = WallpaperMode::Span;
    entry.outputs.push(kylver_tokens::OutputWallpaperEntry {
        monitor: kylver_tokens::MonitorSelector::by_connector("DP-1"),
        path: "/wp/old-dp1.png".to_owned(),
        fit: WallpaperFit::Cover,
    });
    crate::state::apply_portal_wallpaper_target(
        &mut entry,
        crate::portal_bridge::PortalWallpaperTarget::Both,
        "/wp/new-span.png",
    );
    assert_eq!(entry.mode, WallpaperMode::Span);
    assert!(entry.outputs.is_empty());
    assert!(entry.lockscreen.is_none());
    assert_eq!(
        entry.span.as_ref().map(|s| s.path.as_str()),
        Some("/wp/new-span.png")
    );
}

#[test]
fn portal_wallpaper_cancelled_handle_skips_persist_and_enforces_active_cap() {
    use super::wallpaper::WorkerGate;

    struct ReleaseGateOnDrop(Arc<WorkerGate>);
    impl Drop for ReleaseGateOnDrop {
        fn drop(&mut self) {
            self.0.release();
        }
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    let valid_png = tmp.path().join("wall.png");
    save_solid_png(&valid_png, [0x20, 0x40, 0x60, 0xff]);
    let valid_canon = std::fs::canonicalize(&valid_png)
        .expect("canon")
        .to_string_lossy()
        .into_owned();
    let theme_path = tmp.path().join("theme.toml");
    let theme_store = kylver_tokens::ThemeStore::load_from_paths(None, Some(theme_path));
    let wp_state_path = theme_store
        .wallpaper_state_path()
        .expect("wallpaper_state_path")
        .to_path_buf();

    let mut fx = BridgeFixture::new_with_store("portal-bridge-wp-cancel", Some(theme_store));
    let gate = WorkerGate::new();
    let _release = ReleaseGateOnDrop(Arc::clone(&gate));
    fx.state
        .portal_bridge
        .wallpaper_jobs
        .set_next_job_gate(Arc::clone(&gate));
    let mgr = fx.manager();

    let req1 = mgr.set_wallpaper(
        "org.example.First".to_owned(),
        valid_canon.clone(),
        WallpaperTarget::Background,
        &fx.qh,
        (),
    );
    fx.dispatch_no_wait();
    gate.wait_until_entered();
    req1.destroy();
    fx.dispatch_no_wait();
    assert_eq!(fx.state.portal_bridge.wallpaper_jobs.active_job_count(), 1);

    for idx in 1..super::MAX_CONCURRENT_WALLPAPER_REQUESTS {
        let req = mgr.set_wallpaper(
            format!("org.example.Fill{idx}"),
            valid_canon.clone(),
            WallpaperTarget::Background,
            &fx.qh,
            (),
        );
        fx.dispatch_no_wait();
        req.destroy();
        fx.dispatch_no_wait();
    }
    assert_eq!(
        fx.state.portal_bridge.wallpaper_jobs.active_job_count(),
        super::MAX_CONCURRENT_WALLPAPER_REQUESTS
    );

    let overflow_req = mgr.set_wallpaper(
        "org.example.Overflow".to_owned(),
        valid_canon,
        WallpaperTarget::Background,
        &fx.qh,
        (),
    );
    fx.dispatch_no_wait();
    overflow_req.destroy();
    fx.dispatch_no_wait();
    assert!(
        matches!(
            fx.client.wallpaper_replies.pop(),
            Some(WallpaperReply::Failed(WallpaperErrorCode::LimitExceeded, _))
        ),
        "expected LimitExceeded while worker jobs are still active"
    );

    gate.release();
    fx.pump();
    assert_eq!(fx.state.portal_bridge.wallpaper_jobs.active_job_count(), 0);
    assert!(
        !wp_state_path.exists(),
        "destroyed wallpaper requests must not persist wallpapers.toml"
    );
    assert!(fx.state.theme_store.snapshot().tokens.wallpaper.is_none());
}

#[test]
fn portal_wallpaper_ignores_stale_completed_sequence() {
    let mut fx = BridgeFixture::new("portal-bridge-wp-seq");
    let snap = fx.state.theme_store.snapshot();

    fx.state
        .portal_bridge
        .wallpaper_jobs
        .inject_completed_persisted_for_test(
            5,
            "org.example.Newer".to_owned(),
            super::PortalWallpaperTarget::Background,
            Arc::clone(&snap),
        );
    assert!(fx.state.poll_portal_wallpaper_requests());

    fx.state
        .portal_bridge
        .wallpaper_jobs
        .inject_completed_persisted_for_test(
            3,
            "org.example.Stale".to_owned(),
            super::PortalWallpaperTarget::Background,
            Arc::clone(&snap),
        );
    assert!(!fx.state.poll_portal_wallpaper_requests());

    fx.state
        .portal_bridge
        .wallpaper_jobs
        .inject_completed_persisted_for_test(
            6,
            "org.example.Newest".to_owned(),
            super::PortalWallpaperTarget::Background,
            snap,
        );
    assert!(fx.state.poll_portal_wallpaper_requests());
}
