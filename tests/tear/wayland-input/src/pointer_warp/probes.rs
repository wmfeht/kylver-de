// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use kylver_compositor::state::{ClientState, KylverState};
use kylver_core::{Action, CloseOverviewMode, LayoutValue, Rect, Size, WindowPose};
use kylver_protocol::wayland::client::kylver_shell_manager_v1::PanelLayer as ClientLayer;
use kylver_tokens::{InputConfigStore, SemanticTokens, ThemeStore};
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::backend::input::{ButtonState, KeyState, Keycode};
use smithay::reexports::wayland_server::Display;
use smithay::utils::{Logical, Point, Serial};
use tear_host::Failure;
use wayland_client::Proxy;
use wayland_client::protocol::wl_output::Transform;
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::Lifetime;

use super::client::{LockerClient, PortalIcClient, ShellPanelClient, WarpClient, pump_clients};
use super::engine::{
    BTN_LEFT, KEY_A, OUT_H, OUT_W, POPUP_A_ANCHOR, POPUP_A_GEO_LOC, POPUP_A_SZ, SUB_A_OFF,
    SUB_A_SZ, WIN_A_BUF, WIN_A_GEO, WIN_B_BUF, WIN_B_GEO, map_win_with_id, new_dual_output_comp,
    point_close, window_root_origin,
};
use kylver_tear_support::wire::{
    IsolatedCompositor, drain_raw_events, wl_encode_string, wl_msg_u32s,
};

const POSE_TEST_MANIFEST: &str = r#"
id = "kylver.tear_warp_pose"
name = "Tear Warp Pose"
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
		x = 160,
		y = 120,
		width = 400,
		height = 300,
		scale = 0.5,
		anchor_x = 0.5,
		anchor_y = 0.5,
		rotation = 0.25,
		chrome = "none",
	}
end

function TestPose.on_command(state, command, args, _ctx)
	if command ~= "set_pose" then
		return state, { handled = false }
	end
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

fn enter_at(
    comp: &mut IsolatedCompositor,
    clients: &mut [&mut WarpClient],
    pos: Point<f64, Logical>,
) {
    comp.state.apply_pointer_motion(pos, 10);
    pump_clients(comp, clients);
}

fn fixed_arg(val: f64) -> u32 {
    ((val * 256.0).round() as i32) as u32
}

pub fn probe_global_and_manager_destroy() -> Option<Failure> {
    let mut comp = new_dual_output_comp("tear-warp-probe-global").ok()?;
    let mut regular = WarpClient::connect(&mut comp, ClientState::default());
    if regular.data.pointer_warp_version != Some(1) {
        return Some(Failure::assert(
            "regular-warp-global",
            format!("expected v1, got {:?}", regular.data.pointer_warp_version),
        ));
    }
    let mut sandbox =
        WarpClient::connect_sandboxed(&mut comp, &mut regular, "org.tear.WarpGlobalSandbox");
    if sandbox.data.pointer_warp_version != Some(1) {
        return Some(Failure::assert(
            "sandbox-warp-global",
            format!("expected v1, got {:?}", sandbox.data.pointer_warp_version),
        ));
    }
    let (win, win_id) = map_win_with_id(&mut comp, &mut sandbox, WIN_A_BUF, WIN_A_GEO).ok()?;
    comp.state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(100.0, 100.0, 400.0, 300.0),
    });
    comp.settle_animations();
    let origin = window_root_origin(&comp, win_id);
    enter_at(
        &mut comp,
        &mut [&mut sandbox],
        (origin.x + 20.0, origin.y + 20.0).into(),
    );
    let serial = sandbox.data.last_enter_serial?;
    let mgr = sandbox.data.pointer_warp.take()?;
    let ptr = sandbox.data.pointer.as_ref()?;
    mgr.warp_pointer(&win.surface, ptr, 120.0, 90.0, serial);
    mgr.destroy();
    sandbox.pump(&mut comp);
    if !point_close(
        comp.state.pointer_location,
        (origin.x + 120.0, origin.y + 90.0),
        0.1,
    ) {
        return Some(Failure::assert(
            "warp-before-destroy",
            format!(
                "expected warp to succeed before destroy, got {:?}",
                comp.state.pointer_location
            ),
        ));
    }
    if let Some(err) = sandbox.conn.protocol_error() {
        return Some(Failure::assert("destroy-proto-err", format!("{err:?}")));
    }
    win.destroy();
    sandbox.pump(&mut comp);
    None
}

pub fn probe_serial_validation() -> Option<Failure> {
    let mut comp = new_dual_output_comp("tear-warp-probe-serial").ok()?;
    let mut cli = WarpClient::connect(&mut comp, ClientState::default());
    let (win, win_id) = map_win_with_id(&mut comp, &mut cli, WIN_A_BUF, WIN_A_GEO).ok()?;
    let sub = cli.create_subsurface(&mut comp, &win.surface, SUB_A_OFF, Some(SUB_A_SZ));
    let qh = cli.handle();
    let ptr2 = cli.data.seat.as_ref()?.get_pointer(&qh, ());
    cli.pump(&mut comp);
    comp.state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(100.0, 100.0, 400.0, 300.0),
    });
    comp.state.dispatch(Action::FocusWindow { id: win_id });
    comp.settle_animations();

    let origin = window_root_origin(&comp, win_id);
    let start: Point<f64, Logical> = (origin.x + 20.0, origin.y + 20.0).into();
    enter_at(&mut comp, &mut [&mut cli], start);
    let enter_serial = cli.data.last_enter_serial?;

    comp.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 20);
    comp.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, 30);
    comp.state
        .handle_key_event(Keycode::new(KEY_A), KeyState::Pressed, 40);
    comp.state
        .handle_key_event(Keycode::new(KEY_A), KeyState::Released, 50);
    cli.pump(&mut comp);
    let btn_serial = cli.data.last_button_serial?;
    let kbd_serial = cli.data.last_kbd_serial?;

    cli.data.reset_step_counters();
    for bad in [
        0,
        enter_serial.wrapping_add(1),
        enter_serial.wrapping_add(99),
        btn_serial,
        kbd_serial,
    ] {
        cli.data.warp_default(&win.surface, 200.0, 150.0, bad);
    }
    cli.pump(&mut comp);
    if !point_close(comp.state.pointer_location, (start.x, start.y), 0.1) || cli.data.motions != 0 {
        return Some(Failure::assert(
            "invalid-serial-accepted",
            format!(
                "invalid serial moved pointer to {:?} (motions={})",
                comp.state.pointer_location, cli.data.motions
            ),
        ));
    }

    // Second wl_pointer object owned by the same client succeeds with exact enter serial.
    cli.data
        .warp(&win.surface, &ptr2, 220.0, 150.0, enter_serial);
    cli.pump(&mut comp);
    if !point_close(
        comp.state.pointer_location,
        (origin.x + 220.0, origin.y + 150.0),
        0.1,
    ) {
        return Some(Failure::assert(
            "second-pointer-failed",
            format!(
                "second wl_pointer warp failed: {:?}",
                comp.state.pointer_location
            ),
        ));
    }

    // Transitioning focus to child subsurface mints a new enter serial and invalidates root serial.
    cli.data.reset_step_counters();
    cli.data
        .warp_default(&sub.surface, 15.0, 20.0, enter_serial);
    cli.pump(&mut comp);
    let sub_serial = cli.data.last_enter_serial?;
    if sub_serial == enter_serial || cli.data.entered_surface != Some(sub.surface.id()) {
        return Some(Failure::assert(
            "subsurface-transition",
            format!("expected new enter on sub, old={enter_serial} new={sub_serial}"),
        ));
    }
    let at_sub = comp.state.pointer_location;
    cli.data
        .warp_default(&win.surface, 260.0, 200.0, enter_serial);
    cli.pump(&mut comp);
    if !point_close(comp.state.pointer_location, (at_sub.x, at_sub.y), 0.1) {
        return Some(Failure::assert(
            "stale-root-serial-after-sub",
            "old root enter serial still accepted after subsurface enter",
        ));
    }

    // Stale serial after leaving to empty space is rejected.
    enter_at(&mut comp, &mut [&mut cli], (5.0, 5.0).into());
    let outside = comp.state.pointer_location;
    cli.data
        .warp_default(&win.surface, 200.0, 150.0, sub_serial);
    cli.pump(&mut comp);
    if !point_close(comp.state.pointer_location, (outside.x, outside.y), 0.1) {
        return Some(Failure::assert(
            "post-leave-serial-accepted",
            "post-leave enter serial accepted",
        ));
    }

    ptr2.release();
    sub.destroy();
    win.destroy();
    cli.pump(&mut comp);
    None
}

