// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use super::*;
use kylver_core::{LayoutValue, WindowPose};
use wayland::{ShmGlobals, TestClient, TestWindow, ack_configure, dispatch_event, pong};
use wayland_client::{
    Proxy,
    protocol::{
        wl_buffer, wl_compositor, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool,
        wl_subcompositor, wl_subsurface, wl_surface, wl_touch,
    },
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};

const POSE_TEST_MANIFEST: &str = r#"
id = "kylver.test_pose"
name = "Test Pose"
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
		x = 100,
		y = 100,
		width = 400,
		height = 300,
		scale = 0.35,
		scale_x = 1.0,
		scale_y = 1.0,
		anchor_x = 0.5,
		anchor_y = 0.5,
		rotation = 0.0,
		rotate_x = 0.0,
		rotate_y = 0.0,
		perspective = 0.0,
		decorations = "none",
	}
end

function TestPose.on_command(state, command, args, _ctx)
	if command ~= "set_pose" then
		return state, { handled = false }
	end
	if type(args.x) == "number" then state.x = args.x end
	if type(args.y) == "number" then state.y = args.y end
	if type(args.width) == "number" then state.width = args.width end
	if type(args.height) == "number" then state.height = args.height end
	if type(args.scale) == "number" then state.scale = args.scale end
	if type(args.scale_x) == "number" then state.scale_x = args.scale_x end
	if type(args.scale_y) == "number" then state.scale_y = args.scale_y end
	if type(args.anchor_x) == "number" then state.anchor_x = args.anchor_x end
	if type(args.anchor_y) == "number" then state.anchor_y = args.anchor_y end
	if type(args.rotation) == "number" then state.rotation = args.rotation end
	if type(args.rotate_x) == "number" then state.rotate_x = args.rotate_x end
	if type(args.rotate_y) == "number" then state.rotate_y = args.rotate_y end
	if type(args.perspective) == "number" then state.perspective = args.perspective end
	if type(args.decorations) == "string" then state.decorations = args.decorations end
	return state, { handled = true }
end

function TestPose.compute(ctx, state)
	local s = state or TestPose.init_workspace(ctx)
	local poses = {}
	for _, win in ipairs(ctx.windows) do
		poses[win.id] = {
			rect = { x = s.x, y = s.y, width = s.width, height = s.height },
			scale = s.scale,
			scale_x = s.scale_x,
			scale_y = s.scale_y,
			anchor = { x = s.anchor_x, y = s.anchor_y },
			rotation = s.rotation,
			rotate_x = s.rotate_x,
			rotate_y = s.rotate_y,
			perspective = s.perspective,
			z_index = 10,
			opacity = 1.0,
			decorations = s.decorations,
			hover_focusable = false,
		}
	end
	return poses
end

return TestPose
"#;

#[derive(Default)]
struct PoseClient {
    globals: ShmGlobals,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    pointer: Option<wl_pointer::WlPointer>,
    touch: Option<wl_touch::WlTouch>,
    pointer_surface: Option<wayland_client::backend::ObjectId>,
    pointer_local: Option<(f64, f64)>,
    pointer_motions: usize,
    touch_surface: Option<wayland_client::backend::ObjectId>,
    touch_local: Option<(f64, f64)>,
}

