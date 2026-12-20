use super::*;

use std::{
    fs::File,
    io::Write,
    os::fd::{AsFd, OwnedFd},
};

use kylver_core::{OutputId, Size, WindowId};
use kylver_protocol::{
    ipc::OutputSummary,
    wayland::client::{
        kylver_shell_manager_v1::{
            KeyboardInteractivity as ClientKb, PanelLayer as ClientLayer, PanelRole as ClientRole,
        },
        kylver_shell_panel_v1::{self, KylverShellPanelV1 as ClientPanel},
    },
};
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::protocol::{
    wl_compositor::WlCompositor, wl_registry::WlRegistry, wl_surface::WlSurface,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use crate::shell_protocol::{HDR_POPOVER_PANEL_KEY, PanelBlurRect};

#[derive(Default)]
pub(super) struct HdrShellClient {
    bind_version: u32,
    pub(super) advertised_version: Option<u32>,
    pub(super) compositor: Option<WlCompositor>,
    pub(super) manager: Option<ClientManager>,
    pub(super) snapshots: Vec<CompositorSnapshot>,
    pub(super) hdr_commands: Vec<(String, u64, String)>,
    pub(super) hdr_snapshots: Vec<String>,
    pub(super) hdr_revert_events: Vec<(String, u32, String)>,
    pub(super) panel_events: Vec<String>,
}

impl HdrShellClient {
    fn with_version(bind_version: u32) -> Self {
        Self {
            bind_version,
            ..Self::default()
        }
    }

    fn record_snapshot(&mut self, json: String) {
        if let Ok(snap) = serde_json::from_str::<CompositorSnapshot>(&json) {
            self.snapshots.push(snap);
        }
    }

    fn read_memfd(memfd: OwnedFd, byte_size: u32) -> String {
        read_shell_reply_memfd(memfd, byte_size).expect("read shell event memfd")
    }
}

delegate_dispatch!(HdrShellClient: [WlRegistry: ()] => TestDispatch);
delegate_dispatch!(HdrShellClient: [ClientManager: ()] => TestDispatch);
delegate_dispatch!(HdrShellClient: [ClientPanel: ()] => TestDispatch);
wayland_client::delegate_noop!(HdrShellClient: ignore WlCompositor);
wayland_client::delegate_noop!(HdrShellClient: ignore WlSurface);

impl HandleEvent<WlRegistry> for HdrShellClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&WlRegistry, &QueueHandle<Self>),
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
                    self.advertised_version = Some(version);
                    self.manager =
                        Some(registry.bind(name, version.min(self.bind_version), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl HandleEvent<ClientManager> for HdrShellClient {
    fn handle(
        &mut self,
        event: ClientManagerEvent,
        (): &(),
        _: (&ClientManager, &QueueHandle<Self>),
    ) {
        match event {
            ClientManagerEvent::StateSnapshot { json_payload } => {
                self.record_snapshot(json_payload)
            }
            ClientManagerEvent::StateSnapshotFd { memfd, byte_size } => {
                let json = Self::read_memfd(memfd, byte_size);
                self.record_snapshot(json);
            }
            ClientManagerEvent::HdrPopoverCommand {
                action,
                target_window_id_lo,
                target_window_id_hi,
                output_name,
            } => {
                let wid =
                    kylver_protocol::wayland::unpack_u64(target_window_id_lo, target_window_id_hi);
                self.panel_events
                    .push(format!("cmd:{action}:{output_name}"));
                self.hdr_commands.push((action, wid, output_name));
            }
            ClientManagerEvent::HdrStateSnapshot { json_payload } => {
                self.hdr_snapshots.push(json_payload);
            }
            ClientManagerEvent::HdrStateSnapshotFd { memfd, byte_size } => {
                self.hdr_snapshots.push(Self::read_memfd(memfd, byte_size));
            }
            ClientManagerEvent::HdrRevertPending {
                output_name,
                remaining_secs,
                error_message,
            } => {
                self.hdr_revert_events
                    .push((output_name, remaining_secs, error_message));
            }
            _ => {}
        }
    }
}

impl HandleEvent<ClientPanel> for HdrShellClient {
    fn handle(
        &mut self,
        event: kylver_shell_panel_v1::Event,
        (): &(),
        _: (&ClientPanel, &QueueHandle<Self>),
    ) {
        if let kylver_shell_panel_v1::Event::Configure { output_name, .. } = event {
            self.panel_events.push(format!("configure:{output_name}"));
        }
    }
}

#[derive(Default)]
struct AppClient {
    comp: Option<WlCompositor>,
    wm: Option<xdg_wm_base::XdgWmBase>,
}
delegate_dispatch!(AppClient: [WlRegistry: ()] => TestDispatch);
delegate_dispatch!(AppClient: [xdg_wm_base::XdgWmBase: ()] => TestDispatch);
delegate_dispatch!(AppClient: [xdg_surface::XdgSurface: ()] => TestDispatch);
impl crate::shell_protocol::test_client::XdgTestClient for AppClient {}
wayland_client::delegate_noop!(AppClient: ignore WlCompositor);
wayland_client::delegate_noop!(AppClient: ignore WlSurface);
wayland_client::delegate_noop!(AppClient: ignore xdg_toplevel::XdgToplevel);

impl HandleEvent<WlRegistry> for AppClient {
    fn handle(
        &mut self,
        ev: wl_registry::Event,
        (): &(),
        (reg, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_compositor" => self.comp = Some(reg.bind(name, version.min(6), qh, ())),
                "xdg_wm_base" => self.wm = Some(reg.bind(name, version.min(5), qh, ())),
                _ => {}
            }
        }
    }
}

pub(super) struct MappedApp {
    _conn: Connection,
    _queue: wayland_client::EventQueue<AppClient>,
    _app: AppClient,
    _surface: WlSurface,
    _xdg: xdg_surface::XdgSurface,
    _toplevel: xdg_toplevel::XdgToplevel,
    pub(super) window_id: WindowId,
}

pub(super) fn map_wayland_toplevel(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    app_id: &str,
    title: &str,
) -> MappedApp {
    let (srv, cli) = UnixStream::pair().expect("app sock");
    let _sc = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert app");
    let conn = Connection::from_socket(cli).expect("app conn");
    let mut queue = conn.new_event_queue::<AppClient>();
    let qh = queue.handle();
    let mut app = AppClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump((display, state), (&conn, &mut queue, &mut app), 4);
    let surface = app.comp.as_ref().expect("comp").create_surface(&qh, ());
    let xdg = app
        .wm
        .as_ref()
        .expect("wm")
        .get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    toplevel.set_app_id(app_id.to_owned());
    toplevel.set_title(title.to_owned());
    surface.commit();
    pump((display, state), (&conn, &mut queue, &mut app), 6);
    let window_id = *state.core.window_order().last().expect("mapped window");
    MappedApp {
        _conn: conn,
        _queue: queue,
        _app: app,
        _surface: surface,
        _xdg: xdg,
        _toplevel: toplevel,
        window_id,
    }
}

pub(super) fn make_hdr_state(
    name: &str,
) -> (
    TempDir,
    Display<KylverState>,
    KylverState,
    OutputId,
    OutputId,
) {
    let tmp = TempDir::new().expect("tempdir");
    let display = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        name.to_owned(),
        Size::new(1920, 1080),
        false,
        None,
        None,
        None,
    )
    .expect("state");
    state.monitor_store =
        crate::monitors::MonitorConfigStore::load_from_path(tmp.path().join("monitors.toml"));
    state.hdr_store = crate::hdr_store::HdrConfigStore::load_from_path(tmp.path().join("hdr.toml"));
    let dp1 = state.primary_output().expect("primary").id;
    let mut dp1_info = state.outputs.get(dp1).expect("dp1").info.clone();
    dp1_info.name = "DP-1".to_owned();
    dp1_info.hdr_capable = true;
    state.reconfigure_output(dp1, dp1_info).expect("dp1 cfg");
    let dp2 = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 2560,
        height: 1440,
        refresh_mhz: 120_000,
        scale_120: 120,
        x: 1920,
        y: 0,
        enabled: true,
        hdr_capable: true,
        ..OutputSummary::default()
    });
    (tmp, display, state, dp1, dp2)
}