pub fn probe_ownership_and_focus() -> Option<Failure> {
    let mut comp = new_dual_output_comp("tear-warp-probe-owner").ok()?;
    let mut cli_a = WarpClient::connect(&mut comp, ClientState::default());
    let mut cli_b = WarpClient::connect(&mut comp, ClientState::default());
    let (win_a, win_a_id) = map_win_with_id(&mut comp, &mut cli_a, WIN_A_BUF, WIN_A_GEO).ok()?;
    let (sib_a, sib_a_id) =
        map_win_with_id(&mut comp, &mut cli_a, (300, 200), (0, 0, 300, 200)).ok()?;
    let popup_a = cli_a.attach_popup(
        &mut comp,
        &win_a.xdg_surface,
        POPUP_A_ANCHOR,
        POPUP_A_SZ,
        POPUP_A_GEO_LOC,
    );
    let (win_b, win_b_id) = map_win_with_id(&mut comp, &mut cli_b, WIN_B_BUF, WIN_B_GEO).ok()?;
    comp.state.dispatch(Action::SetFloatingRect {
        id: win_a_id,
        rect: Rect::new(100.0, 100.0, 400.0, 300.0),
    });
    comp.state.dispatch(Action::SetFloatingRect {
        id: sib_a_id,
        rect: Rect::new(560.0, 100.0, 300.0, 200.0),
    });
    comp.state.dispatch(Action::SetFloatingRect {
        id: win_b_id,
        rect: Rect::new(100.0, 430.0, 360.0, 260.0),
    });
    comp.settle_animations();

    let origin_a = window_root_origin(&comp, win_a_id);
    let start: Point<f64, Logical> = (origin_a.x + 25.0, origin_a.y + 25.0).into();
    enter_at(&mut comp, &mut [&mut cli_a, &mut cli_b], start);
    let serial = cli_a.data.last_enter_serial?;

    // Unfocused sibling toplevel and unfocused same-client popup rejected.
    cli_a.data.warp_default(&sib_a.surface, 80.0, 80.0, serial);
    cli_a
        .data
        .warp_default(&popup_a.surface, 40.0, 40.0, serial);
    cli_b.data.warp_default(&win_b.surface, 80.0, 80.0, serial);
    pump_clients(&mut comp, &mut [&mut cli_a, &mut cli_b]);
    if !point_close(comp.state.pointer_location, (start.x, start.y), 0.1) {
        return Some(Failure::assert(
            "unfocused-or-cross-client-accepted",
            format!(
                "expected stay at {start:?}, got {:?}",
                comp.state.pointer_location
            ),
        ));
    }

    // Cross-client object IDs sent on raw wire must trigger Wayland invalid_object error.
    let (_srv, mut raw_stream): (_, UnixStream) = comp.insert_client(ClientState::default());
    let globals = comp.raw_registry(&mut raw_stream);
    let warp_global = globals.get("wp_pointer_warp_v1")?;
    let seat_global = globals.get("wl_seat")?;
    let comp_global = globals.get("wl_compositor")?;
    let mut init_msg = Vec::new();
    init_msg.extend_from_slice(&warp_global.bind(1, 3));
    init_msg.extend_from_slice(&seat_global.bind(7, 4));
    init_msg.extend_from_slice(&comp_global.bind(6, 5));
    init_msg.extend_from_slice(&wl_msg_u32s(4, 0, &[6])); // get_pointer(6)
    init_msg.extend_from_slice(&wl_msg_u32s(5, 0, &[7])); // create_surface(7)
    comp.send_raw(&mut raw_stream, &init_msg);
    let _ = drain_raw_events(&mut raw_stream);
    let foreign_ptr_id = 9999_u32;
    comp.send_raw(
        &mut raw_stream,
        &wl_msg_u32s(
            3,
            1,
            &[7, foreign_ptr_id, fixed_arg(10.0), fixed_arg(10.0), serial],
        ),
    );
    let evs = drain_raw_events(&mut raw_stream);
    if !evs.iter().any(|(obj, op, _)| *obj == 1 && *op == 0) {
        return Some(Failure::assert(
            "foreign-pointer-id-no-error",
            "expected wl_display.error for invalid foreign wl_pointer object id",
        ));
    }

    // Destroyed surface and released pointer queued immediately after warp must not crash.
    let ptr = cli_a.data.pointer.take()?;
    cli_a.data.warp(&win_a.surface, &ptr, 80.0, 80.0, serial);
    ptr.release();
    popup_a.destroy();
    sib_a.destroy();
    win_a.destroy();
    win_b.destroy();
    pump_clients(&mut comp, &mut [&mut cli_a, &mut cli_b]);
    None
}

pub fn probe_bounds_fixed_input_region_and_unmapped() -> Option<Failure> {
    let mut comp = new_dual_output_comp("tear-warp-probe-bounds").ok()?;
    let mut cli = WarpClient::connect(&mut comp, ClientState::default());
    let (win, win_id) = map_win_with_id(&mut comp, &mut cli, WIN_A_BUF, WIN_A_GEO).ok()?;
    let unmapped_sub = cli.create_subsurface(&mut comp, &win.surface, (10, 10), None);
    let mid_unmapped = cli.create_subsurface(&mut comp, &win.surface, (20, 20), None);
    let leaf_under_unmapped =
        cli.create_subsurface(&mut comp, &mid_unmapped.surface, (10, 10), Some((80, 80)));

    let qh = cli.handle();
    let region = cli.data.compositor.as_ref()?.create_region(&qh, ());
    region.add(20, 20, 200, 200);
    win.surface.set_input_region(Some(&region));
    win.surface.commit();
    cli.pump(&mut comp);
    comp.state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(100.0, 100.0, 400.0, 300.0),
    });
    comp.settle_animations();

    let origin = window_root_origin(&comp, win_id);
    let start: Point<f64, Logical> = (origin.x + 80.0, origin.y + 80.0).into();
    enter_at(&mut comp, &mut [&mut cli], start);
    let serial = cli.data.last_enter_serial?;

    cli.data.reset_step_counters();
    cli.data
        .warp_default(&win.surface, -1.0 / 256.0, 50.0, serial);
    cli.data
        .warp_default(&win.surface, 50.0, -1.0 / 256.0, serial);
    cli.data
        .warp_default(&win.surface, f64::from(WIN_A_BUF.0), 50.0, serial);
    cli.data
        .warp_default(&win.surface, 50.0, f64::from(WIN_A_BUF.1), serial);
    cli.data.warp_default(&win.surface, 10.0, 50.0, serial);
    cli.data.warp_default(&win.surface, 260.0, 50.0, serial);
    cli.data
        .warp_default(&unmapped_sub.surface, 1.0, 1.0, serial);
    cli.data
        .warp_default(&leaf_under_unmapped.surface, 10.0, 10.0, serial);
    cli.pump(&mut comp);
    if !point_close(comp.state.pointer_location, (start.x, start.y), 0.1) {
        return Some(Failure::assert(
            "invalid-bounds-or-unmapped-accepted",
            format!(
                "expected stay at {start:?}, got {:?} (leaf under unmapped intermediate subsurface must reject)",
                comp.state.pointer_location
            ),
        ));
    }

    // Remove input region and test exact window_geometry wl_fixed_t extremes on CSD window.
    win.surface.set_input_region(None);
    win.surface.commit();
    cli.pump(&mut comp);
    let min_x = f64::from(WIN_A_GEO.0);
    let min_y = f64::from(WIN_A_GEO.1);
    cli.data.warp_default(&win.surface, min_x, min_y, serial);
    cli.pump(&mut comp);
    if !point_close(
        comp.state.pointer_location,
        (origin.x + min_x, origin.y + min_y),
        0.05,
    ) {
        return Some(Failure::assert(
            "geo-min-coord-rejected",
            format!(
                "expected ({}, {}), got {:?}",
                origin.x + min_x,
                origin.y + min_y,
                comp.state.pointer_location
            ),
        ));
    }
    let max_x = f64::from(WIN_A_GEO.0 + WIN_A_GEO.2) - 1.0 / 256.0;
    let max_y = f64::from(WIN_A_GEO.1 + WIN_A_GEO.3) - 1.0 / 256.0;
    cli.data.warp_default(&win.surface, max_x, max_y, serial);
    cli.pump(&mut comp);
    if !point_close(
        comp.state.pointer_location,
        (origin.x + max_x, origin.y + max_y),
        0.05,
    ) {
        return Some(Failure::assert(
            "max-fixed-coord-rejected",
            format!("got {:?}", comp.state.pointer_location),
        ));
    }
    // Shadow margin outside xdg_surface.window_geometry is un-hit-testable and rejected cleanly.
    let at_max = comp.state.pointer_location;
    cli.data.warp_default(&win.surface, 0.0, 0.0, serial);
    cli.pump(&mut comp);
    if !point_close(comp.state.pointer_location, (at_max.x, at_max.y), 0.05) {
        return Some(Failure::assert(
            "shadow-margin-warp-accepted",
            format!(
                "warp into CSD shadow margin moved pointer to {:?}",
                comp.state.pointer_location
            ),
        ));
    }

    // buffer_scale = 2, buffer_transform = 90 with 400x200 buffer -> logical 100x200.
    // wp_viewport destination 200x150 overrides buffer logical size.
    let (s_win, s_win_id) =
        map_win_with_id(&mut comp, &mut cli, (400, 200), (0, 0, 200, 150)).ok()?;
    let viewport = cli
        .data
        .viewporter
        .as_ref()?
        .get_viewport(&s_win.surface, &qh, ());
    s_win.surface.set_buffer_scale(2);
    s_win.surface.set_buffer_transform(Transform::_90);
    viewport.set_destination(200, 150);
    s_win.surface.commit();
    cli.pump(&mut comp);
    comp.state.dispatch(Action::SetFloatingRect {
        id: s_win_id,
        rect: Rect::new(600.0, 100.0, 200.0, 150.0),
    });
    comp.settle_animations();
    let s_origin = window_root_origin(&comp, s_win_id);
    enter_at(
        &mut comp,
        &mut [&mut cli],
        (s_origin.x + 20.0, s_origin.y + 20.0).into(),
    );
    let s_serial = cli.data.last_enter_serial?;
    cli.data.warp_default(&s_win.surface, 0.0, 0.0, s_serial);
    cli.pump(&mut comp);
    if !point_close(comp.state.pointer_location, (s_origin.x, s_origin.y), 0.05) {
        return Some(Failure::assert(
            "zero-offset-min-rejected",
            format!("got {:?}", comp.state.pointer_location),
        ));
    }
    cli.data
        .warp_default(&s_win.surface, 180.0, 130.0, s_serial);
    cli.pump(&mut comp);
    if !point_close(
        comp.state.pointer_location,
        (s_origin.x + 180.0, s_origin.y + 130.0),
        0.1,
    ) {
        return Some(Failure::assert(
            "viewport-warp-failed",
            format!("got {:?}", comp.state.pointer_location),
        ));
    }
    let before_oob = comp.state.pointer_location;
    cli.data
        .warp_default(&s_win.surface, 205.0, 130.0, s_serial);
    cli.pump(&mut comp);
    if !point_close(
        comp.state.pointer_location,
        (before_oob.x, before_oob.y),
        0.1,
    ) {
        return Some(Failure::assert(
            "viewport-oob-accepted",
            "warp past wp_viewport destination size was accepted",
        ));
    }

    // Empty input region must reject even (0, 0).
    let empty_reg = cli.data.compositor.as_ref()?.create_region(&qh, ());
    s_win.surface.set_input_region(Some(&empty_reg));
    s_win.surface.commit();
    cli.pump(&mut comp);
    cli.data.warp_default(&s_win.surface, 20.0, 20.0, s_serial);
    cli.pump(&mut comp);
    if !point_close(
        comp.state.pointer_location,
        (before_oob.x, before_oob.y),
        0.1,
    ) {
        return Some(Failure::assert(
            "empty-input-region-accepted",
            "warp into empty input_region was accepted",
        ));
    }

    empty_reg.destroy();
    region.destroy();
    viewport.destroy();
    s_win.destroy();
    leaf_under_unmapped.destroy();
    mid_unmapped.destroy();
    unmapped_sub.destroy();
    win.destroy();
    cli.pump(&mut comp);
    None
}