dispatch_event!(
    PoseClient,
    wl_registry::WlRegistry,
    |client, reg, event, qh| {
        client.globals.bind(reg, &event, qh);
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "wl_subcompositor"
        {
            client.subcompositor = Some(reg.bind(name, version.min(1), qh, ()));
        }
    }
);
dispatch_event!(
    PoseClient,
    xdg_surface::XdgSurface,
    |_, surface, event, _| ack_configure(surface, event)
);
dispatch_event!(PoseClient, wl_pointer::WlPointer, |client, _, event, _| {
    match event {
        wl_pointer::Event::Enter {
            surface,
            surface_x,
            surface_y,
            ..
        } => {
            client.pointer_surface = Some(surface.id());
            client.pointer_local = Some((surface_x, surface_y));
        }
        wl_pointer::Event::Leave { .. } => {
            client.pointer_surface = None;
        }
        wl_pointer::Event::Motion {
            surface_x,
            surface_y,
            ..
        } => {
            client.pointer_motions += 1;
            client.pointer_local = Some((surface_x, surface_y));
        }
        _ => {}
    }
});
dispatch_event!(PoseClient, wl_touch::WlTouch, |client, _, event, _| {
    match event {
        wl_touch::Event::Down { surface, x, y, .. } => {
            client.touch_surface = Some(surface.id());
            client.touch_local = Some((x, y));
        }
        wl_touch::Event::Motion { x, y, .. } => {
            client.touch_local = Some((x, y));
        }
        wl_touch::Event::Up { .. } => {
            client.touch_surface = None;
        }
        _ => {}
    }
});
wayland_client::delegate_noop!(PoseClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(PoseClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(PoseClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(PoseClient: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(PoseClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(PoseClient: ignore wl_subcompositor::WlSubcompositor);
wayland_client::delegate_noop!(PoseClient: ignore wl_subsurface::WlSubsurface);
wayland_client::delegate_noop!(PoseClient: ignore xdg_toplevel::XdgToplevel);
wayland_client::delegate_noop!(PoseClient: ignore xdg_popup::XdgPopup);
wayland_client::delegate_noop!(PoseClient: ignore xdg_positioner::XdgPositioner);
wayland_client::delegate_noop!(PoseClient: ignore wl_seat::WlSeat);
dispatch_event!(PoseClient, xdg_wm_base::XdgWmBase, |_, wm, event, _| pong(
    wm, event
));

fn forward_pose_point(pose: &WindowPose, local_x: f64, local_y: f64) -> Point<f64, Logical> {
    let anchor_x = f64::from(pose.rect.width) * f64::from(pose.anchor.x);
    let anchor_y = f64::from(pose.rect.height) * f64::from(pose.anchor.y);
    let origin_x = f64::from(pose.rect.x) + anchor_x;
    let origin_y = f64::from(pose.rect.y) + anchor_y;

    let sx = (local_x - anchor_x) * f64::from(pose.scale);
    let sy = (local_y - anchor_y) * f64::from(pose.scale);
    let (sin_r, cos_r) = f64::from(pose.rotation).sin_cos();
    (
        origin_x + sx * cos_r - sy * sin_r,
        origin_y + sx * sin_r + sy * cos_r,
    )
        .into()
}

fn assert_point_close(actual: (f64, f64), expected: (f64, f64), label: &str) {
    assert!(
        (actual.0 - expected.0).abs() < 0.05 && (actual.1 - expected.1).abs() < 0.05,
        "{label}: expected {expected:?}, got {actual:?}"
    );
}

struct PoseFixture {
    _tmp: tempfile::TempDir,
    display: Display<KylverState>,
    state: KylverState,
    client: TestClient<PoseClient>,
    window: TestWindow,
    _pool: wl_shm_pool::WlShmPool,
    _buffer: wl_buffer::WlBuffer,
}

impl PoseFixture {
    fn new(name: &str) -> Self {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let plugin_dir = tmp.path().join("test_pose");
        std::fs::create_dir_all(&plugin_dir).expect("create plugin dir");
        std::fs::write(plugin_dir.join("manifest.toml"), POSE_TEST_MANIFEST)
            .expect("write manifest");
        std::fs::write(plugin_dir.join("layout.luau"), POSE_TEST_LUAU).expect("write layout");
        let theme_path = tmp.path().join("theme.toml");
        std::fs::write(&theme_path, "[motion]\nanimations_enabled = false\n").expect("write theme");
        let theme_store = ThemeStore::load_from_paths(None, Some(theme_path));

        let display: Display<KylverState> = Display::new().expect("create display");
        let state = KylverState::new_with_theme_store(
            display.handle(),
            name.to_owned(),
            Size::new(1280, 720),
            true,
            Some(tmp.path()),
            None,
            Some("kylver.test_pose"),
            theme_store,
        )
        .expect("init KylverState");

        let mut client = TestClient::new(&display, PoseClient::default());
        let mut display = display;
        let mut state = state;
        client.pump(&mut display, &mut state, 8);
        let qh = client.handle();
        let seat = client.data.globals.seat();
        client.data.pointer = Some(seat.get_pointer(&qh, ()));
        client.data.touch = Some(seat.get_touch(&qh, ()));
        let window = client.data.globals.window(&qh);
        let (pool, buffer) = client.data.globals.buffer(&qh, c"pose-root", (400, 300));
        window.attach(&buffer);
        client.pump(&mut display, &mut state, 8);
        wayland::settle(&mut state);

        Self {
            _tmp: tmp,
            display,
            state,
            client,
            window,
            _pool: pool,
            _buffer: buffer,
        }
    }

    fn pump(&mut self) {
        self.client.pump(&mut self.display, &mut self.state, 6);
    }

    fn set_pose(&mut self, args: BTreeMap<String, LayoutValue>) {
        self.state.dispatch(Action::LayoutCommand {
            command: "set_pose".to_owned(),
            args,
        });
        wayland::settle(&mut self.state);
        self.state.sync_pointer_focus_if_changed(60);
        self.pump();
    }

    fn win_id(&self) -> WindowId {
        *self
            .state
            .core
            .window_order()
            .first()
            .expect("window registered")
    }

    fn pose(&self) -> WindowPose {
        self.state.visual_pose(self.win_id()).expect("visual pose")
    }
}

#[test]
fn scaled_window_delivers_inverse_scaled_pointer_and_touch_coords() {
    let mut fix = PoseFixture::new("kylver-pose-scale-test");
    let pose = fix.pose();
    assert!((pose.scale - 0.35).abs() < 1e-4);

    // Move across visual top-left, center, and bottom-right of the 0.35x-scaled 400x300 window.
    for (lx, ly) in [(0.0, 0.0), (200.0, 150.0), (390.0, 290.0)] {
        let screen = forward_pose_point(&pose, lx, ly);
        fix.state.apply_pointer_motion(screen, 10);
        fix.pump();
        assert_eq!(
            fix.client.data.pointer_surface.as_ref(),
            Some(&fix.window.surface.id())
        );
        assert_point_close(
            fix.client.data.pointer_local.expect("pointer local"),
            (lx, ly),
            "wl_pointer scaled coord",
        );
    }

    // Pointer drag (active ClickGrab) must keep delivering inverse-scaled coords.
    const BTN_LEFT: u32 = 0x110;
    let down_pos = forward_pose_point(&pose, 390.0, 290.0);
    fix.state.apply_pointer_motion(down_pos, 15);
    fix.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 16);
    fix.state
        .apply_pointer_motion(forward_pose_point(&pose, 60.0, 50.0), 17);
    fix.pump();
    assert_point_close(
        fix.client.data.pointer_local.expect("pointer drag local"),
        (60.0, 50.0),
        "wl_pointer drag (ClickGrab) scaled coord",
    );
    fix.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, 18);
    fix.pump();

    assert_touch_drag_and_rescale(&mut fix, &pose);
}

fn assert_touch_drag_and_rescale(fix: &mut PoseFixture, pose: &WindowPose) {
    let slot = smithay::backend::input::TouchSlot::from(Some(1));
    let down_pos = forward_pose_point(pose, 390.0, 290.0);
    fix.state.handle_touch_down(slot, down_pos, 20);
    fix.state.handle_touch_frame();
    fix.pump();
    assert_eq!(
        fix.client.data.touch_surface.as_ref(),
        Some(&fix.window.surface.id())
    );
    assert_point_close(
        fix.client.data.touch_local.expect("touch down local"),
        (390.0, 290.0),
        "wl_touch down scaled coord",
    );

    let move_pos = forward_pose_point(pose, 80.0, 60.0);
    fix.state.handle_touch_motion(slot, move_pos, 30);
    fix.state.handle_touch_frame();
    fix.pump();
    assert_point_close(
        fix.client.data.touch_local.expect("touch motion local"),
        (80.0, 60.0),
        "wl_touch motion scaled coord",
    );
    fix.state.handle_touch_up(slot, 40);
    fix.state.handle_touch_frame();

    // Rescaling under a still cursor must re-emit wl_pointer::motion with updated local coords.
    let still_screen = forward_pose_point(pose, 300.0, 220.0);
    fix.state.apply_pointer_motion(still_screen, 50);
    fix.pump();
    let motions_before = fix.client.data.pointer_motions;
    let mut args = BTreeMap::new();
    args.insert("scale".to_owned(), LayoutValue::Float(0.7));
    fix.set_pose(args);
    let new_pose = fix.pose();
    assert!(fix.client.data.pointer_motions > motions_before);
    let expected = (
        200.0 + (300.0 - 200.0) * (0.35 / 0.7),
        150.0 + (220.0 - 150.0) * (0.35 / 0.7),
    );
    assert!((new_pose.scale - 0.7).abs() < 1e-4);
    assert_point_close(
        fix.client.data.pointer_local.expect("rescaled local"),
        expected,
        "rescaled still cursor",
    );
}

#[test]
fn rotated_anchored_window_hits_and_inverse_transforms_pointer_and_subsurface() {
    let mut fix = PoseFixture::new("kylver-pose-rot-sub-test");
    let qh = fix.client.handle();
    let sub_surface = fix
        .client
        .data
        .globals
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&qh, ());
    let sub = fix
        .client
        .data
        .subcompositor
        .as_ref()
        .expect("wl_subcompositor")
        .get_subsurface(&sub_surface, &fix.window.surface, &qh, ());
    sub.set_desync();
    sub.set_position(150, 80);
    let (_sub_pool, sub_buf) = fix.client.data.globals.buffer(&qh, c"pose-sub", (120, 90));
    sub_surface.attach(Some(&sub_buf), 0, 0);
    sub_surface.commit();
    fix.window.surface.commit();
    fix.pump();

    let mut args = BTreeMap::new();
    args.insert("x".to_owned(), LayoutValue::Float(200.0));
    args.insert("y".to_owned(), LayoutValue::Float(150.0));
    args.insert("scale".to_owned(), LayoutValue::Float(0.6));
    args.insert("anchor_x".to_owned(), LayoutValue::Float(0.0));
    args.insert("anchor_y".to_owned(), LayoutValue::Float(0.5));
    args.insert("rotation".to_owned(), LayoutValue::Float(0.35));
    fix.set_pose(args);
    let pose = fix.pose();

    // Point on root surface outside subsurface.
    let root_screen = forward_pose_point(&pose, 60.0, 220.0);
    fix.state.apply_pointer_motion(root_screen, 10);
    fix.pump();
    assert_eq!(
        fix.client.data.pointer_surface.as_ref(),
        Some(&fix.window.surface.id())
    );
    assert_point_close(
        fix.client.data.pointer_local.expect("root local"),
        (60.0, 220.0),
        "rotated root surface",
    );

    // Point inside subsurface (subsurface-local 40, 30 -> root-local 190, 110).
    let sub_screen = forward_pose_point(&pose, 190.0, 110.0);
    fix.state.apply_pointer_motion(sub_screen, 20);
    fix.pump();
    assert_eq!(
        fix.client.data.pointer_surface.as_ref(),
        Some(&sub_surface.id()),
        "inverse-transformed hit-test must hit the subsurface"
    );
    assert_point_close(
        fix.client.data.pointer_local.expect("sub local"),
        (40.0, 30.0),
        "rotated subsurface local coord",
    );

    // Corner inside the unrotated axis-aligned box but outside the rotated quad must miss.
    let outside_screen = forward_pose_point(&pose, 390.0, -25.0);
    assert!(
        fix.state.surface_under_point(outside_screen).is_none(),
        "point outside rotated quad must not hit"
    );
}

#[test]
fn scaled_window_with_geo_offset_and_ssd_insets_inverse_transforms_coords() {
    let mut fix = PoseFixture::new("kylver-pose-geo-ssd-test");
    fix.window.xdg.set_window_geometry(10, 12, 380, 260);
    fix.window.surface.commit();
    fix.pump();

    let mut args = BTreeMap::new();
    args.insert("scale".to_owned(), LayoutValue::Float(0.5));
    args.insert(
        "decorations".to_owned(),
        LayoutValue::String("floating_titlebar".to_owned()),
    );
    fix.set_pose(args);
    let pose = fix.pose();
    let insets = crate::ssd_input::window_content_insets(
        &fix.state,
        fix.win_id(),
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    assert!(insets.top > 0.0, "floating_titlebar must produce top inset");

    let content_x = 190.0;
    let content_y = 130.0;
    let screen = forward_pose_point(
        &pose,
        f64::from(insets.left) + content_x,
        f64::from(insets.top) + content_y,
    );
    fix.state.apply_pointer_motion(screen, 10);
    fix.pump();
    assert_point_close(
        fix.client.data.pointer_local.expect("ssd+geo local"),
        (content_x + 10.0, content_y + 12.0),
        "scaled window with SSD insets and geo_offset",
    );
}

fn attach_test_subsurface(
    fix: &mut PoseFixture,
    name: &std::ffi::CStr,
    position: (i32, i32),
    size: (i32, i32),
) -> (wl_subsurface::WlSubsurface, wl_surface::WlSurface) {
    let qh = fix.client.handle();
    let sub_surface = fix
        .client
        .data
        .globals
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&qh, ());
    let sub = fix
        .client
        .data
        .subcompositor
        .as_ref()
        .expect("wl_subcompositor")
        .get_subsurface(&sub_surface, &fix.window.surface, &qh, ());
    sub.set_desync();
    sub.set_position(position.0, position.1);
    let (_sub_pool, sub_buf) = fix.client.data.globals.buffer(&qh, name, size);
    sub_surface.attach(Some(&sub_buf), 0, 0);
    sub_surface.commit();
    fix.window.surface.commit();
    fix.pump();
    (sub, sub_surface)
}

#[test]
fn perspective_3d_and_non_uniform_scale_inverse_project_pointer_and_subsurface() {
    let mut fix = PoseFixture::new("kylver-pose-3d-test");
    let (_sub, sub_surface) =
        attach_test_subsurface(&mut fix, c"pose-3d-sub", (160, 90), (120, 80));

    let mut args = BTreeMap::new();
    args.insert("x".to_owned(), LayoutValue::Float(220.0));
    args.insert("y".to_owned(), LayoutValue::Float(140.0));
    args.insert("scale".to_owned(), LayoutValue::Float(1.0));
    args.insert("scale_x".to_owned(), LayoutValue::Float(1.2));
    args.insert("scale_y".to_owned(), LayoutValue::Float(0.8));
    args.insert("anchor_x".to_owned(), LayoutValue::Float(0.5));
    args.insert("anchor_y".to_owned(), LayoutValue::Float(0.5));
    args.insert("rotation".to_owned(), LayoutValue::Float(0.12));
    args.insert("rotate_x".to_owned(), LayoutValue::Float(-0.22));
    args.insert("rotate_y".to_owned(), LayoutValue::Float(0.38));
    args.insert("perspective".to_owned(), LayoutValue::Float(850.0));
    fix.set_pose(args);
    let pose = fix.pose();

    let (rx, ry) = pose.project_point(50.0, 210.0).expect("projected root");
    fix.state
        .apply_pointer_motion((f64::from(rx), f64::from(ry)).into(), 10);
    fix.pump();
    assert_eq!(
        fix.client.data.pointer_surface.as_ref(),
        Some(&fix.window.surface.id())
    );
    assert_point_close(
        fix.client.data.pointer_local.expect("3d root local"),
        (50.0, 210.0),
        "3D perspective root surface",
    );

    let (sx, sy) = pose.project_point(210.0, 125.0).expect("projected sub");
    fix.state
        .apply_pointer_motion((f64::from(sx), f64::from(sy)).into(), 20);
    fix.pump();
    assert_eq!(
        fix.client.data.pointer_surface.as_ref(),
        Some(&sub_surface.id()),
        "3D ray-plane hit-test must hit the subsurface"
    );
    assert_point_close(
        fix.client.data.pointer_local.expect("3d sub local"),
        (50.0, 35.0),
        "3D perspective subsurface local coord",
    );

    let (ox, oy) = pose.project_point(-15.0, 150.0).expect("projected outside");
    assert!(
        fix.state
            .surface_under_point((f64::from(ox), f64::from(oy)).into())
            .is_none(),
        "point outside tilted quad must miss"
    );
}

#[test]
fn edge_on_3d_pose_rejects_pointer_hit_testing() {
    let mut fix = PoseFixture::new("kylver-pose-edge-on-test");
    let mut args = BTreeMap::new();
    args.insert("scale".to_owned(), LayoutValue::Float(1.0));
    args.insert(
        "rotate_y".to_owned(),
        LayoutValue::Float(std::f32::consts::FRAC_PI_2.into()),
    );
    args.insert("perspective".to_owned(), LayoutValue::Float(800.0));
    fix.set_pose(args);

    assert!(
        fix.state
            .surface_under_point((300.0, 250.0).into())
            .is_none()
    );
}

#[test]
fn near_plane_crossing_3d_pose_rejects_pointer_hit_testing() {
    let mut fix = PoseFixture::new("kylver-pose-near-plane-test");
    let mut args = BTreeMap::new();
    args.insert("x".to_owned(), LayoutValue::Float(100.0));
    args.insert("y".to_owned(), LayoutValue::Float(100.0));
    args.insert("width".to_owned(), LayoutValue::Float(600.0));
    args.insert("height".to_owned(), LayoutValue::Float(300.0));
    args.insert("scale".to_owned(), LayoutValue::Float(1.0));
    args.insert("rotate_y".to_owned(), LayoutValue::Float(1.1));
    args.insert("perspective".to_owned(), LayoutValue::Float(200.0));
    fix.set_pose(args);
    let pose = fix.pose();
    assert_eq!(pose.projected_corners(), None);
    // Anchor center (400, 250) has w = 1.0, yet rendering skips the whole window.
    assert!(
        fix.state
            .surface_under_point((400.0, 250.0).into())
            .is_none()
    );
}

fn attach_test_popup(
    fix: &mut PoseFixture,
    size: (i32, i32),
) -> (
    wl_surface::WlSurface,
    xdg_surface::XdgSurface,
    xdg_positioner::XdgPositioner,
    xdg_popup::XdgPopup,
    wl_shm_pool::WlShmPool,
    wl_buffer::WlBuffer,
) {
    let qh = fix.client.handle();
    let popup_surface = fix
        .client
        .data
        .globals
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&qh, ());
    let wm_base = fix.client.data.globals.wm_base();
    let popup_xdg = wm_base.get_xdg_surface(&popup_surface, &qh, ());
    let positioner = wm_base.create_positioner(&qh, ());
    positioner.set_size(size.0, size.1);
    positioner.set_anchor_rect(0, 0, 10, 10);
    let popup = popup_xdg.get_popup(Some(&fix.window.xdg), &positioner, &qh, ());
    popup_surface.commit();
    fix.pump();
    let (pool, buffer) = fix.client.data.globals.buffer(&qh, c"pose-popup", size);
    popup_surface.attach(Some(&buffer), 0, 0);
    popup_surface.damage_buffer(0, 0, size.0, size.1);
    popup_surface.commit();
    fix.pump();
    (popup_surface, popup_xdg, positioner, popup, pool, buffer)
}

#[test]
fn degenerate_and_near_plane_3d_poses_reject_popup_hit_testing() {
    let mut fix = PoseFixture::new("kylver-pose-popup-reject-test");
    let (popup_surface, _popup_xdg, _positioner, _popup, _pool, _buffer) =
        attach_test_popup(&mut fix, (120, 80));

    let mut tilted = BTreeMap::new();
    tilted.insert("x".to_owned(), LayoutValue::Float(100.0));
    tilted.insert("y".to_owned(), LayoutValue::Float(100.0));
    tilted.insert("width".to_owned(), LayoutValue::Float(600.0));
    tilted.insert("height".to_owned(), LayoutValue::Float(300.0));
    tilted.insert("scale".to_owned(), LayoutValue::Float(1.0));
    tilted.insert("rotate_y".to_owned(), LayoutValue::Float(0.25));
    tilted.insert("perspective".to_owned(), LayoutValue::Float(800.0));
    fix.set_pose(tilted);
    let (px, py) = fix
        .pose()
        .project_point(0.0, 0.0)
        .expect("valid popup anchor");
    fix.state
        .apply_pointer_motion((f64::from(px) + 10.0, f64::from(py) + 10.0).into(), 10);
    fix.pump();
    assert_eq!(
        fix.client.data.pointer_surface.as_ref(),
        Some(&popup_surface.id()),
        "popup on valid 3D pose must be hittable"
    );

    let rejected = [
        ("near-plane", 1.1_f32, 200.0_f32),
        ("edge-on", std::f32::consts::FRAC_PI_2, 800.0_f32),
    ];
    for (label, rotate_y, perspective) in rejected {
        let mut pose_args = BTreeMap::new();
        pose_args.insert("rotate_y".to_owned(), LayoutValue::Float(rotate_y.into()));
        pose_args.insert(
            "perspective".to_owned(),
            LayoutValue::Float(perspective.into()),
        );
        fix.set_pose(pose_args);
        assert_eq!(fix.pose().projected_corners(), None);
        for pt in [(110.0, 110.0), (410.0, 260.0)] {
            assert!(
                fix.state.surface_under_point(pt.into()).is_none(),
                "popup hit-test must reject {label} parent pose at {pt:?}"
            );
        }
    }
}
