// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use super::pointer_focus::wayland::{
    ShmGlobals, TestClient, TestWindow, ack_configure, dispatch_event, pong, settle,
};
use super::*;
use crate::{
    input_capture::InputOwner,
    pointer_warp::{PointerWarpGate, pointer_warp_allowed, validate_warp_coords},
};
use kylver_core::{LayoutValue, WindowPose};
use kylver_protocol::wayland::client::{
    kylver_portal_bridge_manager_v1::{InputCaptureCapability, KylverPortalBridgeManagerV1},
    kylver_portal_input_capture_v1::{self, KylverPortalInputCaptureV1},
};
use wayland_client::{
    Connection, EventQueue, Proxy, QueueHandle,
    protocol::{
        wl_buffer, wl_compositor, wl_pointer, wl_region, wl_registry, wl_seat, wl_shm, wl_shm_pool,
        wl_subcompositor, wl_subsurface, wl_surface,
    },
};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1, ext_idle_notifier_v1,
};
use wayland_protocols::wp::{
    keyboard_shortcuts_inhibit::zv1::client::{
        zwp_keyboard_shortcuts_inhibit_manager_v1, zwp_keyboard_shortcuts_inhibitor_v1,
    },
    pointer_constraints::zv1::client::{
        zwp_confined_pointer_v1, zwp_locked_pointer_v1, zwp_pointer_constraints_v1,
    },
    pointer_warp::v1::client::wp_pointer_warp_v1,
    relative_pointer::zv1::client::{zwp_relative_pointer_manager_v1, zwp_relative_pointer_v1},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const POSE_TEST_MANIFEST: &str = r#"
id = "kylver.test_warp_pose"
name = "Test Warp Pose"
version = "0.1.0"
kind = "layout"
entry = "layout.luau"
focus_policy = "click"
"#;

const POSE_TEST_LUAU: &str = r#"--!strict
-- SPDX-License-Identifier: MIT
local TestPose = {}
TestPose.commands = { set_pose = true }

function TestPose.init_workspace(_ctx)
	return {
		x = 120,
		y = 90,
		width = 400,
		height = 300,
		scale = 0.5,
		anchor_x = 0.5,
		anchor_y = 0.5,
		rotation = 0.0,
		chrome = "none",
	}
end

function TestPose.on_command(state, command, args, _ctx)
	if command ~= "set_pose" then
		return state, { handled = false }
	end
	if type(args.x) == "number" then state.x = args.x end
	if type(args.y) == "number" then state.y = args.y end
	if type(args.scale) == "number" then state.scale = args.scale end
	if type(args.rotation) == "number" then state.rotation = args.rotation end
	return state, { handled = true }
end

function TestPose.compute(ctx, state)
	local s = state or TestPose.init_workspace(ctx)
	local poses = {}
	for _, win in ipairs(ctx.windows) do
		poses[win.id] = {
			rect = { x = s.x, y = s.y, width = s.width, height = s.height },
			scale = s.scale,
			anchor = { x = s.anchor_x, y = s.anchor_y },
			rotation = s.rotation,
			z_index = 10,
			opacity = 1.0,
			chrome = s.chrome,
			hover_focusable = false,
		}
	end
	return poses
end

return TestPose
"#;

#[derive(Default)]
struct WarpClient {
    globals: ShmGlobals,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    pointer_warp: Option<wp_pointer_warp_v1::WpPointerWarpV1>,
    pointer_warp_version: Option<u32>,
    constraints: Option<zwp_pointer_constraints_v1::ZwpPointerConstraintsV1>,
    rel_mgr: Option<zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1>,
    inhibit_mgr:
        Option<zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1>,
    idle_notifier: Option<ext_idle_notifier_v1::ExtIdleNotifierV1>,
    idle_idled: bool,
    idle_resumes: usize,
    pointer: Option<wl_pointer::WlPointer>,
    rel_pointer: Option<zwp_relative_pointer_v1::ZwpRelativePointerV1>,
    entered_surface: Option<wayland_client::backend::ObjectId>,
    last_enter_serial: Option<u32>,
    last_button_serial: Option<u32>,
    enters: usize,
    leaves: usize,
    motions: usize,
    buttons: usize,
    rel_motions: usize,
    last_local: Option<(f64, f64)>,
    locked: bool,
    unlocks: usize,
    confined: bool,
    unconfines: usize,
    inhibited: bool,
}

dispatch_event!(
    WarpClient,
    wl_registry::WlRegistry,
    |client, reg, event, qh| {
        client.globals.bind(reg, &event, qh);
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_subcompositor" => {
                    client.subcompositor = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "wp_pointer_warp_v1" => {
                    client.pointer_warp_version = Some(version);
                    client.pointer_warp = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "zwp_pointer_constraints_v1" => {
                    client.constraints = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "zwp_relative_pointer_manager_v1" => {
                    client.rel_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "zwp_keyboard_shortcuts_inhibit_manager_v1" => {
                    client.inhibit_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "ext_idle_notifier_v1" => {
                    client.idle_notifier = Some(reg.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
);
dispatch_event!(
    WarpClient,
    xdg_surface::XdgSurface,
    |_, surface, event, _| ack_configure(surface, event)
);
dispatch_event!(WarpClient, xdg_wm_base::XdgWmBase, |_, wm, event, _| pong(
    wm, event
));
dispatch_event!(WarpClient, wl_pointer::WlPointer, |client, _, event, _| {
    match event {
        wl_pointer::Event::Enter {
            serial,
            surface,
            surface_x,
            surface_y,
        } => {
            client.entered_surface = Some(surface.id());
            client.last_enter_serial = Some(serial);
            client.enters += 1;
            client.last_local = Some((surface_x, surface_y));
        }
        wl_pointer::Event::Leave { .. } => {
            client.entered_surface = None;
            client.leaves += 1;
        }
        wl_pointer::Event::Motion {
            surface_x,
            surface_y,
            ..
        } => {
            client.motions += 1;
            client.last_local = Some((surface_x, surface_y));
        }
        wl_pointer::Event::Button { serial, .. } => {
            client.last_button_serial = Some(serial);
            client.buttons += 1;
        }
        _ => {}
    }
});
dispatch_event!(
    WarpClient,
    zwp_relative_pointer_v1::ZwpRelativePointerV1,
    |client, _, event, _| {
        if matches!(event, zwp_relative_pointer_v1::Event::RelativeMotion { .. }) {
            client.rel_motions += 1;
        }
    }
);
dispatch_event!(
    WarpClient,
    zwp_locked_pointer_v1::ZwpLockedPointerV1,
    |client, _, event, _| match event {
        zwp_locked_pointer_v1::Event::Locked => client.locked = true,
        zwp_locked_pointer_v1::Event::Unlocked => {
            client.locked = false;
            client.unlocks += 1;
        }
        _ => {}
    }
);
dispatch_event!(
    WarpClient,
    zwp_confined_pointer_v1::ZwpConfinedPointerV1,
    |client, _, event, _| match event {
        zwp_confined_pointer_v1::Event::Confined => client.confined = true,
        zwp_confined_pointer_v1::Event::Unconfined => {
            client.confined = false;
            client.unconfines += 1;
        }
        _ => {}
    }
);
dispatch_event!(
    WarpClient,
    zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1,
    |client, _, event, _| match event {
        zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => client.inhibited = true,
        zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => client.inhibited = false,
        _ => {}
    }
);
dispatch_event!(
    WarpClient,
    ext_idle_notification_v1::ExtIdleNotificationV1,
    |client, _, event, _| match event {
        ext_idle_notification_v1::Event::Idled => client.idle_idled = true,
        ext_idle_notification_v1::Event::Resumed => {
            client.idle_idled = false;
            client.idle_resumes += 1;
        }
        _ => {}
    }
);
delegate_noop!(WarpClient: ignore wl_compositor::WlCompositor);
delegate_noop!(WarpClient: ignore wl_shm::WlShm);
delegate_noop!(WarpClient: ignore wl_shm_pool::WlShmPool);
delegate_noop!(WarpClient: ignore wl_buffer::WlBuffer);
delegate_noop!(WarpClient: ignore wl_surface::WlSurface);
delegate_noop!(WarpClient: ignore wl_subcompositor::WlSubcompositor);
delegate_noop!(WarpClient: ignore wl_subsurface::WlSubsurface);
delegate_noop!(WarpClient: ignore wl_region::WlRegion);
delegate_noop!(WarpClient: ignore xdg_toplevel::XdgToplevel);
delegate_noop!(WarpClient: ignore wl_seat::WlSeat);
delegate_noop!(WarpClient: ignore wp_pointer_warp_v1::WpPointerWarpV1);
delegate_noop!(WarpClient: ignore zwp_pointer_constraints_v1::ZwpPointerConstraintsV1);
delegate_noop!(WarpClient: ignore zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1);
delegate_noop!(
    WarpClient: ignore zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1
);
delegate_noop!(WarpClient: ignore ext_idle_notifier_v1::ExtIdleNotifierV1);

impl WarpClient {
    fn setup_pointer(&mut self, qh: &QueueHandle<Self>) {
        let ptr = self.globals.seat().get_pointer(qh, ());
        self.rel_pointer = self
            .rel_mgr
            .as_ref()
            .map(|mgr| mgr.get_relative_pointer(&ptr, qh, ()));
        self.pointer = Some(ptr);
    }

    fn warp(&self, surface: &wl_surface::WlSurface, x: f64, y: f64, serial: u32) {
        self.pointer_warp
            .as_ref()
            .expect("wp_pointer_warp_v1")
            .warp_pointer(
                surface,
                self.pointer.as_ref().expect("wl_pointer"),
                x,
                y,
                serial,
            );
    }

    fn reset_counters(&mut self) {
        self.motions = 0;
        self.buttons = 0;
        self.rel_motions = 0;
        self.enters = 0;
        self.leaves = 0;
    }
}

#[derive(Default)]
struct TrustedShellClient {
    bridge: Option<KylverPortalBridgeManagerV1>,
    zone_set: Option<u32>,
}

dispatch_event!(
    TrustedShellClient,
    wl_registry::WlRegistry,
    |client, reg, event, qh| {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "kylver_portal_bridge_manager_v1"
        {
            client.bridge = Some(reg.bind(name, version.min(4), qh, ()));
        }
    }
);
dispatch_event!(
    TrustedShellClient,
    KylverPortalInputCaptureV1,
    |client, _, event, _| {
        if let kylver_portal_input_capture_v1::Event::ZonesChanged { zone_set } = event {
            client.zone_set = Some(zone_set);
        }
    }
);
delegate_noop!(TrustedShellClient: ignore KylverPortalBridgeManagerV1);

fn pump_raw<C: 'static>(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<C>,
    data: &mut C,
) {
    for _ in 0..4 {
        let _ = conn.flush();
        display.dispatch_clients(state).expect("dispatch server");
        display.flush_clients().expect("flush server");
        if let Some(guard) = queue.prepare_read() {
            let _ = guard.read();
        }
        queue.dispatch_pending(data).expect("dispatch client");
    }
}

struct WarpFixture {
    _tmp: tempfile::TempDir,
    display: Display<KylverState>,
    state: KylverState,
    client: TestClient<WarpClient>,
    window: TestWindow,
    _pool: wl_shm_pool::WlShmPool,
    _buffer: wl_buffer::WlBuffer,
    win_id: WindowId,
}

impl WarpFixture {
    fn new(name: &str, size: (i32, i32)) -> Self {
        Self::with_layouts(name, size, None, None)
    }

    fn with_layouts(
        name: &str,
        size: (i32, i32),
        layouts_dir: Option<&std::path::Path>,
        active_layout: Option<&str>,
    ) -> Self {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let theme_path = tmp.path().join("theme.toml");
        std::fs::write(&theme_path, "[motion]\nanimations_enabled = false\n").expect("write theme");
        let theme_store = ThemeStore::load_from_paths(None, Some(theme_path));

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            name.to_owned(),
            Size::new(1280, 720),
            true,
            layouts_dir,
            None,
            active_layout,
            theme_store,
        )
        .expect("init KylverState");
        state.headless_mode = true;

        let mut client = TestClient::new(&display, WarpClient::default());
        client.pump(&mut display, &mut state, 8);
        let qh = client.handle();
        client.data.setup_pointer(&qh);
        let window = client.data.globals.window(&qh);
        let (pool, buffer) = client.data.globals.buffer(&qh, c"warp-root", size);
        window.attach(&buffer);
        client.pump(&mut display, &mut state, 8);
        settle(&mut state);
        let win_id = *state.core.window_order().first().expect("window mapped");

        Self {
            _tmp: tmp,
            display,
            state,
            client,
            window,
            _pool: pool,
            _buffer: buffer,
            win_id,
        }
    }

    fn pump(&mut self) {
        self.client.pump(&mut self.display, &mut self.state, 6);
    }

    fn root_origin(&self) -> Point<f64, Logical> {
        let pose = self.state.visual_pose(self.win_id).expect("pose");
        let insets = crate::ssd_input::window_content_insets(
            &self.state,
            self.win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let geo_offset = window_geometry_offset(&self.server_wl_surface());
        (
            f64::from((pose.rect.x + insets.left).round() as i32 - geo_offset.x),
            f64::from((pose.rect.y + insets.top).round() as i32 - geo_offset.y),
        )
            .into()
    }

    fn content_origin(&self) -> Point<f64, Logical> {
        let pose = self.state.visual_pose(self.win_id).expect("pose");
        let insets = crate::ssd_input::window_content_insets(
            &self.state,
            self.win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        (
            f64::from((pose.rect.x + insets.left).round() as i32),
            f64::from((pose.rect.y + insets.top).round() as i32),
        )
            .into()
    }

    fn server_wl_surface(
        &self,
    ) -> smithay::reexports::wayland_server::protocol::wl_surface::WlSurface {
        self.state
            .windows
            .get(&self.win_id)
            .expect("managed window")
            .wl_surface()
            .expect("wl_surface")
    }

    fn enter_at(&mut self, pos: Point<f64, Logical>) -> u32 {
        self.state.apply_pointer_motion(pos, 10);
        self.pump();
        self.client
            .data
            .last_enter_serial
            .expect("enter serial received")
    }
}

fn assert_point_close(actual: Point<f64, Logical>, expected: (f64, f64), label: &str) {
    assert!(
        (actual.x - expected.0).abs() < 0.05 && (actual.y - expected.1).abs() < 0.05,
        "{label}: expected {expected:?}, got ({}, {})",
        actual.x,
        actual.y
    );
}

#[test]
fn pointer_warp_gate_and_coord_validation() {
    let base = PointerWarpGate {
        input_owner: InputOwner::Compositor,
        overview_active: false,
        compositor_grab_active: false,
        dnd_active: false,
    };
    assert!(pointer_warp_allowed(base));
    assert!(pointer_warp_allowed(PointerWarpGate {
        input_owner: InputOwner::ShortcutInhibited,
        ..base
    }));
    assert!(!pointer_warp_allowed(PointerWarpGate {
        input_owner: InputOwner::SessionLocked,
        ..base
    }));
    assert!(!pointer_warp_allowed(PointerWarpGate {
        input_owner: InputOwner::PortalInputCapture,
        ..base
    }));
    assert!(!pointer_warp_allowed(PointerWarpGate {
        overview_active: true,
        ..base
    }));
    assert!(!pointer_warp_allowed(PointerWarpGate {
        compositor_grab_active: true,
        ..base
    }));
    assert!(!pointer_warp_allowed(PointerWarpGate {
        dnd_active: true,
        ..base
    }));

    assert_eq!(
        validate_warp_coords(0.0, 0.0, 100.0, 80.0),
        Some((0.0, 0.0).into())
    );
    assert_eq!(
        validate_warp_coords(99.99609375, 79.99609375, 100.0, 80.0),
        Some((99.99609375, 79.99609375).into())
    );
    assert_eq!(validate_warp_coords(-0.00390625, 10.0, 100.0, 80.0), None);
    assert_eq!(validate_warp_coords(10.0, -1.0, 100.0, 80.0), None);
    assert_eq!(validate_warp_coords(100.0, 10.0, 100.0, 80.0), None);
    assert_eq!(validate_warp_coords(10.0, 80.0, 100.0, 80.0), None);
    assert_eq!(validate_warp_coords(f64::NAN, 10.0, 100.0, 80.0), None);
    assert_eq!(validate_warp_coords(10.0, f64::INFINITY, 100.0, 80.0), None);
    assert_eq!(validate_warp_coords(0.0, 0.0, 0.0, 80.0), None);
    assert_eq!(validate_warp_coords(0.0, 0.0, 100.0, -5.0), None);
}

#[test]
fn advertises_wp_pointer_warp_v1_to_regular_and_sandboxed_clients() {
    let (mut display, mut state) = test_state("kylver-warp-global", Size::new(1280, 720));
    let mut regular = TestClient::new(&display, WarpClient::default());
    regular.pump(&mut display, &mut state, 4);
    assert_eq!(regular.data.pointer_warp_version, Some(1));

    let (socket, peer) = UnixStream::pair().expect("socket pair");
    socket.set_nonblocking(true).expect("nonblocking server");
    peer.set_nonblocking(true).expect("nonblocking client");
    let sandbox_data = ClientState::sandboxed(SecurityContext {
        sandbox_engine: Some("flatpak".to_owned()),
        app_id: Some("org.example.WarpSandbox".to_owned()),
        instance_id: Some("inst-warp".to_owned()),
        creator_client_id: regular.server.id(),
    });
    let _sandbox_server = display
        .handle()
        .insert_client(socket, Arc::new(sandbox_data))
        .expect("insert sandbox");
    let conn = Connection::from_socket(peer).expect("connect sandbox");
    let mut queue = conn.new_event_queue::<WarpClient>();
    let _reg = conn.display().get_registry(&queue.handle(), ());
    let mut sandbox_cli = WarpClient::default();
    pump_raw(
        &mut display,
        &mut state,
        &conn,
        &mut queue,
        &mut sandbox_cli,
    );
    assert_eq!(sandbox_cli.pointer_warp_version, Some(1));
}

#[test]
fn warps_focused_toplevel_and_subsurface_with_geometry_and_implicit_grab() {
    let mut fix = WarpFixture::new("kylver-warp-toplevel", (440, 330));
    fix.window.xdg.set_window_geometry(20, 15, 400, 300);
    let qh = fix.client.handle();
    let sub_surf = fix
        .client
        .data
        .globals
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&qh, ());
    let sub = fix
        .client
        .data
        .subcompositor
        .as_ref()
        .expect("subcompositor")
        .get_subsurface(&sub_surf, &fix.window.surface, &qh, ());
    sub.set_position(30, 40);
    let (_sub_pool, sub_buf) = fix.client.data.globals.buffer(&qh, c"warp-sub", (120, 80));
    sub_surf.attach(Some(&sub_buf), 0, 0);
    sub_surf.commit();
    fix.window.surface.commit();
    fix.pump();
    settle(&mut fix.state);

    let root_origin = fix.root_origin();
    let content_origin = fix.content_origin();
    assert_point_close(
        root_origin,
        (content_origin.x - 20.0, content_origin.y - 15.0),
        "root origin reflects xdg geometry offset",
    );

    // Enter the root surface outside the subsurface area.
    let serial = fix.enter_at((content_origin.x + 250.0, content_origin.y + 200.0).into());
    fix.client.data.reset_counters();
    fix.state.needs_redraw = false;

    // Warp on root using surface-local coords; must include geo_offset and emit no rel_motion/button.
    fix.client
        .data
        .warp(&fix.window.surface, 200.5, 180.25, serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (root_origin.x + 200.5, root_origin.y + 180.25),
        "root warp global position",
    );
    assert_point_close(
        fix.state.pointer.current_location(),
        (root_origin.x + 200.5, root_origin.y + 180.25),
        "pointer handle location",
    );
    assert!(fix.state.auto_centered_pointer.is_none());
    assert!(fix.state.needs_redraw);
    assert_eq!(fix.client.data.motions, 1);
    assert_eq!(fix.client.data.buttons, 0);
    assert_eq!(fix.client.data.rel_motions, 0);
    let local = fix.client.data.last_local.expect("motion local");
    assert!((local.0 - 200.5).abs() < 0.05 && (local.1 - 180.25).abs() < 0.05);

    // Repeated warp with the same enter serial continues to work during an implicit ClickGrab.
    fix.state
        .apply_pointer_button(0x110, ButtonState::Pressed, 20);
    fix.pump();
    assert!(fix.state.pointer.is_grabbed());
    fix.client.data.reset_counters();
    fix.client
        .data
        .warp(&fix.window.surface, 260.0, 210.0, serial);
    fix.pump();
    assert!(fix.state.pointer.is_grabbed());
    assert_point_close(
        fix.state.pointer_location,
        (root_origin.x + 260.0, root_origin.y + 210.0),
        "implicit grab warp global position",
    );
    assert_eq!(fix.client.data.motions, 1);
    assert_eq!(fix.client.data.rel_motions, 0);
    fix.state
        .apply_pointer_button(0x110, ButtonState::Released, 30);
    fix.pump();
    assert!(!fix.state.pointer.is_grabbed());

    // Warp targeting child subsurface while root has pointer focus transfers focus to subsurface.
    fix.client.data.reset_counters();
    fix.client.data.warp(&sub_surf, 10.0, 20.0, serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (root_origin.x + 40.0, root_origin.y + 60.0),
        "subsurface warp global position",
    );
    assert_eq!(fix.client.data.entered_surface, Some(sub_surf.id()));
    assert_eq!(fix.client.data.leaves, 1);
    assert_eq!(fix.client.data.enters, 1);
    let sub_serial = fix.client.data.last_enter_serial.expect("sub enter serial");
    let sub_local = fix.client.data.last_local.expect("sub local");
    assert!((sub_local.0 - 10.0).abs() < 0.05 && (sub_local.1 - 20.0).abs() < 0.05);

    // While subsurface is focused, warping back onto root succeeds with the subsurface enter serial.
    fix.client.data.reset_counters();
    fix.client
        .data
        .warp(&fix.window.surface, 300.0, 240.0, sub_serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (root_origin.x + 300.0, root_origin.y + 240.0),
        "subsurface-to-root warp",
    );
    assert_eq!(
        fix.client.data.entered_surface,
        Some(fix.window.surface.id())
    );
}

#[test]
fn rejects_invalid_stale_and_button_serials() {
    let mut fix = WarpFixture::new("kylver-warp-serial", (400, 300));
    let origin = fix.root_origin();
    let start: Point<f64, Logical> = (origin.x + 50.0, origin.y + 50.0).into();
    let serial = fix.enter_at(start);

    // Button press serial is NOT a valid enter serial.
    fix.state
        .apply_pointer_button(0x110, ButtonState::Pressed, 20);
    fix.state
        .apply_pointer_button(0x110, ButtonState::Released, 30);
    fix.pump();
    let btn_serial = fix.client.data.last_button_serial.expect("button serial");
    assert_ne!(btn_serial, serial);

    fix.client.data.reset_counters();
    fix.client.data.warp(&fix.window.surface, 200.0, 150.0, 0);
    fix.client
        .data
        .warp(&fix.window.surface, 200.0, 150.0, serial.wrapping_add(99));
    fix.client
        .data
        .warp(&fix.window.surface, 200.0, 150.0, btn_serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (start.x, start.y),
        "invalid serials rejected",
    );
    assert_eq!(fix.client.data.motions, 0);

    // Leave surface into empty space, then try stale enter serial.
    fix.state.apply_pointer_motion((1275.0, 715.0).into(), 40);
    fix.pump();
    assert!(fix.client.data.entered_surface.is_none());
    let outside = fix.state.pointer_location;
    fix.client
        .data
        .warp(&fix.window.surface, 200.0, 150.0, serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (outside.x, outside.y),
        "after-leave serial rejected",
    );

    // Re-enter with a fresh serial; the old enter serial must still be rejected.
    let new_serial = fix.enter_at(start);
    assert_ne!(new_serial, serial);
    fix.client
        .data
        .warp(&fix.window.surface, 200.0, 150.0, serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (start.x, start.y),
        "superseded serial rejected",
    );
}

#[test]
fn rejects_unfocused_sibling_and_cross_client_surface() {
    let mut fix = WarpFixture::new("kylver-warp-owner", (400, 300));
    let qh = fix.client.handle();
    let win2 = fix.client.data.globals.window(&qh);
    let (_pool2, buf2) = fix.client.data.globals.buffer(&qh, c"warp-w2", (400, 300));
    win2.attach(&buf2);
    fix.pump();
    settle(&mut fix.state);

    let mut other = TestClient::new(&fix.display, WarpClient::default());
    other.pump(&mut fix.display, &mut fix.state, 8);
    let other_qh = other.handle();
    other.data.setup_pointer(&other_qh);
    let other_win = other.data.globals.window(&other_qh);
    let (_opool, obuf) = other
        .data
        .globals
        .buffer(&other_qh, c"warp-other", (400, 300));
    other_win.attach(&obuf);
    other.pump_pair(&mut fix.client, &mut fix.display, &mut fix.state);
    settle(&mut fix.state);

    let origin = fix.root_origin();
    let start: Point<f64, Logical> = (origin.x + 60.0, origin.y + 60.0).into();
    let serial = fix.enter_at(start);
    assert_eq!(
        fix.client.data.entered_surface,
        Some(fix.window.surface.id())
    );

    // Same-client unfocused sibling window must be rejected.
    fix.client.data.warp(&win2.surface, 100.0, 100.0, serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (start.x, start.y),
        "unfocused sibling rejected",
    );

    // Second client attempting to warp its own unfocused surface (even with first client's serial) fails.
    other.data.warp(&other_win.surface, 100.0, 100.0, serial);
    other.pump_pair(&mut fix.client, &mut fix.display, &mut fix.state);
    assert_point_close(
        fix.state.pointer_location,
        (start.x, start.y),
        "cross-client warp rejected",
    );
}

#[test]
fn rejects_out_of_bounds_input_region_and_unmapped_subsurface_and_clamps_output_edge() {
    let mut fix = WarpFixture::new("kylver-warp-bounds", (400, 300));
    let qh = fix.client.handle();
    let unmapped_sub = fix
        .client
        .data
        .globals
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&qh, ());
    let _sub_role = fix
        .client
        .data
        .subcompositor
        .as_ref()
        .expect("subcompositor")
        .get_subsurface(&unmapped_sub, &fix.window.surface, &qh, ());
    unmapped_sub.commit();

    let region = fix
        .client
        .data
        .globals
        .compositor
        .as_ref()
        .expect("compositor")
        .create_region(&qh, ());
    region.add(20, 20, 200, 200);
    fix.window.surface.set_input_region(Some(&region));
    fix.window.surface.commit();
    fix.pump();

    let origin = fix.root_origin();
    let start: Point<f64, Logical> = (origin.x + 80.0, origin.y + 80.0).into();
    let serial = fix.enter_at(start);

    fix.client
        .data
        .warp(&fix.window.surface, -5.0, 50.0, serial);
    fix.client
        .data
        .warp(&fix.window.surface, 50.0, -1.0, serial);
    fix.client
        .data
        .warp(&fix.window.surface, 400.0, 50.0, serial);
    fix.client
        .data
        .warp(&fix.window.surface, 50.0, 300.0, serial);
    fix.client.data.warp(&fix.window.surface, 5.0, 50.0, serial);
    fix.client
        .data
        .warp(&fix.window.surface, 250.0, 50.0, serial);
    fix.client.data.warp(&unmapped_sub, 1.0, 1.0, serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (start.x, start.y),
        "out-of-bounds, outside-input-region, and unmapped subsurface rejected",
    );

    // Point inside input_region succeeds.
    fix.client
        .data
        .warp(&fix.window.surface, 150.0, 120.0, serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (origin.x + 150.0, origin.y + 120.0),
        "inside input_region accepted",
    );

    // Float window partially past output right edge clamps safely to output edge.
    fix.window.surface.set_input_region(None);
    fix.window.surface.commit();
    fix.pump();
    fix.state.dispatch(Action::SetFloatingRect {
        id: fix.win_id,
        rect: Rect::new(1100.0, 100.0, 400.0, 300.0),
    });
    settle(&mut fix.state);
    let edge_serial = fix.enter_at((1150.0, 150.0).into());
    fix.client
        .data
        .warp(&fix.window.surface, 350.0, 100.0, edge_serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (1279.0, 200.0),
        "off-output window point clamps safely",
    );
}

#[test]
fn warps_across_scaled_transformed_multi_monitor_outputs_and_scaled_window_pose() {
    // 1. Secondary output rotated 90 degrees at 2x scale (physical 1440x2560 -> logical 1280x720).
    let mut fix = WarpFixture::new("kylver-warp-outputs", (400, 300));
    let second_id = fix.state.outputs.register_output(
        &fix.display.handle(),
        OutputSummary {
            name: "DP-2".to_owned(),
            width: 1440,
            height: 2560,
            refresh_mhz: 60_000,
            scale_120: 240,
            transform: 1,
            x: 1280,
            y: 0,
            enabled: true,
            ..OutputSummary::default()
        },
    );
    let second = fix.state.outputs.get(second_id).expect("DP-2");
    assert_eq!(second.logical_size(), Size::new(1280, 720));
    let spec = second.to_core_state(2, 2, kylver_core::OutputInsets::default());
    fix.state.dispatch(Action::OutputUpdated(spec));
    fix.state.dispatch(Action::RelocateWindowToWorkspace {
        windows: vec![fix.win_id],
        output: Some(second_id),
        workspace: 2,
        restore_focus: None,
        restore_fullscreen: Box::new([]),
        restore_last_fullscreen_focus: None,
        restore_maximized: Box::new([]),
        restore_last_maximized_focus: None,
    });
    fix.state.dispatch(Action::SetFloatingRect {
        id: fix.win_id,
        rect: Rect::new(1400.0, 120.0, 400.0, 300.0),
    });
    settle(&mut fix.state);
    let origin = fix.root_origin();
    let serial = fix.enter_at((origin.x + 20.0, origin.y + 20.0).into());
    fix.client
        .data
        .warp(&fix.window.surface, 220.0, 140.0, serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (origin.x + 220.0, origin.y + 140.0),
        "warp on scaled/transformed secondary monitor",
    );

    // 2. Transformed WindowPose (0.5x scale + rotation).
    let tmp_plugins = tempfile::TempDir::new().expect("plugin tempdir");
    let plugin_dir = tmp_plugins.path().join("test_warp_pose");
    std::fs::create_dir_all(&plugin_dir).expect("create plugin dir");
    std::fs::write(plugin_dir.join("manifest.toml"), POSE_TEST_MANIFEST).expect("manifest");
    std::fs::write(plugin_dir.join("layout.luau"), POSE_TEST_LUAU).expect("layout");
    let mut pose_fix = WarpFixture::with_layouts(
        "kylver-warp-pose",
        (400, 300),
        Some(tmp_plugins.path()),
        Some("kylver.test_warp_pose"),
    );
    let mut args = BTreeMap::new();
    args.insert("scale".to_owned(), LayoutValue::Float(0.5));
    args.insert("rotation".to_owned(), LayoutValue::Float(0.25));
    pose_fix.state.dispatch(Action::LayoutCommand {
        command: "set_pose".to_owned(),
        args,
    });
    settle(&mut pose_fix.state);
    let pose: WindowPose = pose_fix.state.visual_pose(pose_fix.win_id).expect("pose");
    let (center_x, center_y) = pose.project_point(200.0, 150.0).expect("center proj");
    let pose_serial = pose_fix.enter_at((f64::from(center_x), f64::from(center_y)).into());
    pose_fix.client.data.reset_counters();
    pose_fix
        .client
        .data
        .warp(&pose_fix.window.surface, 80.0, 60.0, pose_serial);
    pose_fix.pump();
    let (exp_x, exp_y) = pose.project_point(80.0, 60.0).expect("target proj");
    assert_point_close(
        pose_fix.state.pointer_location,
        (f64::from(exp_x), f64::from(exp_y)),
        "transformed pose warp global position",
    );
    let local = pose_fix.client.data.last_local.expect("pose motion local");
    assert!(
        (local.0 - 80.0).abs() < 0.2 && (local.1 - 60.0).abs() < 0.2,
        "transformed pose delivered local expected (80, 60), got {local:?}"
    );
    let pose_qh = pose_fix.client.handle();
    let pose_region = pose_fix
        .client
        .data
        .globals
        .compositor
        .as_ref()
        .expect("compositor")
        .create_region(&pose_qh, ());
    pose_region.add(40, 40, 200, 180);
    let pose_confine = pose_fix
        .client
        .data
        .constraints
        .as_ref()
        .expect("constraints")
        .confine_pointer(
            &pose_fix.window.surface,
            pose_fix.client.data.pointer.as_ref().expect("pointer"),
            Some(&pose_region),
            zwp_pointer_constraints_v1::Lifetime::Persistent,
            &pose_qh,
            (),
        );
    pose_fix.pump();
    assert!(pose_fix.client.data.confined);
    pose_fix.client.data.reset_counters();
    pose_fix
        .client
        .data
        .warp(&pose_fix.window.surface, 120.0, 100.0, pose_serial);
    pose_fix.pump();
    let (cex, cey) = pose.project_point(120.0, 100.0).expect("confined proj");
    assert_point_close(
        pose_fix.state.pointer_location,
        (f64::from(cex), f64::from(cey)),
        "confined transformed pose warp",
    );
    pose_fix.client.data.reset_counters();
    pose_fix
        .client
        .data
        .warp(&pose_fix.window.surface, 10.0, 10.0, pose_serial);
    pose_fix.pump();
    assert_eq!(pose_fix.client.data.motions, 0);
    pose_confine.destroy();
    pose_region.destroy();
    pose_fix.pump();
}

#[test]
fn respects_locked_and_confined_pointer_constraints() {
    let mut fix = WarpFixture::new("kylver-warp-constraints", (400, 300));
    let origin = fix.root_origin();
    let start: Point<f64, Logical> = (origin.x + 80.0, origin.y + 80.0).into();
    let serial = fix.enter_at(start);
    let qh = fix.client.handle();
    let constraints = fix.client.data.constraints.as_ref().expect("constraints");
    let ptr = fix.client.data.pointer.as_ref().expect("pointer");

    // 1. Active lock: warp must be silently rejected without breaking lock or sending motion.
    let lock = constraints.lock_pointer(
        &fix.window.surface,
        ptr,
        None,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
        &qh,
        (),
    );
    fix.pump();
    assert!(fix.client.data.locked && fix.state.is_pointer_locked());
    fix.client.data.reset_counters();
    fix.client
        .data
        .warp(&fix.window.surface, 200.0, 150.0, serial);
    fix.pump();
    assert!(fix.client.data.locked && fix.state.is_pointer_locked());
    assert_eq!(fix.client.data.unlocks, 0);
    assert_eq!(fix.client.data.motions, 0);
    assert_eq!(fix.client.data.rel_motions, 0);
    assert_point_close(
        fix.state.pointer_location,
        (start.x, start.y),
        "locked warp rejected",
    );
    lock.destroy();
    fix.pump();

    // 2. Active confinement with region (50..200, 50..200).
    let region = fix
        .client
        .data
        .globals
        .compositor
        .as_ref()
        .expect("compositor")
        .create_region(&qh, ());
    region.add(50, 50, 150, 150);
    let constraints = fix.client.data.constraints.as_ref().expect("constraints");
    let ptr = fix.client.data.pointer.as_ref().expect("pointer");
    let confine = constraints.confine_pointer(
        &fix.window.surface,
        ptr,
        Some(&region),
        zwp_pointer_constraints_v1::Lifetime::Persistent,
        &qh,
        (),
    );
    fix.pump();
    assert!(fix.client.data.confined);

    fix.client.data.reset_counters();
    fix.client
        .data
        .warp(&fix.window.surface, 260.0, 100.0, serial);
    fix.pump();
    assert!(fix.client.data.confined);
    assert_eq!(fix.client.data.unconfines, 0);
    assert_eq!(fix.client.data.motions, 0);
    assert_point_close(
        fix.state.pointer_location,
        (start.x, start.y),
        "confined out-of-region warp rejected",
    );

    fix.client
        .data
        .warp(&fix.window.surface, 140.0, 160.0, serial);
    fix.pump();
    assert!(fix.client.data.confined);
    assert_eq!(fix.client.data.motions, 1);
    assert_eq!(fix.client.data.rel_motions, 0);
    assert_point_close(
        fix.state.pointer_location,
        (origin.x + 140.0, origin.y + 160.0),
        "confined in-region warp succeeded",
    );
    confine.destroy();
    fix.pump();
}

#[test]
fn gates_warp_on_session_lock_overview_grab_dnd_input_capture_and_allows_shortcut_inhibit() {
    let mut fix = WarpFixture::new("kylver-warp-gates", (400, 300));
    let origin = fix.root_origin();
    let start: Point<f64, Logical> = (origin.x + 80.0, origin.y + 80.0).into();
    let serial = fix.enter_at(start);

    // Shortcut inhibition must still allow warping on the focused surface.
    let qh = fix.client.handle();
    let kbd = fix.state.keyboard.clone();
    let target = crate::focus::FocusTarget::Wayland(fix.server_wl_surface());
    kbd.set_focus(&mut fix.state, Some(target), Serial::from(serial));
    let inhibitor = fix
        .client
        .data
        .inhibit_mgr
        .as_ref()
        .expect("inhibit mgr")
        .inhibit_shortcuts(&fix.window.surface, fix.client.data.globals.seat(), &qh, ());
    fix.pump();
    assert!(fix.client.data.inhibited);
    assert_eq!(fix.state.input_owner(), InputOwner::ShortcutInhibited);
    fix.client
        .data
        .warp(&fix.window.surface, 120.0, 110.0, serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (origin.x + 120.0, origin.y + 110.0),
        "shortcut-inhibited warp allowed",
    );
    inhibitor.destroy();
    fix.pump();

    let cur = fix.state.pointer_location;

    // Overview active -> rejected.
    fix.state.dispatch(Action::ToggleOverview);
    fix.client
        .data
        .warp(&fix.window.surface, 200.0, 150.0, serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (cur.x, cur.y),
        "overview rejects warp",
    );
    fix.state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });

    // Active compositor move grab -> rejected.
    fix.state.dispatch(Action::BeginMove {
        window: fix.win_id,
        pointer: (cur.x as f32, cur.y as f32),
    });
    fix.client
        .data
        .warp(&fix.window.surface, 200.0, 150.0, serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (cur.x, cur.y),
        "compositor grab rejects warp",
    );
    fix.state.dispatch(Action::CancelGrab);

    // Active DnD grab -> rejected.
    fix.state.dnd_active = true;
    fix.client
        .data
        .warp(&fix.window.surface, 200.0, 150.0, serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (cur.x, cur.y),
        "dnd rejects warp",
    );
    fix.state.dnd_active = false;

    // Active PortalInputCapture -> rejected.
    let (sock, peer) = UnixStream::pair().expect("socket pair");
    sock.set_nonblocking(true).expect("nonblocking server");
    peer.set_nonblocking(true).expect("nonblocking client");
    let _trusted_server = fix
        .display
        .handle()
        .insert_client(sock, Arc::new(ClientState::trusted_portal()))
        .expect("insert trusted portal");
    let conn = Connection::from_socket(peer).expect("connect shell");
    let mut queue = conn.new_event_queue::<TrustedShellClient>();
    let shell_qh = queue.handle();
    let _reg = conn.display().get_registry(&shell_qh, ());
    let mut shell_cli = TrustedShellClient::default();
    pump_raw(
        &mut fix.display,
        &mut fix.state,
        &conn,
        &mut queue,
        &mut shell_cli,
    );
    let ic = shell_cli
        .bridge
        .as_ref()
        .expect("portal bridge")
        .create_input_capture_session(
            "com.example.Capture".to_owned(),
            InputCaptureCapability::Pointer as u32,
            &shell_qh,
            (),
        );
    pump_raw(
        &mut fix.display,
        &mut fix.state,
        &conn,
        &mut queue,
        &mut shell_cli,
    );
    let zs = shell_cli.zone_set.expect("zone_set");
    ic.clear_pending_barriers();
    ic.add_barrier(1, 0, 0, 1279, 0);
    ic.commit_barriers(zs, 1);
    ic.enable();
    pump_raw(
        &mut fix.display,
        &mut fix.state,
        &conn,
        &mut queue,
        &mut shell_cli,
    );
    fix.state.pointer_location = (400.0, 5.0).into();
    let _ = fix.state.apply_relative_pointer_motion(
        (0.0, -10.0).into(),
        (0.0, -10.0).into(),
        100,
        100_000,
    );
    assert_eq!(fix.state.input_owner(), InputOwner::PortalInputCapture);
    let ic_pos = fix.state.pointer_location;
    fix.client
        .data
        .warp(&fix.window.surface, 200.0, 150.0, serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (ic_pos.x, ic_pos.y),
        "input capture rejects warp",
    );
    ic.destroy();
    pump_raw(
        &mut fix.display,
        &mut fix.state,
        &conn,
        &mut queue,
        &mut shell_cli,
    );

    // Session lock -> rejected.
    let before_lock = fix.state.pointer_location;
    fix.state.dispatch(Action::LockSession);
    assert_eq!(fix.state.input_owner(), InputOwner::SessionLocked);
    fix.client
        .data
        .warp(&fix.window.surface, 200.0, 150.0, serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (before_lock.x, before_lock.y),
        "session lock rejects warp",
    );
}

#[test]
fn handles_destroy_cleanup_and_no_hover_stealing_or_activity_bump() {
    let mut fix = WarpFixture::new("kylver-warp-cleanup", (400, 300));
    let win_b = fix.state.core.allocate_window_id();
    fix.state.dispatch(Action::WindowAdded { id: win_b });
    fix.state.dispatch(Action::SetFloatingRect {
        id: win_b,
        rect: Rect::new(220.0, 100.0, 200.0, 200.0),
    });
    fix.state.dispatch(Action::FocusWindow { id: fix.win_id });
    settle(&mut fix.state);

    let origin = fix.root_origin();
    let serial = fix.enter_at((origin.x + 20.0, origin.y + 20.0).into());
    let qh = fix.client.handle();
    let idle_notif = fix
        .client
        .data
        .idle_notifier
        .as_ref()
        .expect("ext_idle_notifier_v1")
        .get_idle_notification(10, fix.client.data.globals.seat(), &qh, ());
    fix.pump();
    let _ = fix
        .state
        .idle_tracker
        .poll(std::time::Instant::now() + Duration::from_secs(1));
    fix.pump();
    assert!(fix.client.data.idle_idled);

    // Warp to coords underneath floating win_b must NOT steal keyboard focus from win_a or reset idle.
    fix.client
        .data
        .warp(&fix.window.surface, 260.0, 150.0, serial);
    fix.pump();
    assert_eq!(fix.state.core.focused_window(), Some(fix.win_id));
    assert!(fix.client.data.idle_idled);
    assert_eq!(fix.client.data.idle_resumes, 0);
    idle_notif.destroy();

    // Destroy manager, surface, and pointer cleanly after queuing warp.
    let mgr = fix.client.data.pointer_warp.take().expect("warp mgr");
    let ptr = fix.client.data.pointer.take().expect("pointer");
    mgr.warp_pointer(&fix.window.surface, &ptr, 50.0, 50.0, serial);
    mgr.destroy();
    ptr.release();
    fix.window.top.destroy();
    fix.window.xdg.destroy();
    fix.window.surface.destroy();
    fix.pump();
}

#[test]
fn rejects_occluded_cross_client_warp_and_unmapped_intermediate_subsurface() {
    let mut fix = WarpFixture::new("kylver-warp-occlusion", (400, 300));
    let qh = fix.client.handle();
    let mid_unmapped = fix
        .client
        .data
        .globals
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&qh, ());
    let _mid_role = fix
        .client
        .data
        .subcompositor
        .as_ref()
        .expect("subcompositor")
        .get_subsurface(&mid_unmapped, &fix.window.surface, &qh, ());
    mid_unmapped.commit();

    let leaf = fix
        .client
        .data
        .globals
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&qh, ());
    let leaf_role = fix
        .client
        .data
        .subcompositor
        .as_ref()
        .expect("subcompositor")
        .get_subsurface(&leaf, &mid_unmapped, &qh, ());
    leaf_role.set_position(10, 10);
    let (_lpool, lbuf) = fix.client.data.globals.buffer(&qh, c"warp-leaf", (80, 80));
    leaf.attach(Some(&lbuf), 0, 0);
    leaf.commit();
    fix.window.surface.commit();
    fix.pump();

    let mut other = TestClient::new(&fix.display, WarpClient::default());
    other.pump(&mut fix.display, &mut fix.state, 8);
    let other_qh = other.handle();
    other.data.setup_pointer(&other_qh);
    let other_win = other.data.globals.window(&other_qh);
    let (_opool, obuf) = other
        .data
        .globals
        .buffer(&other_qh, c"warp-occ-b", (300, 200));
    other_win.attach(&obuf);
    other.pump_pair(&mut fix.client, &mut fix.display, &mut fix.state);
    let win_b = fix
        .state
        .windows
        .keys()
        .copied()
        .find(|&id| id != fix.win_id)
        .expect("second window id");
    fix.state.dispatch(Action::SetFloatingRect {
        id: fix.win_id,
        rect: Rect::new(100.0, 100.0, 400.0, 300.0),
    });
    fix.state.dispatch(Action::SetFloatingRect {
        id: win_b,
        rect: Rect::new(260.0, 140.0, 300.0, 200.0),
    });
    let b_lock = other
        .data
        .constraints
        .as_ref()
        .expect("other constraints")
        .lock_pointer(
            &other_win.surface,
            other.data.pointer.as_ref().expect("other pointer"),
            None,
            zwp_pointer_constraints_v1::Lifetime::Persistent,
            &other_qh,
            (),
        );
    other.pump_pair(&mut fix.client, &mut fix.display, &mut fix.state);
    settle(&mut fix.state);

    let origin = fix.root_origin();
    let start: Point<f64, Logical> = (origin.x + 25.0, origin.y + 60.0).into();
    let serial = fix.enter_at(start);
    // Raise win_b above win_a while pointer focus remains on win_a.
    fix.state.dispatch(Action::FocusWindow { id: win_b });
    settle(&mut fix.state);

    other.data.reset_counters();
    fix.client.data.warp(&leaf, 20.0, 20.0, serial);
    fix.client
        .data
        .warp(&fix.window.surface, 260.0, 140.0, serial);
    other.pump_pair(&mut fix.client, &mut fix.display, &mut fix.state);
    assert_point_close(
        fix.state.pointer_location,
        (start.x, start.y),
        "unmapped ancestor and occluded warp rejected",
    );
    assert_eq!(other.data.enters, 0);
    assert_eq!(other.data.motions, 0);
    assert!(!other.data.locked);

    b_lock.destroy();
    other.pump_pair(&mut fix.client, &mut fix.display, &mut fix.state);
}

#[test]
fn confined_clamped_warp_reports_clamped_local_and_seam_warp_keeps_window_focus() {
    let mut fix = WarpFixture::new("kylver-warp-clamp-seam", (400, 300));
    let second_id = fix.state.outputs.register_output(
        &fix.display.handle(),
        OutputSummary {
            name: "DP-2".to_owned(),
            width: 1440,
            height: 2560,
            refresh_mhz: 60_000,
            scale_120: 240,
            transform: 1,
            x: 1280,
            y: 0,
            enabled: true,
            ..OutputSummary::default()
        },
    );
    let second = fix.state.outputs.get(second_id).expect("DP-2");
    let spec = second.to_core_state(1, 1, kylver_core::OutputInsets::default());
    fix.state.dispatch(Action::OutputUpdated(spec));

    // Straddling seam between DP-1 and DP-2 must preserve focused_window while moving pointer.
    fix.state.dispatch(Action::SetFloatingRect {
        id: fix.win_id,
        rect: Rect::new(1100.0, 100.0, 400.0, 300.0),
    });
    settle(&mut fix.state);
    let seam_origin = fix.root_origin();
    let seam_serial = fix.enter_at((seam_origin.x + 20.0, seam_origin.y + 20.0).into());
    fix.client
        .data
        .warp(&fix.window.surface, 320.0, 120.0, seam_serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (seam_origin.x + 320.0, seam_origin.y + 120.0),
        "seam warp crosses onto DP-2",
    );
    assert_eq!(fix.state.core.focused_window(), Some(fix.win_id));

    // Confined pointer hanging off DP-2 right edge delivers exact clamped surface-local coords.
    fix.state.dispatch(Action::RelocateWindowToWorkspace {
        windows: vec![fix.win_id],
        output: Some(second_id),
        workspace: 1,
        restore_focus: None,
        restore_fullscreen: Box::new([]),
        restore_last_fullscreen_focus: None,
        restore_maximized: Box::new([]),
        restore_last_maximized_focus: None,
    });
    fix.state.dispatch(Action::SetFloatingRect {
        id: fix.win_id,
        rect: Rect::new(2360.0, 100.0, 400.0, 300.0),
    });
    settle(&mut fix.state);
    let edge_origin = fix.root_origin();
    let edge_serial = fix.enter_at((edge_origin.x + 40.0, edge_origin.y + 40.0).into());
    let qh = fix.client.handle();
    let confine = fix
        .client
        .data
        .constraints
        .as_ref()
        .expect("constraints")
        .confine_pointer(
            &fix.window.surface,
            fix.client.data.pointer.as_ref().expect("pointer"),
            None,
            zwp_pointer_constraints_v1::Lifetime::Persistent,
            &qh,
            (),
        );
    fix.pump();
    assert!(fix.client.data.confined);
    fix.client.data.reset_counters();
    fix.client
        .data
        .warp(&fix.window.surface, 320.0, 100.0, edge_serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (2559.0, edge_origin.y + 100.0),
        "confined edge warp clamped global",
    );
    let local = fix.client.data.last_local.expect("clamped motion local");
    let expected_lx = 2559.0 - edge_origin.x;
    assert!(
        (local.0 - expected_lx).abs() < 0.25 && (local.1 - 100.0).abs() < 0.25,
        "expected clamped local ({expected_lx:.2}, 100.00), got {local:?}"
    );
    confine.destroy();
    fix.pump();
}

#[test]
fn rotated_scaled_pose_corner_warp_uses_f64_precision() {
    let tmp_plugins = tempfile::TempDir::new().expect("plugin tempdir");
    let plugin_dir = tmp_plugins.path().join("test_warp_pose_corner");
    std::fs::create_dir_all(&plugin_dir).expect("create plugin dir");
    std::fs::write(plugin_dir.join("manifest.toml"), POSE_TEST_MANIFEST).expect("manifest");
    std::fs::write(plugin_dir.join("layout.luau"), POSE_TEST_LUAU).expect("layout");
    let mut fix = WarpFixture::with_layouts(
        "kylver-warp-corner",
        (400, 300),
        Some(tmp_plugins.path()),
        Some("kylver.test_warp_pose"),
    );
    let mut args = BTreeMap::new();
    args.insert("scale".to_owned(), LayoutValue::Float(0.5));
    args.insert("rotation".to_owned(), LayoutValue::Float(0.25));
    fix.state.dispatch(Action::LayoutCommand {
        command: "set_pose".to_owned(),
        args,
    });
    settle(&mut fix.state);
    let pose = fix.state.visual_pose(fix.win_id).expect("pose");
    let (cx, cy) = pose
        .project_point_with_offset_f64((0.0, 0.0), (200.0, 150.0))
        .expect("center");
    let serial = fix.enter_at((cx, cy).into());
    fix.client.data.reset_counters();
    fix.client.data.warp(&fix.window.surface, 0.0, 0.0, serial);
    fix.pump();
    let (ex, ey) = pose
        .project_point_with_offset_f64((0.0, 0.0), (0.0, 0.0))
        .expect("corner");
    assert_eq!(
        fix.client.data.motions, 1,
        "corner warp must not be dropped"
    );
    assert_point_close(fix.state.pointer_location, (ex, ey), "rotated corner warp");

    let placement = fix
        .state
        .warp_root_placement(&fix.server_wl_surface())
        .expect("placement");
    let projected = placement
        .project_root_local((0.0, 0.0).into())
        .expect("proj");
    let roundtrip = placement.unproject_root_local(projected).expect("unproj");
    assert!(
        (roundtrip.x).abs() < 1e-9 && (roundtrip.y).abs() < 1e-9,
        "f64 corner round-trip drifted: {roundtrip:?}"
    );
}

#[test]
fn confined_floating_ssd_warp_relative_motion_has_no_inset_jump() {
    let mut fix = WarpFixture::new("kylver-warp-ssd-confine", (400, 300));
    fix.state.dispatch(Action::SetFloatingRect {
        id: fix.win_id,
        rect: Rect::new(160.0, 140.0, 400.0, 300.0),
    });
    settle(&mut fix.state);
    let insets = crate::ssd_input::window_content_insets(
        &fix.state,
        fix.win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let origin = fix.content_origin();
    let serial = fix.enter_at((origin.x + 20.0, origin.y + 20.0).into());
    let qh = fix.client.handle();
    let confine = fix
        .client
        .data
        .constraints
        .as_ref()
        .expect("constraints")
        .confine_pointer(
            &fix.window.surface,
            fix.client.data.pointer.as_ref().expect("pointer"),
            None,
            zwp_pointer_constraints_v1::Lifetime::Persistent,
            &qh,
            (),
        );
    fix.pump();
    assert!(fix.client.data.confined);
    fix.client
        .data
        .warp(&fix.window.surface, 30.0, 25.0, serial);
    fix.pump();
    fix.client.data.reset_counters();
    let _ =
        fix.state
            .apply_relative_pointer_motion((2.0, 0.0).into(), (2.0, 0.0).into(), 20, 20_000);
    fix.pump();
    let local = fix.client.data.last_local.expect("relative motion local");
    assert!(
        (local.0 - 32.0).abs() < 0.25 && (local.1 - 25.0).abs() < 0.25,
        "expected no inset jump (insets={insets:?}); got {local:?}"
    );
    confine.destroy();
    fix.pump();
}

#[test]
fn input_region_rounding_csd_shadow_margin_null_buffer_and_scaled_xwayland_warp() {
    let mut fix = WarpFixture::new("kylver-warp-edge-cases", (400, 300));
    let origin = fix.root_origin();
    let serial = fix.enter_at((origin.x + 5.0, origin.y + 5.0).into());
    let qh = fix.client.handle();
    let region = fix
        .client
        .data
        .globals
        .compositor
        .as_ref()
        .expect("compositor")
        .create_region(&qh, ());
    region.add(0, 0, 10, 10);
    fix.window.surface.set_input_region(Some(&region));
    fix.window.surface.commit();
    fix.pump();

    // 9.6 rounds to 10 (outside [0, 10)), whereas floor() would accept 9.
    let before = fix.state.pointer_location;
    fix.client.data.warp(&fix.window.surface, 9.6, 5.0, serial);
    fix.pump();
    assert_eq!(
        fix.state.pointer_location, before,
        "9.6 rounds outside region"
    );
    fix.window.surface.set_input_region(None);
    fix.window.surface.commit();
    fix.pump();

    // Confined warp rejects CSD shadow margin outside xdg window geometry.
    fix.window.xdg.set_window_geometry(20, 20, 360, 260);
    fix.window.surface.commit();
    fix.pump();
    let geo_origin = fix.content_origin();
    let geo_serial = fix.enter_at((geo_origin.x + 30.0, geo_origin.y + 30.0).into());
    let confine = fix
        .client
        .data
        .constraints
        .as_ref()
        .expect("constraints")
        .confine_pointer(
            &fix.window.surface,
            fix.client.data.pointer.as_ref().expect("pointer"),
            None,
            zwp_pointer_constraints_v1::Lifetime::Persistent,
            &qh,
            (),
        );
    fix.pump();
    let before_shadow = fix.state.pointer_location;
    fix.client
        .data
        .warp(&fix.window.surface, 5.0, 5.0, geo_serial);
    fix.client
        .data
        .warp(&fix.window.surface, 390.0, 290.0, geo_serial);
    fix.pump();
    assert_eq!(
        fix.state.pointer_location, before_shadow,
        "confined warp must reject CSD shadow margin"
    );
    fix.client
        .data
        .warp(&fix.window.surface, 20.0, 20.0, geo_serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (geo_origin.x, geo_origin.y),
        "confined warp accepts min xdg window geometry boundary",
    );
    fix.client
        .data
        .warp(&fix.window.surface, 379.0, 279.0, geo_serial);
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (geo_origin.x + 359.0, geo_origin.y + 259.0),
        "confined warp accepts max xdg window geometry boundary",
    );
    confine.destroy();
    fix.window.xdg.set_window_geometry(0, 0, 400, 300);
    fix.window.surface.commit();
    fix.pump();

    // Null-buffer root is rejected before refresh_pointer_focus clears pointer focus.
    let null_serial =
        fix.enter_at((fix.content_origin().x + 20.0, fix.content_origin().y + 20.0).into());
    let before_null = fix.state.pointer_location;
    fix.window.surface.attach(None, 0, 0);
    fix.window.surface.commit();
    fix.pump();
    fix.client
        .data
        .warp(&fix.window.surface, 100.0, 100.0, null_serial);
    fix.pump();
    assert_eq!(
        fix.state.pointer_location, before_null,
        "null-buffer root must reject warp"
    );

    // Scaled XWayland warp divides incoming coordinates by output scale (2x).
    let mut xw_fix = WarpFixture::new("kylver-warp-xwayland-scale", (400, 300));
    let out_id = xw_fix.state.outputs.primary_output().expect("primary").id;
    xw_fix
        .state
        .reconfigure_output(
            out_id,
            OutputSummary {
                name: "DP-1".to_owned(),
                width: 2560,
                height: 1440,
                refresh_mhz: 60_000,
                scale_120: 240,
                x: 0,
                y: 0,
                enabled: true,
                ..OutputSummary::default()
            },
        )
        .expect("reconfigure 2x");
    xw_fix.state.xwayland_client = Some(xw_fix.client.server.clone());
    xw_fix.state.sync_xwayland_scale();
    settle(&mut xw_fix.state);
    let xw_origin = xw_fix.root_origin();
    let xw_serial = xw_fix.enter_at((xw_origin.x + 20.0, xw_origin.y + 20.0).into());
    xw_fix
        .client
        .data
        .warp(&xw_fix.window.surface, 200.0, 120.0, xw_serial);
    xw_fix.pump();
    assert_point_close(
        xw_fix.state.pointer_location,
        (xw_origin.x + 100.0, xw_origin.y + 60.0),
        "scaled XWayland warp",
    );
}

#[test]
fn confined_csd_geometry_offset_relative_motion_and_hint_stay_in_geometry() {
    let mut fix = WarpFixture::new("kylver-warp-csd-geo-offset", (400, 300));
    fix.window.xdg.set_window_geometry(20, 20, 360, 260);
    fix.window.surface.commit();
    fix.pump();
    fix.state.dispatch(Action::SetFloatingRect {
        id: fix.win_id,
        rect: Rect::new(100.0, 100.0, 400.0, 300.0),
    });
    settle(&mut fix.state);
    let insets = crate::ssd_input::window_content_insets(
        &fix.state,
        fix.win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );

    for (extra_w, extra_h, label) in [(0.0, 0.0, "exact"), (40.0, 40.0, "oversized")] {
        fix.state.dispatch(Action::SetFloatingRect {
            id: fix.win_id,
            rect: Rect::new(
                100.0,
                100.0,
                360.0 + extra_w + insets.left + insets.right,
                260.0 + extra_h + insets.top + insets.bottom,
            ),
        });
        settle(&mut fix.state);
        let root_origin = fix.root_origin();
        let content_origin = fix.content_origin();
        let serial = fix.enter_at((content_origin.x + 180.0, content_origin.y + 130.0).into());
        let qh = fix.client.handle();
        let confine = fix
            .client
            .data
            .constraints
            .as_ref()
            .expect("constraints")
            .confine_pointer(
                &fix.window.surface,
                fix.client.data.pointer.as_ref().expect("pointer"),
                None,
                zwp_pointer_constraints_v1::Lifetime::Persistent,
                &qh,
                (),
            );
        fix.pump();
        assert!(fix.client.data.confined, "{label}: confine active");

        fix.client
            .data
            .warp(&fix.window.surface, 370.0, 270.0, serial);
        fix.pump();
        assert_point_close(
            fix.state.pointer_location,
            (root_origin.x + 370.0, root_origin.y + 270.0),
            label,
        );
        fix.client.data.reset_counters();
        let _ = fix.state.apply_relative_pointer_motion(
            (1.0, 0.0).into(),
            (1.0, 0.0).into(),
            20,
            20_000,
        );
        fix.pump();
        let local = fix.client.data.last_local.expect("relative motion local");
        assert!(
            (local.0 - 371.0).abs() < 0.25 && (local.1 - 270.0).abs() < 0.25,
            "{label}: expected (371, 270) without geo_offset snap, got {local:?}"
        );

        fix.client.data.reset_counters();
        let _ = fix.state.apply_relative_pointer_motion(
            (40.0, 40.0).into(),
            (40.0, 40.0).into(),
            30,
            30_000,
        );
        fix.pump();
        let max_local = fix.client.data.last_local.expect("max clamped local");
        assert!(
            (max_local.0 - 379.0).abs() < 0.25 && (max_local.1 - 279.0).abs() < 0.25,
            "{label}: expected right/bottom clamp (379, 279), got {max_local:?}"
        );
        assert_point_close(
            fix.state.pointer_location,
            (content_origin.x + 359.0, content_origin.y + 259.0),
            label,
        );

        fix.client.data.reset_counters();
        let _ = fix.state.apply_relative_pointer_motion(
            (-500.0, -500.0).into(),
            (-500.0, -500.0).into(),
            40,
            40_000,
        );
        fix.pump();
        let min_local = fix.client.data.last_local.expect("min clamped local");
        assert!(
            (min_local.0 - 20.0).abs() < 0.25 && (min_local.1 - 20.0).abs() < 0.25,
            "{label}: expected left/top clamp (20, 20), got {min_local:?}"
        );
        assert_point_close(
            fix.state.pointer_location,
            (content_origin.x, content_origin.y),
            label,
        );
        confine.destroy();
        fix.pump();
    }

    let content_origin = fix.content_origin();
    let qh = fix.client.handle();
    let lock = fix
        .client
        .data
        .constraints
        .as_ref()
        .expect("constraints")
        .lock_pointer(
            &fix.window.surface,
            fix.client.data.pointer.as_ref().expect("pointer"),
            None,
            zwp_pointer_constraints_v1::Lifetime::Persistent,
            &qh,
            (),
        );
    fix.pump();
    assert!(fix.client.data.locked);

    lock.set_cursor_position_hint(379.0, 279.0);
    fix.window.surface.commit();
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (content_origin.x + 359.0, content_origin.y + 259.0),
        "locked hint preserves max geometry corner",
    );

    lock.set_cursor_position_hint(395.0, 295.0);
    fix.window.surface.commit();
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (content_origin.x + 359.0, content_origin.y + 259.0),
        "locked hint clamps right/bottom shadow margin",
    );

    lock.set_cursor_position_hint(5.0, 5.0);
    fix.window.surface.commit();
    fix.pump();
    assert_point_close(
        fix.state.pointer_location,
        (content_origin.x, content_origin.y),
        "locked hint clamps top/left shadow margin",
    );
    lock.destroy();
    fix.pump();
}