pub fn probe_occluded_points() -> Option<Failure> {
    let mut comp = new_dual_output_comp("tear-warp-probe-occlusion").ok()?;
    let mut cli_a = WarpClient::connect(&mut comp, ClientState::default());
    let mut cli_b = WarpClient::connect(&mut comp, ClientState::default());
    let (win_a, win_a_id) = map_win_with_id(&mut comp, &mut cli_a, WIN_A_BUF, WIN_A_GEO).ok()?;
    let sub_a = cli_a.create_subsurface(&mut comp, &win_a.surface, SUB_A_OFF, Some(SUB_A_SZ));
    let (sib_a, sib_a_id) =
        map_win_with_id(&mut comp, &mut cli_a, (200, 150), (0, 0, 200, 150)).ok()?;
    let (win_b, win_b_id) = map_win_with_id(&mut comp, &mut cli_b, WIN_B_BUF, WIN_B_GEO).ok()?;

    comp.state.dispatch(Action::SetFloatingRect {
        id: win_a_id,
        rect: Rect::new(100.0, 100.0, 400.0, 300.0),
    });
    comp.state.dispatch(Action::SetFloatingRect {
        id: sib_a_id,
        rect: Rect::new(100.0, 310.0, 200.0, 150.0),
    });
    comp.state.dispatch(Action::SetFloatingRect {
        id: win_b_id,
        rect: Rect::new(260.0, 140.0, 360.0, 260.0),
    });
    comp.state.dispatch(Action::FocusWindow { id: sib_a_id });
    comp.state.dispatch(Action::FocusWindow { id: win_b_id });
    comp.settle_animations();

    // Put a pending pointer lock on win_b so an occlusion leak would also activate B's lock!
    let b_qh = cli_b.handle();
    let b_lock = cli_b.data.constraints.as_ref()?.lock_pointer(
        &win_b.surface,
        cli_b.data.pointer.as_ref()?,
        None,
        Lifetime::Persistent,
        &b_qh,
        (),
    );
    cli_b.pump(&mut comp);

    // Mount a shell panel overlapping the top strip of win_a.
    let _panel = ShellPanelClient::mount(
        &mut comp,
        ClientLayer::Overlay,
        "tear-warp-bar",
        (100, 100, 400, 32),
    );

    let origin_a = window_root_origin(&comp, win_a_id);
    let start: Point<f64, Logical> = (origin_a.x + 25.0, origin_a.y + 60.0).into();
    enter_at(&mut comp, &mut [&mut cli_a, &mut cli_b], start);
    // Raise win_b above win_a without moving the pointer off win_a (mirrors click-focus / floating / popup overlap).
    comp.state.dispatch(Action::FocusWindow { id: win_b_id });
    comp.settle_animations();
    let serial = cli_a.data.last_enter_serial?;
    if cli_a.data.entered_surface != Some(win_a.surface.id()) {
        return Some(Failure::assert(
            "occlusion-setup-a",
            format!(
                "expected win_a to hold pointer focus, got {:?}",
                cli_a.data.entered_surface
            ),
        ));
    }
    let pa = comp.state.core.window(win_a_id)?.desired_pose.clone();
    let pb = comp.state.core.window(win_b_id)?.desired_pose.clone();
    if pb.z_index <= pa.z_index {
        return Some(Failure::assert(
            "occlusion-setup-z",
            format!(
                "expected win_b z ({}) > win_a z ({})",
                pb.z_index, pa.z_index
            ),
        ));
    }
    cli_a.data.reset_step_counters();
    cli_b.data.reset_step_counters();
    cli_a
        .data
        .warp_default(&win_a.surface, 260.0, 140.0, serial);
    pump_clients(&mut comp, &mut [&mut cli_a, &mut cli_b]);
    if cli_b.data.enters > 0 || cli_b.data.motions > 0 || cli_b.data.locked {
        return Some(Failure::assert(
            "occluded-by-b-leaked",
            format!(
                "client A warp onto win_b leaked enters={} motions={} locked={} to client B (ptr={:?})",
                cli_b.data.enters,
                cli_b.data.motions,
                cli_b.data.locked,
                comp.state.pointer_location
            ),
        ));
    }

    // 2. Warp onto point covered by overlay shell panel.
    cli_a.data.reset_step_counters();
    cli_a.data.warp_default(&win_a.surface, 50.0, 20.0, serial);
    pump_clients(&mut comp, &mut [&mut cli_a, &mut cli_b]);
    if !point_close(comp.state.pointer_location, (start.x, start.y), 0.1)
        || cli_a.data.entered_surface != Some(win_a.surface.id())
    {
        return Some(Failure::assert(
            "occluded-by-panel-leaked",
            format!(
                "warp under overlay shell panel moved pointer to {:?} (entered={:?})",
                comp.state.pointer_location, cli_a.data.entered_surface
            ),
        ));
    }

    // 3. Warp onto point covered by same-client unfocused sibling window.
    cli_a.data.reset_step_counters();
    cli_a.data.warp_default(&win_a.surface, 60.0, 260.0, serial);
    pump_clients(&mut comp, &mut [&mut cli_a, &mut cli_b]);
    if !point_close(comp.state.pointer_location, (start.x, start.y), 0.1) {
        return Some(Failure::assert(
            "occluded-by-sibling-leaked",
            format!(
                "warp under unfocused sibling moved pointer to {:?}",
                comp.state.pointer_location
            ),
        ));
    }

    // 4. Warp onto win_a coordinates covered by win_a's own child subsurface -> allowed & focuses sub_a.
    cli_a.data.reset_step_counters();
    cli_a.data.warp_default(
        &win_a.surface,
        f64::from(SUB_A_OFF.0) + 20.0,
        f64::from(SUB_A_OFF.1) + 20.0,
        serial,
    );
    pump_clients(&mut comp, &mut [&mut cli_a, &mut cli_b]);
    if cli_a.data.entered_surface != Some(sub_a.surface.id()) {
        return Some(Failure::assert(
            "own-subsurface-warp-failed",
            format!(
                "expected focus on own sub_a, got {:?}",
                cli_a.data.entered_surface
            ),
        ));
    }

    // 5. Implicit ClickGrab while win_b overlaps win_a must not leak to win_b.
    enter_at(&mut comp, &mut [&mut cli_a, &mut cli_b], start);
    let grab_serial = cli_a.data.last_enter_serial?;
    comp.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 50);
    pump_clients(&mut comp, &mut [&mut cli_a, &mut cli_b]);
    cli_b.data.reset_step_counters();
    cli_a
        .data
        .warp_default(&win_a.surface, 260.0, 140.0, grab_serial);
    pump_clients(&mut comp, &mut [&mut cli_a, &mut cli_b]);
    if cli_b.data.enters > 0 || cli_b.data.motions > 0 || cli_b.data.locked {
        return Some(Failure::assert(
            "implicit-grab-occlusion-leaked",
            "implicit grab warp leaked to client B",
        ));
    }
    comp.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, 60);

    b_lock.destroy();
    sub_a.destroy();
    sib_a.destroy();
    win_a.destroy();
    win_b.destroy();
    pump_clients(&mut comp, &mut [&mut cli_a, &mut cli_b]);
    None
}