pub(super) fn connect_client(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    bind_version: u32,
) -> (
    Connection,
    wayland_client::EventQueue<HdrShellClient>,
    HdrShellClient,
) {
    let (srv, cli) = UnixStream::pair().expect("socket pair");
    let _server_client = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted client");
    let conn = Connection::from_socket(cli).expect("connect");
    let mut queue = conn.new_event_queue::<HdrShellClient>();
    let mut client = HdrShellClient::with_version(bind_version);
    let _registry = conn.display().get_registry(&queue.handle(), ());
    pump((display, state), (&conn, &mut queue, &mut client), 4);
    (conn, queue, client)
}

pub(super) fn mount_panel(
    client: &HdrShellClient,
    qh: &QueueHandle<HdrShellClient>,
    key: &str,
    role: ClientRole,
    layer: ClientLayer,
) -> ClientPanel {
    let comp = client.compositor.as_ref().expect("wl_compositor");
    let mgr = client.manager.as_ref().expect("manager");
    let surf = comp.create_surface(qh, ());
    let panel = mgr.create_panel(&surf, None, role, layer, key.to_owned(), qh, ());
    panel.set_geometry(0, 0, 1920, 1080);
    panel
}

fn make_memfd(bytes: &[u8]) -> File {
    let fd = memfd_create(c"kylver-test-hdr-patch", MemfdFlags::CLOEXEC).expect("memfd");
    let mut file = File::from(fd);
    file.write_all(bytes).expect("write memfd");
    file
}