pub fn probe_popups_and_layer_surfaces() -> Option<Failure> {
    let mut comp = new_dual_output_comp("tear-warp-probe-popup-layer").ok()?;
    let mut cli = WarpClient::connect(&mut comp, ClientState::default());
    let (win, win_id) = map_win_with_id(&mut comp, &mut cli, WIN_A_BUF, WIN_A_GEO).ok()?;
    comp.state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(100.0, 100.0, 400.0, 300.0),
    });
    comp.settle_animations();

    let mut popup = cli.attach_popup(
        &mut comp,
        &win.xdg_surface,
        POPUP_A_ANCHOR,
        POPUP_A_SZ,
        POPUP_A_GEO_LOC,
    );
    let pop_sub = cli.create_subsurface(&mut comp, &popup.surface, (10, 10), Some((60, 40)));
    popup.sub = Some(pop_sub);

    let win_origin = window_root_origin(&comp, win_id);
    let popup_pt: Point<f64, Logical> = (
        win_origin.x + f64::from(WIN_A_GEO.0 + POPUP_A_ANCHOR.0 + 25),
        win_origin.y + f64::from(WIN_A_GEO.1 + POPUP_A_ANCHOR.1 + POPUP_A_ANCHOR.3 + 25),
    )
        .into();
    enter_at(&mut comp, &mut [&mut cli], popup_pt);
    let pop_serial = cli.data.last_enter_serial?;
    if cli.data.entered_surface != Some(popup.sub.as_ref()?.surface.id())
        && cli.data.entered_surface != Some(popup.surface.id())
    {
        return Some(Failure::assert(
            "popup-enter-setup",
            format!(
                "expected popup focus at {popup_pt:?}, got {:?}",
                cli.data.entered_surface
            ),
        ));
    }
    let before_loc = comp.state.pointer_location;
    cli.data
        .warp_default(&popup.surface, 80.0, 60.0, pop_serial);
    cli.pump(&mut comp);
    if point_close(
        comp.state.pointer_location,
        (before_loc.x, before_loc.y),
        0.1,
    ) {
        return Some(Failure::assert(
            "popup-warp-rejected",
            "valid warp on focused popup with non-zero geometry offset was rejected",
        ));
    }
    if cli.data.entered_surface != Some(popup.surface.id()) {
        return Some(Failure::assert(
            "popup-warp-lost-focus",
            format!(
                "expected popup surface focus, got {:?}",
                cli.data.entered_surface
            ),
        ));
    }
    let (plx, ply) = cli.data.last_local?;
    if (plx - 80.0).abs() > 0.25 || (ply - 60.0).abs() > 0.25 {
        return Some(Failure::assert(
            "popup-warp-local-mismatch",
            format!("expected popup local (80, 60), got ({plx:.2}, {ply:.2})"),
        ));
    }

    // Raw wire zwlr_layer_shell_v1 Top layer surface on primary output.
    let (_srv, mut layer_stream) = comp.insert_client(ClientState::default());
    let globals = comp.raw_registry(&mut layer_stream);
    let comp_g = globals.get("wl_compositor")?;
    let shm_g = globals.get("wl_shm")?;
    let seat_g = globals.get("wl_seat")?;
    let layer_g = globals.get("zwlr_layer_shell_v1")?;
    let warp_g = globals.get("wp_pointer_warp_v1")?;

    let mut msg = Vec::new();
    msg.extend_from_slice(&comp_g.bind(6, 3));
    msg.extend_from_slice(&shm_g.bind(1, 4));
    msg.extend_from_slice(&seat_g.bind(7, 5));
    msg.extend_from_slice(&layer_g.bind(4, 6));
    msg.extend_from_slice(&warp_g.bind(1, 7));
    msg.extend_from_slice(&wl_msg_u32s(5, 0, &[8])); // wl_pointer=8
    msg.extend_from_slice(&wl_msg_u32s(3, 0, &[9])); // wl_surface=9
    let mut ls_args = vec![10, 9, 0, 2]; // id=10, surf=9, output=null, layer=Top(2)
    wl_encode_string(&mut ls_args, "tear-warp-layer");
    msg.extend_from_slice(&wl_msg_u32s(6, 0, &ls_args));
    msg.extend_from_slice(&wl_msg_u32s(10, 0, &[300, 100])); // set_size
    msg.extend_from_slice(&wl_msg_u32s(10, 1, &[1 | 4])); // anchor Top|Left
    msg.extend_from_slice(&wl_msg_u32s(9, 6, &[])); // commit
    comp.send_raw(&mut layer_stream, &msg);
    let evs = drain_raw_events(&mut layer_stream);
    let cfg_serial = evs.iter().find_map(|(id, op, p)| {
        (*id == 10 && *op == 0 && p.len() >= 4).then(|| kylver_tear_support::wire::decode_u32(p))
    })?;
    let lw = 300_i32;
    let lh = 100_i32;
    let stride = lw * 4;
    let fd = memfd_create(c"tear-warp-layer-shm", MemfdFlags::CLOEXEC).ok()?;
    let mut file = std::fs::File::from(fd);
    file.write_all(&vec![0x77_u8; (stride * lh) as usize])
        .ok()?;
    let pool_msg = wl_msg_u32s(4, 0, &[11, (stride * lh) as u32]);
    comp.send_raw_with_fd(&mut layer_stream, &pool_msg, file.as_fd());
    let mut map_msg = Vec::new();
    map_msg.extend_from_slice(&wl_msg_u32s(10, 6, &[cfg_serial])); // ack_configure
    map_msg.extend_from_slice(&wl_msg_u32s(
        11,
        0,
        &[12, 0, lw as u32, lh as u32, stride as u32, 0],
    )); // create_buffer
    map_msg.extend_from_slice(&wl_msg_u32s(9, 1, &[12, 0, 0])); // attach
    map_msg.extend_from_slice(&wl_msg_u32s(9, 6, &[])); // commit
    comp.send_raw(&mut layer_stream, &map_msg);
    let _ = drain_raw_events(&mut layer_stream);

    comp.state.apply_pointer_motion((20.0, 20.0).into(), 80);
    comp.dispatch();
    let layer_evs = drain_raw_events(&mut layer_stream);
    let layer_enter_serial = layer_evs.iter().find_map(|(id, op, p)| {
        (*id == 8 && *op == 0 && p.len() >= 4).then(|| kylver_tear_support::wire::decode_u32(p))
    })?;
    comp.send_raw(
        &mut layer_stream,
        &wl_msg_u32s(
            7,
            1,
            &[9, 8, fixed_arg(210.0), fixed_arg(60.0), layer_enter_serial],
        ),
    );
    if !point_close(comp.state.pointer_location, (210.0, 60.0), 0.2) {
        return Some(Failure::assert(
            "layer-warp-failed",
            format!(
                "expected layer warp to (210, 60), got {:?}",
                comp.state.pointer_location
            ),
        ));
    }

    let mut cleanup_msg = Vec::new();
    cleanup_msg.extend_from_slice(&wl_msg_u32s(9, 1, &[0, 0, 0])); // attach(null)
    cleanup_msg.extend_from_slice(&wl_msg_u32s(9, 6, &[])); // commit
    cleanup_msg.extend_from_slice(&wl_msg_u32s(12, 0, &[])); // buffer.destroy
    cleanup_msg.extend_from_slice(&wl_msg_u32s(11, 1, &[])); // pool.destroy
    cleanup_msg.extend_from_slice(&wl_msg_u32s(10, 7, &[])); // layer_surface.destroy
    cleanup_msg.extend_from_slice(&wl_msg_u32s(9, 0, &[])); // surface.destroy
    comp.send_raw(&mut layer_stream, &cleanup_msg);
    popup.destroy();
    win.destroy();
    cli.pump(&mut comp);
    None
}

pub fn probe_multi_monitor_scaled_transformed_and_pose() -> Option<Failure> {
    let mut comp = new_dual_output_comp("tear-warp-probe-monitors").ok()?;
    let mut cli = WarpClient::connect(&mut comp, ClientState::default());
    let (win, win_id) = map_win_with_id(&mut comp, &mut cli, (500, 300), (0, 0, 500, 300)).ok()?;
    comp.state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(1000.0, 100.0, 500.0, 300.0),
    });
    comp.settle_animations();

    let origin = window_root_origin(&comp, win_id);
    enter_at(
        &mut comp,
        &mut [&mut cli],
        (origin.x + 20.0, origin.y + 20.0).into(),
    );
    let serial = cli.data.last_enter_serial?;
    let (cursor_surf, cursor_buf) = cli.set_cursor_surface(&mut comp, serial);
    let out1_id = comp.state.primary_output()?.id;
    let out2_id = comp.state.outputs.iter().find(|o| o.id != out1_id)?.id;

    let before_cursor_outputs = cli.data.entered_output_names(&cursor_surf);
    // Warp across the seam onto DP-2 (2x scale, 90 deg transform -> logical 1280..2560).
    cli.data.warp_default(&win.surface, 360.0, 120.0, serial);
    cli.pump(&mut comp);
    if !point_close(
        comp.state.pointer_location,
        (origin.x + 360.0, origin.y + 120.0),
        0.1,
    ) {
        return Some(Failure::assert(
            "seam-warp-pos",
            format!("got {:?}", comp.state.pointer_location),
        ));
    }
    if comp.state.core.focused_window() != Some(win_id) {
        return Some(Failure::assert(
            "seam-warp-lost-focus",
            format!(
                "expected focused_window={win_id:?}, got {:?}",
                comp.state.core.focused_window()
            ),
        ));
    }
    let after_cursor_outputs = cli.data.entered_output_names(&cursor_surf);
    if after_cursor_outputs.len() != 1 || after_cursor_outputs == before_cursor_outputs {
        return Some(Failure::assert(
            "seam-cursor-output-membership",
            format!(
                "expected cursor surface to transition from {before_cursor_outputs:?} to DP-2, got {after_cursor_outputs:?}"
            ),
        ));
    }

    // Clamp off the right edge of DP-2 (relocate window to DP-2's active workspace first).
    let out2_ws = comp.state.core.output(out2_id)?.active_workspace;
    comp.state.dispatch(Action::RelocateWindowToWorkspace {
        windows: vec![win_id],
        output: Some(out2_id),
        workspace: out2_ws,
        restore_focus: None,
        restore_fullscreen: Box::new([]),
        restore_last_fullscreen_focus: None,
        restore_maximized: Box::new([]),
        restore_last_maximized_focus: None,
    });
    comp.state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(2300.0, 100.0, 500.0, 300.0),
    });
    comp.settle_animations();
    let edge_o = window_root_origin(&comp, win_id);
    enter_at(
        &mut comp,
        &mut [&mut cli],
        (edge_o.x + 40.0, edge_o.y + 40.0).into(),
    );
    let edge_serial = cli.data.last_enter_serial?;
    cli.data
        .warp_default(&win.surface, 420.0, 100.0, edge_serial);
    cli.pump(&mut comp);
    if !point_close(
        comp.state.pointer_location,
        (f64::from(OUT_W * 2 - 1), edge_o.y + 100.0),
        0.1,
    ) {
        return Some(Failure::assert(
            "dp2-edge-clamp",
            format!("got {:?}", comp.state.pointer_location),
        ));
    }

    cursor_buf.destroy();
    cursor_surf.destroy();
    win.destroy();
    cli.pump(&mut comp);

    // Transformed WindowPose (0.5x scale + 0.25 rad rotation) including confined pointer.
    let tmp_plugins = tempfile::TempDir::new().ok()?;
    let plugin_dir = tmp_plugins.path().join("tear_warp_pose");
    std::fs::create_dir_all(&plugin_dir).ok()?;
    std::fs::write(plugin_dir.join("manifest.toml"), POSE_TEST_MANIFEST).ok()?;
    std::fs::write(plugin_dir.join("layout.luau"), POSE_TEST_LUAU).ok()?;
    let display: Display<KylverState> = Display::new().ok()?;
    let mut pose_state = KylverState::new_with_theme_store(
        display.handle(),
        "tear-warp-probe-pose".to_owned(),
        Size::new(OUT_W, OUT_H),
        false,
        Some(tmp_plugins.path()),
        None,
        Some("kylver.tear_warp_pose"),
        ThemeStore::new(SemanticTokens::default()),
    )
    .ok()?;
    pose_state.headless_mode = true;
    pose_state.track_renderer_buffers = true;
    pose_state.monitor_store = kylver_compositor::monitors::MonitorConfigStore::in_memory();
    pose_state.set_input_store(InputConfigStore::load_from_paths(None, None));
    let mut pose_comp = IsolatedCompositor {
        _tmp: tmp_plugins,
        display,
        state: pose_state,
    };
    let mut pcli = WarpClient::connect(&mut pose_comp, ClientState::default());
    let (pwin, pwin_id) =
        map_win_with_id(&mut pose_comp, &mut pcli, (400, 300), (0, 0, 400, 300)).ok()?;
    let mut args = BTreeMap::new();
    args.insert("scale".to_owned(), LayoutValue::Float(0.5));
    args.insert("rotation".to_owned(), LayoutValue::Float(0.25));
    pose_comp.state.dispatch(Action::LayoutCommand {
        command: "set_pose".to_owned(),
        args,
    });
    pose_comp.settle_animations();
    let pose: WindowPose = pose_comp.state.visual_pose(pwin_id)?;
    let (cx, cy) = pose.project_point(200.0, 150.0)?;
    enter_at(
        &mut pose_comp,
        &mut [&mut pcli],
        (f64::from(cx), f64::from(cy)).into(),
    );
    let p_serial = pcli.data.last_enter_serial?;
    pcli.data.reset_step_counters();
    pcli.data.warp_default(&pwin.surface, 80.0, 60.0, p_serial);
    pcli.pump(&mut pose_comp);
    let (ex, ey) = pose.project_point(80.0, 60.0)?;
    if !point_close(
        pose_comp.state.pointer_location,
        (f64::from(ex), f64::from(ey)),
        0.15,
    ) {
        return Some(Failure::assert(
            "transformed-pose-warp-pos",
            format!(
                "expected ({ex:.2}, {ey:.2}), got {:?}",
                pose_comp.state.pointer_location
            ),
        ));
    }
    let (lx, ly) = pcli.data.last_local?;
    if (lx - 80.0).abs() > 0.3 || (ly - 60.0).abs() > 0.3 {
        return Some(Failure::assert(
            "transformed-pose-local",
            format!("expected (80, 60), got ({lx:.2}, {ly:.2})"),
        ));
    }
    // Confined warp on rotated/scaled WindowPose keeps exact projected position and local coords.
    let pqh = pcli.handle();
    let preg = pcli.data.compositor.as_ref()?.create_region(&pqh, ());
    preg.add(40, 40, 200, 180);
    let pconf = pcli.data.constraints.as_ref()?.confine_pointer(
        &pwin.surface,
        pcli.data.pointer.as_ref()?,
        Some(&preg),
        Lifetime::Persistent,
        &pqh,
        (),
    );
    pcli.pump(&mut pose_comp);
    if !pcli.data.confined {
        return Some(Failure::assert(
            "pose-confine-setup",
            "expected confined active on pose",
        ));
    }
    let p_cur_serial = pcli.data.last_enter_serial?;
    pcli.data.reset_step_counters();
    pcli.data
        .warp_default(&pwin.surface, 120.0, 100.0, p_cur_serial);
    pcli.pump(&mut pose_comp);
    let (cex, cey) = pose.project_point(120.0, 100.0)?;
    if !point_close(
        pose_comp.state.pointer_location,
        (f64::from(cex), f64::from(cey)),
        0.15,
    ) {
        return Some(Failure::assert(
            "pose-confined-warp-pos",
            format!(
                "expected ({cex:.2}, {cey:.2}), got {:?}",
                pose_comp.state.pointer_location
            ),
        ));
    }
    pcli.data.reset_step_counters();
    pcli.data
        .warp_default(&pwin.surface, 10.0, 10.0, p_cur_serial);
    pcli.pump(&mut pose_comp);
    if pcli.data.motions != 0 {
        return Some(Failure::assert(
            "pose-confined-oob",
            "confined pose allowed warp outside region",
        ));
    }
    pconf.destroy();
    preg.destroy();
    pwin.destroy();
    pcli.pump(&mut pose_comp);
    None
}