#[test]
fn v7_hdr_events_are_gated_by_manager_version_and_truncate_or_use_fd() {
    let (_tmp, mut display, mut state, _dp1, _dp2) = make_hdr_state("kylver-hdr-v7-gate");
    let (v6_conn, mut v6_q, mut v6) = connect_client(&mut display, &mut state, 6);
    let (v7_conn, mut v7_q, mut v7) = connect_client(&mut display, &mut state, 7);
    assert_eq!(v6.advertised_version, Some(7));
    assert_eq!(v7.advertised_version, Some(7));

    state
        .shell
        .send_hdr_popover_command("open", Some(42), "DP-1");
    state
        .shell
        .send_hdr_state_snapshot(r#"{"output_name":"DP-1"}"#);
    let large_json = format!(r#"{{"output_name":"DP-1","pad":"{}"}}"#, "a".repeat(3500));
    state.shell.send_hdr_state_snapshot(&large_json);
    state
        .shell
        .send_hdr_revert_pending("DP-1", 12, &"é".repeat(600));

    pump(
        (&mut display, &mut state),
        (&v6_conn, &mut v6_q, &mut v6),
        4,
    );
    pump(
        (&mut display, &mut state),
        (&v7_conn, &mut v7_q, &mut v7),
        4,
    );

    assert!(v6.hdr_commands.is_empty());
    assert!(v6.hdr_snapshots.is_empty());
    assert!(v6.hdr_revert_events.is_empty());
    assert_eq!(
        v7.hdr_commands,
        vec![("open".to_owned(), 42, "DP-1".to_owned())]
    );
    assert_eq!(
        v7.hdr_snapshots,
        vec![r#"{"output_name":"DP-1"}"#, &large_json]
    );
    let (out, secs, err) = &v7.hdr_revert_events[0];
    assert_eq!((out.as_str(), *secs, err.len()), ("DP-1", 12, 1024));
    assert!(err.is_char_boundary(err.len()));
}

fn check_window_hdr_requests(
    f: &mut Fixture<'_, HdrShellClient>,
    mgr: &ClientManager,
    wid: WindowId,
) {
    let (lo, hi) = kylver_protocol::wayland::pack_u64(wid.0);
    mgr.set_window_hdr(lo, hi, "x".repeat(3073));
    f.pump();
    let snaps_before = f.client.snapshots.len();

    mgr.set_window_hdr(lo, hi, r#"{"sdr":{"sdr_white_nits":250.0}}"#.to_owned());
    f.pump();
    assert_eq!(
        f.state
            .hdr_store
            .session_override(wid)
            .and_then(|s| s.sdr.sdr_white_nits),
        Some(250.0)
    );
    let snaps_after_first = f.client.snapshots.len();
    assert!(snaps_after_first > snaps_before);

    mgr.set_window_hdr(lo, hi, r#"{"sdr":{"sdr_white_nits":280.0}}"#.to_owned());
    f.pump();
    assert_eq!(f.client.snapshots.len(), snaps_after_first);

    mgr.set_hdr_ab_compare(lo, hi, 1);
    f.pump();
    assert!(f.state.hdr_store.is_ab_compare_bypassed(wid));
    mgr.set_hdr_ab_compare(lo, hi, 0);
    f.pump();
    assert!(!f.state.hdr_store.is_ab_compare_bypassed(wid));

    mgr.save_window_hdr(lo, hi, "app".to_owned(), "é".repeat(200), 0);
    f.pump();
    let saved = f
        .state
        .hdr_store
        .window_rules()
        .first()
        .expect("saved rule");
    assert_eq!(saved.label.len(), 256);
    assert!(saved.label.is_char_boundary(saved.label.len()));

    mgr.reset_window_hdr(lo, hi, 1);
    f.pump();
    assert!(f.state.hdr_store.window_rules().is_empty());
}

fn check_output_hdr_and_blur_rect(
    f: &mut Fixture<'_, HdrShellClient>,
    mgr: &ClientManager,
    panel: &ClientPanel,
    dp1: OutputId,
) {
    mgr.set_output_hdr(
        "DP-1".to_owned(),
        r#"{"global_hdr_luminance_scale":0.8}"#.to_owned(),
    );
    let fd_patch = br#"{"desktop_sdr_white_nits":240.0}"#;
    let memfd = make_memfd(fd_patch);
    mgr.set_output_hdr_fd("DP-1".to_owned(), memfd.as_fd(), fd_patch.len() as u32);
    f.pump();
    let cfg = f
        .state
        .hdr_store
        .output_config_for("DP-1", None)
        .expect("dp1 cfg");
    assert!((cfg.global_hdr_luminance_scale - 0.8).abs() < 1e-4);
    assert!((cfg.desktop_sdr_white_nits - 240.0).abs() < 1e-4);

    mgr.set_output_hdr_enabled("DP-1".to_owned(), 1);
    f.pump();
    assert!(f.state.pending_display_confirmations.contains_key(&dp1));
    assert!(
        f.client
            .hdr_revert_events
            .iter()
            .any(|(o, s, _)| o == "DP-1" && *s == 15)
    );
    mgr.confirm_output_hdr("DP-1".to_owned(), 1);
    f.pump();
    assert!(!f.state.pending_display_confirmations.contains_key(&dp1));
    assert!(f.state.outputs.get(dp1).expect("dp1").info.hdr_enabled);

    mgr.set_output_hdr_enabled("DP-1".to_owned(), 0);
    mgr.set_output_hdr_enabled("DP-1".to_owned(), 1);
    mgr.confirm_output_hdr("DP-1".to_owned(), 0);
    f.pump();
    assert!(!f.state.outputs.get(dp1).expect("dp1").info.hdr_enabled);

    f.state.needs_redraw = false;
    panel.set_blur_rect(-10, 20, 400, 1200, 14);
    f.pump();
    assert!(f.state.needs_redraw);
    assert_eq!(
        f.state
            .shell
            .hdr_popover_panel()
            .expect("hdr")
            .custom_blur_rect,
        Some(PanelBlurRect {
            x: 0,
            y: 20,
            width: 390,
            height: 1060,
            corner_radius_px: 14,
        })
    );
    panel.set_blur_rect(0, 0, 0, 50, 14);
    f.pump();
    assert_eq!(
        f.state
            .shell
            .hdr_popover_panel()
            .expect("hdr")
            .custom_blur_rect,
        None
    );
}

#[test]
fn v7_hdr_requests_dispatch_window_output_confirm_ab_and_blur_rect() {
    let (_tmp, mut display, mut state, dp1, _dp2) = make_hdr_state("kylver-hdr-v7-req");
    let app = map_wayland_toplevel(&mut display, &mut state, "mpv", "Movie");
    let (conn, mut queue, mut client) = connect_client(&mut display, &mut state, 7);
    let qh = queue.handle();
    let mgr = client.manager.clone().expect("v7 manager");
    let panel = mount_panel(
        &client,
        &qh,
        HDR_POPOVER_PANEL_KEY,
        ClientRole::Panel,
        ClientLayer::Overlay,
    );
    panel.set_keyboard_interactivity(ClientKb::Exclusive);
    panel.set_visible(1);
    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };
    f.pump();
    check_window_hdr_requests(&mut f, &mgr, app.window_id);
    check_output_hdr_and_blur_rect(&mut f, &mgr, &panel, dp1);
}