pub fn probe_pointer_constraints() -> Option<Failure> {
    let mut comp = new_dual_output_comp("tear-warp-probe-constraints").ok()?;
    let mut cli = WarpClient::connect(&mut comp, ClientState::default());
    let (win, win_id) = map_win_with_id(&mut comp, &mut cli, (400, 300), (0, 0, 400, 300)).ok()?;
    let sub = cli.create_subsurface(&mut comp, &win.surface, (250, 180), Some((120, 100)));
    comp.state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(100.0, 100.0, 400.0, 300.0),
    });
    comp.settle_animations();

    let origin = window_root_origin(&comp, win_id);
    let start: Point<f64, Logical> = (origin.x + 80.0, origin.y + 80.0).into();
    enter_at(&mut comp, &mut [&mut cli], start);
    let serial = cli.data.last_enter_serial?;
    let qh = cli.handle();

    // 1. Locked pointer silently rejects without breaking lock or emitting motion/rel_motion.
    let lock = cli.data.constraints.as_ref()?.lock_pointer(
        &win.surface,
        cli.data.pointer.as_ref()?,
        None,
        Lifetime::Persistent,
        &qh,
        (),
    );
    cli.pump(&mut comp);
    cli.data.reset_step_counters();
    cli.data.warp_default(&win.surface, 200.0, 150.0, serial);
    cli.pump(&mut comp);
    if !cli.data.locked
        || cli.data.unlocks != 0
        || cli.data.motions != 0
        || cli.data.rel_motions != 0
        || !point_close(comp.state.pointer_location, (start.x, start.y), 0.1)
    {
        return Some(Failure::assert(
            "locked-warp-failed",
            "locked warp violated contract",
        ));
    }
    lock.destroy();
    cli.pump(&mut comp);

    // 2. Confined pointer with region: out-of-region rejected, in-region succeeds without rel_motion.
    let reg = cli.data.compositor.as_ref()?.create_region(&qh, ());
    reg.add(50, 50, 150, 150);
    let confine = cli.data.constraints.as_ref()?.confine_pointer(
        &win.surface,
        cli.data.pointer.as_ref()?,
        Some(&reg),
        Lifetime::Persistent,
        &qh,
        (),
    );
    cli.pump(&mut comp);
    cli.data.reset_step_counters();
    cli.data.warp_default(&win.surface, 260.0, 100.0, serial);
    cli.pump(&mut comp);
    if !cli.data.confined
        || cli.data.unconfines != 0
        || cli.data.motions != 0
        || !point_close(comp.state.pointer_location, (start.x, start.y), 0.1)
    {
        return Some(Failure::assert(
            "confined-oob-accepted",
            "confined out-of-region warp violated contract",
        ));
    }
    cli.data.warp_default(&win.surface, 140.0, 160.0, serial);
    cli.pump(&mut comp);
    if !cli.data.confined
        || cli.data.motions != 1
        || cli.data.rel_motions != 0
        || !point_close(
            comp.state.pointer_location,
            (origin.x + 140.0, origin.y + 160.0),
            0.1,
        )
    {
        return Some(Failure::assert(
            "confined-in-region-failed",
            "confined in-region warp violated contract",
        ));
    }
    confine.destroy();
    reg.destroy();
    cli.pump(&mut comp);

    // 3. Confined pointer near output edge: delivered surface-local coords must match clamped global!
    let out1_id = comp.state.primary_output()?.id;
    let out2_id = comp.state.outputs.iter().find(|o| o.id != out1_id)?.id;
    let out2_ws = comp.state.core.output(out2_id)?.active_workspace;
    comp.state.dispatch(Action::RelocateWindowToWorkspace {
        windows: vec![win_id],
        output: Some(out2_id),
        workspace: out2_ws,
        restore_focus: None,
        restore_fullscreen: Box::new([]),
        restore_last_fullscreen_focus: None,
        restore_maximized: Box::new([]),
        restore_last_maximized_focus: None,
    });
    comp.state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new((OUT_W * 2 - 200) as f32, 100.0, 400.0, 300.0),
    });
    comp.settle_animations();
    let edge_o = window_root_origin(&comp, win_id);
    enter_at(
        &mut comp,
        &mut [&mut cli],
        (edge_o.x + 40.0, edge_o.y + 40.0).into(),
    );
    let edge_serial = cli.data.last_enter_serial?;
    if cli.data.entered_surface != Some(win.surface.id()) {
        return Some(Failure::assert(
            "confined-edge-setup",
            format!(
                "expected win focus at edge, got {:?}",
                cli.data.entered_surface
            ),
        ));
    }
    let edge_confine = cli.data.constraints.as_ref()?.confine_pointer(
        &win.surface,
        cli.data.pointer.as_ref()?,
        None,
        Lifetime::Persistent,
        &qh,
        (),
    );
    cli.pump(&mut comp);
    if !cli.data.confined {
        return Some(Failure::assert(
            "confined-edge-not-active",
            "expected confined active",
        ));
    }
    cli.data.reset_step_counters();
    cli.data
        .warp_default(&win.surface, 320.0, 100.0, edge_serial);
    cli.pump(&mut comp);
    let actual_pos = comp.state.pointer_location;
    let (lx, ly) = cli.data.last_local?;
    let exp_lx = actual_pos.x - edge_o.x;
    let exp_ly = actual_pos.y - edge_o.y;
    if (lx - exp_lx).abs() > 0.25 || (ly - exp_ly).abs() > 0.25 {
        return Some(Failure::assert(
            "confined-edge-clamp-local-mismatch",
            format!(
                "clamped confined warp reported local ({lx:.2}, {ly:.2}) instead of ({exp_lx:.2}, {exp_ly:.2}) for pointer={actual_pos:?} origin={edge_o:?}"
            ),
        ));
    }
    edge_confine.destroy();
    sub.destroy();
    win.destroy();
    cli.pump(&mut comp);
    None
}

pub fn probe_input_owner_gating_and_side_effects() -> Option<Failure> {
    let mut comp = new_dual_output_comp("tear-warp-probe-gates").ok()?;
    let mut cli = WarpClient::connect(&mut comp, ClientState::default());
    let mut locker = LockerClient::connect(&mut comp);
    let mut portal_ic = PortalIcClient::connect(&mut comp);
    let (win, win_id) = map_win_with_id(&mut comp, &mut cli, WIN_A_BUF, WIN_A_GEO).ok()?;
    let sub = cli.create_subsurface(&mut comp, &win.surface, SUB_A_OFF, Some(SUB_A_SZ));
    let (sib, sib_id) = map_win_with_id(&mut comp, &mut cli, (240, 180), (0, 0, 240, 180)).ok()?;
    comp.state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(100.0, 100.0, 400.0, 300.0),
    });
    comp.state.dispatch(Action::SetFloatingRect {
        id: sib_id,
        rect: Rect::new(600.0, 100.0, 240.0, 180.0),
    });
    comp.state.dispatch(Action::FocusWindow { id: win_id });
    comp.settle_animations();

    let origin = window_root_origin(&comp, win_id);
    let start: Point<f64, Logical> = (origin.x + 25.0, origin.y + 25.0).into();
    enter_at(&mut comp, &mut [&mut cli], start);
    let serial = cli.data.last_enter_serial?;
    let qh = cli.handle();

    // ShortcutInhibited allows warping.
    let inh = cli.data.inhibit_mgr.as_ref()?.inhibit_shortcuts(
        &win.surface,
        cli.data.seat.as_ref()?,
        &qh,
        (),
    );
    cli.pump(&mut comp);
    if !cli.data.inhibited {
        return Some(Failure::assert(
            "shortcut-inhibit-owner",
            "expected shortcut inhibitor active",
        ));
    }
    cli.data.warp_default(&win.surface, 200.0, 160.0, serial);
    cli.pump(&mut comp);
    if !point_close(
        comp.state.pointer_location,
        (origin.x + 200.0, origin.y + 160.0),
        0.1,
    ) {
        return Some(Failure::assert(
            "shortcut-inhibited-warp-rejected",
            "warp rejected",
        ));
    }
    inh.destroy();
    cli.pump(&mut comp);

    // Side effect check: idle tracker stays idle AND warp enter serial does NOT mint recent_input_serials.
    let idle_notif = cli.data.idle_notifier.as_ref()?.get_idle_notification(
        10,
        cli.data.seat.as_ref()?,
        &qh,
        (),
    );
    cli.pump(&mut comp);
    let _ = comp
        .state
        .idle_tracker
        .poll(Instant::now() + Duration::from_secs(2));
    cli.pump(&mut comp);
    cli.data.warp_default(&sub.surface, 20.0, 20.0, serial);
    cli.pump(&mut comp);
    let warp_sub_serial = cli.data.last_enter_serial?;
    if !cli.data.idle_idled || cli.data.idle_resumes != 0 {
        return Some(Failure::assert(
            "warp-resumed-idle",
            "warp woke idle tracker",
        ));
    }
    let tok = cli.data.activation.as_ref()?.get_activation_token(&qh, ());
    tok.set_serial(warp_sub_serial, cli.data.seat.as_ref()?);
    tok.set_surface(&win.surface);
    tok.commit();
    cli.pump(&mut comp);
    let token_str = cli.data.last_activation_token.take()?;
    cli.data
        .activation
        .as_ref()?
        .activate(token_str, &sib.surface);
    cli.pump(&mut comp);
    if comp.state.core.focused_window() == Some(sib_id) {
        return Some(Failure::assert(
            "warp-minted-input-serial",
            "xdg_activation_v1 accepted warp motion_serial as a valid recent input serial",
        ));
    }
    tok.destroy();
    idle_notif.destroy();

    // Overview, compositor grab, real DnD grab, PortalInputCapture, and SessionLock all reject.
    let cur = comp.state.pointer_location;
    comp.state.dispatch(Action::ToggleOverview);
    cli.data
        .warp_default(&win.surface, 280.0, 180.0, warp_sub_serial);
    cli.pump(&mut comp);
    if !point_close(comp.state.pointer_location, (cur.x, cur.y), 0.1) {
        return Some(Failure::assert(
            "overview-warp-allowed",
            "overview allowed warp",
        ));
    }
    comp.state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });

    comp.state.dispatch(Action::BeginMove {
        window: win_id,
        pointer: (cur.x as f32, cur.y as f32),
    });
    cli.data
        .warp_default(&win.surface, 280.0, 180.0, warp_sub_serial);
    cli.pump(&mut comp);
    if !point_close(comp.state.pointer_location, (cur.x, cur.y), 0.1) {
        return Some(Failure::assert(
            "grab-warp-allowed",
            "compositor grab allowed warp",
        ));
    }
    comp.state.dispatch(Action::CancelGrab);

    // Real DnD grab via start_drag.
    enter_at(&mut comp, &mut [&mut cli], start);
    let pre_dnd_serial = cli.data.last_enter_serial?;
    comp.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 70);
    cli.pump(&mut comp);
    let btn_serial = cli.data.last_button_serial?;
    let src = cli.start_dummy_drag(&mut comp, &win.surface, btn_serial);
    let dnd_pos = comp.state.pointer_location;
    cli.data
        .warp_default(&win.surface, 280.0, 180.0, pre_dnd_serial);
    cli.pump(&mut comp);
    if !comp.state.dnd_active
        || !point_close(comp.state.pointer_location, (dnd_pos.x, dnd_pos.y), 0.1)
    {
        return Some(Failure::assert(
            "dnd-warp-allowed",
            "DnD grab allowed warp or broke drag",
        ));
    }
    comp.state.cancel_dnd(Serial::from(999), 80);
    src.destroy();
    cli.pump(&mut comp);

    // Real PortalInputCapture.
    portal_ic.enable_top_barrier(&mut comp);
    comp.state.pointer_location = (400.0, 5.0).into();
    let _ = comp.state.apply_relative_pointer_motion(
        (0.0, -10.0).into(),
        (0.0, -10.0).into(),
        90,
        90_000,
    );
    let ic_pos = comp.state.pointer_location;
    if !comp.state.is_input_capture_active() {
        return Some(Failure::assert(
            "ic-setup",
            "expected PortalInputCapture active",
        ));
    }
    cli.data
        .warp_default(&win.surface, 280.0, 180.0, pre_dnd_serial);
    cli.pump(&mut comp);
    if !point_close(comp.state.pointer_location, (ic_pos.x, ic_pos.y), 0.1) {
        return Some(Failure::assert(
            "ic-warp-allowed",
            "PortalInputCapture allowed warp",
        ));
    }
    portal_ic.release_and_destroy(&mut comp);

    // Real ext-session-lock-v1.
    let _ = locker.lock(&mut comp);
    let lock_pos = comp.state.pointer_location;
    cli.data
        .warp_default(&win.surface, 280.0, 180.0, pre_dnd_serial);
    cli.pump(&mut comp);
    if !point_close(comp.state.pointer_location, (lock_pos.x, lock_pos.y), 0.1) {
        return Some(Failure::assert(
            "lock-warp-allowed",
            "ext-session-lock allowed warp",
        ));
    }
    locker.unlock(&mut comp);

    sub.destroy();
    sib.destroy();
    win.destroy();
    cli.pump(&mut comp);
    None
}

pub fn probe_disconnect_cleanup_and_rapid_warps() -> Option<Failure> {
    let mut comp = new_dual_output_comp("tear-warp-probe-disconnect").ok()?;
    let mut cli = WarpClient::connect(&mut comp, ClientState::default());
    let mut sandbox =
        WarpClient::connect_sandboxed(&mut comp, &mut cli, "org.tear.WarpRapidSandbox");
    let (win, win_id) = map_win_with_id(&mut comp, &mut cli, WIN_A_BUF, WIN_A_GEO).ok()?;
    let sub = cli.create_subsurface(&mut comp, &win.surface, SUB_A_OFF, Some(SUB_A_SZ));
    let (s_win, s_win_id) =
        map_win_with_id(&mut comp, &mut sandbox, (300, 200), (0, 0, 300, 200)).ok()?;
    comp.state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(100.0, 100.0, 400.0, 300.0),
    });
    comp.state.dispatch(Action::SetFloatingRect {
        id: s_win_id,
        rect: Rect::new(620.0, 100.0, 300.0, 200.0),
    });
    comp.settle_animations();

    // Rapid alternating root <-> subsurface warps keeping enter/leave strictly paired.
    let origin = window_root_origin(&comp, win_id);
    enter_at(
        &mut comp,
        &mut [&mut cli, &mut sandbox],
        (origin.x + 20.0, origin.y + 20.0).into(),
    );
    for i in 0..10 {
        let serial = cli.data.last_enter_serial?;
        cli.data.reset_step_counters();
        if i % 2 == 0 {
            cli.data
                .warp_default(&sub.surface, 15.0 + f64::from(i), 20.0, serial);
        } else {
            cli.data
                .warp_default(&win.surface, 260.0 + f64::from(i), 180.0, serial);
        }
        pump_clients(&mut comp, &mut [&mut cli, &mut sandbox]);
        if let Some(v) = &cli.data.enter_leave_violation {
            return Some(Failure::assert("rapid-warp-pairing", v.clone()));
        }
        let expected_id = if i % 2 == 0 {
            sub.surface.id()
        } else {
            win.surface.id()
        };
        if cli.data.entered_surface.as_ref() != Some(&expected_id) {
            return Some(Failure::assert(
                "rapid-warp-focus-mismatch",
                format!(
                    "iter {i}: expected {expected_id:?}, got {:?}",
                    cli.data.entered_surface
                ),
            ));
        }
    }

    // Focus sandboxed client, queue warp, disconnect abruptly, verify cli recovers cleanly.
    let s_origin = window_root_origin(&comp, s_win_id);
    enter_at(
        &mut comp,
        &mut [&mut cli, &mut sandbox],
        (s_origin.x + 20.0, s_origin.y + 20.0).into(),
    );
    let s_serial = sandbox.data.last_enter_serial?;
    sandbox
        .data
        .warp_default(&s_win.surface, 150.0, 100.0, s_serial);
    drop(s_win);
    drop(sandbox);
    comp.dispatch();
    cli.pump(&mut comp);

    enter_at(
        &mut comp,
        &mut [&mut cli],
        (origin.x + 20.0, origin.y + 20.0).into(),
    );
    let recovery_serial = cli.data.last_enter_serial?;
    cli.data
        .warp_default(&win.surface, 250.0, 150.0, recovery_serial);
    cli.pump(&mut comp);
    if !point_close(
        comp.state.pointer_location,
        (origin.x + 250.0, origin.y + 150.0),
        0.1,
    ) {
        return Some(Failure::assert(
            "post-disconnect-warp-failed",
            format!("got {:?}", comp.state.pointer_location),
        ));
    }

    sub.destroy();
    win.destroy();
    cli.pump(&mut comp);
    let _ = OUT_H;
    None
}

fn new_pose_comp(name: &str) -> Option<IsolatedCompositor> {
    let tmp_plugins = tempfile::TempDir::new().ok()?;
    let plugin_dir = tmp_plugins.path().join("tear_warp_pose");
    std::fs::create_dir_all(&plugin_dir).ok()?;
    std::fs::write(plugin_dir.join("manifest.toml"), POSE_TEST_MANIFEST).ok()?;
    std::fs::write(plugin_dir.join("layout.luau"), POSE_TEST_LUAU).ok()?;
    let display: Display<KylverState> = Display::new().ok()?;
    let mut pose_state = KylverState::new_with_theme_store(
        display.handle(),
        name.to_owned(),
        Size::new(OUT_W, OUT_H),
        false,
        Some(tmp_plugins.path()),
        None,
        Some("kylver.tear_warp_pose"),
        ThemeStore::new(SemanticTokens::default()),
    )
    .ok()?;
    pose_state.headless_mode = true;
    pose_state.track_renderer_buffers = true;
    pose_state.monitor_store = kylver_compositor::monitors::MonitorConfigStore::in_memory();
    pose_state.set_input_store(InputConfigStore::load_from_paths(None, None));
    Some(IsolatedCompositor {
        _tmp: tmp_plugins,
        display,
        state: pose_state,
    })
}

pub fn probe_pose_corner_precision_f64() -> Option<Failure> {
    let mut comp = new_pose_comp("tear-warp-probe-f64-corner")?;
    let mut cli = WarpClient::connect(&mut comp, ClientState::default());
    let (win, win_id) = map_win_with_id(&mut comp, &mut cli, (400, 300), (0, 0, 400, 300)).ok()?;

    for (scale, rotation) in [(0.5_f64, 0.25_f64), (0.7, -0.35)] {
        let mut args = BTreeMap::new();
        args.insert("scale".to_owned(), LayoutValue::Float(scale));
        args.insert("rotation".to_owned(), LayoutValue::Float(rotation));
        comp.state.dispatch(Action::LayoutCommand {
            command: "set_pose".to_owned(),
            args,
        });
        comp.settle_animations();
        let pose: WindowPose = comp.state.visual_pose(win_id)?;
        let (cx, cy) = pose.project_point_with_offset_f64((0.0, 0.0), (200.0, 150.0))?;
        enter_at(&mut comp, &mut [&mut cli], (cx, cy).into());
        let serial = cli.data.last_enter_serial?;
        let eps = 1.0 / 256.0;
        for (lx, ly) in [
            (0.0, 0.0),
            (400.0 - eps, 0.0),
            (0.0, 300.0 - eps),
            (400.0 - eps, 300.0 - eps),
        ] {
            cli.data.reset_step_counters();
            cli.data.warp_default(&win.surface, lx, ly, serial);
            cli.pump(&mut comp);
            let (ex, ey) = pose.project_point_with_offset_f64((0.0, 0.0), (lx, ly))?;
            if cli.data.motions != 1 || !point_close(comp.state.pointer_location, (ex, ey), 0.05) {
                win.destroy();
                cli.pump(&mut comp);
                return Some(Failure::assert(
                    "pose-f64-corner-precision",
                    format!(
                        "scale={scale} rot={rotation} corner=({lx}, {ly}): motions={} got={:?} want=({ex:.6}, {ey:.6})",
                        cli.data.motions, comp.state.pointer_location
                    ),
                ));
            }
        }
    }
    win.destroy();
    cli.pump(&mut comp);
    None
}

pub fn probe_confined_floating_ssd_insets() -> Option<Failure> {
    for with_region in [false, true] {
        let mut comp = new_dual_output_comp(if with_region {
            "tear-warp-ssd-confine-reg"
        } else {
            "tear-warp-ssd-confine-full"
        })
        .ok()?;
        let mut cli = WarpClient::connect(&mut comp, ClientState::default());
        let (win, win_id) =
            map_win_with_id(&mut comp, &mut cli, (400, 300), (0, 0, 400, 300)).ok()?;
        comp.state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(160.0, 140.0, 400.0, 300.0),
        });
        comp.settle_animations();
        let origin = window_root_origin(&comp, win_id);
        enter_at(
            &mut comp,
            &mut [&mut cli],
            (origin.x + 25.0, origin.y + 25.0).into(),
        );
        let serial = cli.data.last_enter_serial?;
        let qh = cli.handle();
        let reg = with_region.then(|| {
            let r = cli
                .data
                .compositor
                .as_ref()
                .expect("compositor")
                .create_region(&qh, ());
            r.add(0, 0, 200, 180);
            r
        });
        let confine = cli.data.constraints.as_ref()?.confine_pointer(
            &win.surface,
            cli.data.pointer.as_ref()?,
            reg.as_ref(),
            Lifetime::Persistent,
            &qh,
            (),
        );
        cli.pump(&mut comp);
        if !cli.data.confined {
            if let Some(r) = reg {
                r.destroy();
            }
            confine.destroy();
            win.destroy();
            cli.pump(&mut comp);
            return Some(Failure::assert(
                "ssd-confine-setup",
                "confine did not activate",
            ));
        }

        cli.data.reset_step_counters();
        cli.data.warp_default(&win.surface, 30.0, 25.0, serial);
        cli.pump(&mut comp);
        let warp_local = cli.data.last_local;
        cli.data.reset_step_counters();
        let _ = comp.state.apply_relative_pointer_motion(
            (2.0, -1.0).into(),
            (2.0, -1.0).into(),
            20,
            20_000,
        );
        cli.pump(&mut comp);
        let rel_local = cli.data.last_local;
        let bad = warp_local
            .is_none_or(|(wx, wy)| (wx - 30.0).abs() > 0.25 || (wy - 25.0).abs() > 0.25)
            || rel_local
                .is_none_or(|(rx, ry)| (rx - 32.0).abs() > 0.25 || (ry - 24.0).abs() > 0.25);
        confine.destroy();
        if let Some(r) = reg {
            r.destroy();
        }
        win.destroy();
        cli.pump(&mut comp);
        if bad {
            return Some(Failure::assert(
                "confined-ssd-no-inset-jump",
                format!(
                    "with_region={with_region}: warp_local={warp_local:?} rel_local={rel_local:?} (want (30,25) -> (32,24))"
                ),
            ));
        }
    }
    None
}

pub fn probe_input_region_rounding_and_null_buffer_root() -> Option<Failure> {
    let mut comp = new_dual_output_comp("tear-warp-region-round-null").ok()?;
    let mut cli = WarpClient::connect(&mut comp, ClientState::default());
    let (win, win_id) = map_win_with_id(&mut comp, &mut cli, (400, 300), (0, 0, 400, 300)).ok()?;
    let sub = cli.create_subsurface(&mut comp, &win.surface, (30, 30), Some((120, 100)));
    comp.state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(100.0, 100.0, 400.0, 300.0),
    });
    comp.settle_animations();

    let origin = window_root_origin(&comp, win_id);
    let start: Point<f64, Logical> = (origin.x + 5.0, origin.y + 5.0).into();
    enter_at(&mut comp, &mut [&mut cli], start);
    let serial = cli.data.last_enter_serial?;
    let qh = cli.handle();

    // #917 L1: input region uses to_i32_round(), so 9.6 rejects (rounds to 10) while 9.4 accepts (rounds to 9).
    let region = cli.data.compositor.as_ref()?.create_region(&qh, ());
    region.add(0, 0, 10, 10);
    win.surface.set_input_region(Some(&region));
    win.surface.commit();
    cli.pump(&mut comp);
    let before = comp.state.pointer_location;
    cli.data.warp_default(&win.surface, 9.6, 5.0, serial);
    cli.data.warp_default(&win.surface, 5.0, 9.6, serial);
    cli.pump(&mut comp);
    if !point_close(comp.state.pointer_location, (before.x, before.y), 0.05) {
        region.destroy();
        sub.destroy();
        win.destroy();
        return Some(Failure::assert(
            "input-region-rounds-9-6-out",
            format!(
                "9.6 unexpectedly accepted: {:?}",
                comp.state.pointer_location
            ),
        ));
    }
    cli.data.warp_default(&win.surface, 9.4, 5.0, serial);
    cli.pump(&mut comp);
    if !point_close(
        comp.state.pointer_location,
        (origin.x + 9.4, origin.y + 5.0),
        0.05,
    ) {
        region.destroy();
        sub.destroy();
        win.destroy();
        return Some(Failure::assert(
            "input-region-rounds-9-4-in",
            format!(
                "9.4 unexpectedly rejected: {:?}",
                comp.state.pointer_location
            ),
        ));
    }
    win.surface.set_input_region(None);
    region.destroy();

    // #917 L2: confined warp rejects CSD shadow margin outside xdg window geometry.
    win.xdg_surface.set_window_geometry(20, 20, 360, 260);
    win.surface.commit();
    cli.pump(&mut comp);
    let geo_origin = window_root_origin(&comp, win_id);
    enter_at(
        &mut comp,
        &mut [&mut cli],
        (geo_origin.x + 200.0, geo_origin.y + 200.0).into(),
    );
    let geo_serial = cli.data.last_enter_serial?;
    let confine = cli.data.constraints.as_ref()?.confine_pointer(
        &win.surface,
        cli.data.pointer.as_ref()?,
        None,
        Lifetime::Persistent,
        &qh,
        (),
    );
    cli.pump(&mut comp);
    if !cli.data.confined {
        confine.destroy();
        sub.destroy();
        win.destroy();
        return Some(Failure::assert(
            "csd-confine-setup",
            "confine_pointer did not activate on root win.surface",
        ));
    }
    let before_shadow = comp.state.pointer_location;
    cli.data.warp_default(&win.surface, 5.0, 5.0, geo_serial);
    cli.data
        .warp_default(&win.surface, 390.0, 290.0, geo_serial);
    cli.pump(&mut comp);
    if !point_close(
        comp.state.pointer_location,
        (before_shadow.x, before_shadow.y),
        0.05,
    ) {
        confine.destroy();
        sub.destroy();
        win.destroy();
        return Some(Failure::assert(
            "confined-csd-shadow-margin-rejected",
            format!(
                "confined warp entered CSD shadow margin: {:?}",
                comp.state.pointer_location
            ),
        ));
    }
    cli.data.warp_default(&win.surface, 20.0, 20.0, geo_serial);
    cli.pump(&mut comp);
    if !point_close(
        comp.state.pointer_location,
        (geo_origin.x + 20.0, geo_origin.y + 20.0),
        0.05,
    ) {
        confine.destroy();
        sub.destroy();
        win.destroy();
        return Some(Failure::assert(
            "confined-csd-geo-min-accepted",
            format!(
                "confined warp rejected min geometry corner: {:?}",
                comp.state.pointer_location
            ),
        ));
    }
    cli.data
        .warp_default(&win.surface, 379.0, 279.0, geo_serial);
    cli.pump(&mut comp);
    if !point_close(
        comp.state.pointer_location,
        (geo_origin.x + 379.0, geo_origin.y + 279.0),
        0.05,
    ) {
        confine.destroy();
        sub.destroy();
        win.destroy();
        return Some(Failure::assert(
            "confined-csd-geo-max-accepted",
            format!(
                "confined warp rejected max geometry corner: {:?}",
                comp.state.pointer_location
            ),
        ));
    }
    confine.destroy();
    cli.pump(&mut comp);

    // #917 L2: unmapped null-buffer root rejects warps on both root and child subsurface before focus refresh.
    let before_null = comp.state.pointer_location;
    win.surface.attach(None, 0, 0);
    win.surface.commit();
    cli.data
        .warp_default(&win.surface, 100.0, 100.0, geo_serial);
    cli.data.warp_default(&sub.surface, 10.0, 10.0, geo_serial);
    cli.pump(&mut comp);
    if !point_close(
        comp.state.pointer_location,
        (before_null.x, before_null.y),
        0.05,
    ) {
        sub.destroy();
        win.destroy();
        return Some(Failure::assert(
            "null-buffer-root-warp-rejected",
            format!(
                "null-buffer root accepted warp: {:?}",
                comp.state.pointer_location
            ),
        ));
    }
    sub.destroy();
    win.destroy();
    cli.pump(&mut comp);
    None
}
