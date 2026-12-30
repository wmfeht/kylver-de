// SPDX-License-Identifier: MIT

use super::*;
use crate::state::surface_outputs::{
    MAX_PREFERRED_SCALE_120, effective_window_preferred_scale_120,
};
use crate::state::tests::pointer_focus::wayland::{
    TestClient, TestWindow, ack_configure, dispatch_event, pong,
};
use kylver_core::LayoutValue;
use std::collections::BTreeMap;
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_registry, wl_shm::WlShm,
    wl_shm_pool::WlShmPool, wl_surface::WlSurface,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel, xdg_wm_base::XdgWmBase,
};

const SCALE_LAYOUT_MANIFEST: &str = r#"
id = "kylver.test_scale"
name = "Test Scale"
version = "0.1.0"
kind = "layout"
entry = "layout.luau"
focus_policy = "click"
"#;

const SCALE_LAYOUT_LUAU: &str = r#"--!strict
-- SPDX-License-Identifier: MIT
local TestScale = {}
TestScale.commands = { set_scale = true }

function TestScale.init_workspace(_ctx)
	return { scale = 1.0 }
end

function TestScale.on_command(state, command, args, _ctx)
	if command ~= "set_scale" then
		return state, { handled = false }
	end
	if type(args.scale) == "number" then state.scale = args.scale end
	return state, { handled = true }
end

function TestScale.compute(ctx, state)
	local s = state or TestScale.init_workspace(ctx)
	local poses = {}
	for _, win in ipairs(ctx.windows) do
		poses[win.id] = {
			rect = { x = 100, y = 100, width = 400, height = 300 },
			scale = s.scale,
			anchor = { x = 0.5, y = 0.5 },
			rotation = 0.0,
			z_index = 10,
			opacity = 1.0,
			decorations = "none",
		}
	end
	return poses
end

return TestScale
"#;

#[derive(Default)]
struct ScaleClientData {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    frac_mgr: Option<WpFractionalScaleManagerV1>,
    scales: Vec<u32>,
    buffer_scales: Vec<i32>,
}

dispatch_event!(
    ScaleClientData,
    wl_registry::WlRegistry,
    |data, reg, ev, qh| {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => data.compositor = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_shm" => data.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "xdg_wm_base" => data.wm_base = Some(reg.bind(name, version.min(3), qh, ())),
            "wp_fractional_scale_manager_v1" => {
                data.frac_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
);

dispatch_event!(ScaleClientData, WlSurface, |data, _surf, ev, _qh| {
    if let wayland_client::protocol::wl_surface::Event::PreferredBufferScale { factor } = ev {
        data.buffer_scales.push(factor);
    }
});
dispatch_event!(ScaleClientData, XdgSurface, |_data, surf, ev, _qh| {
    ack_configure(surf, ev);
});
dispatch_event!(ScaleClientData, XdgWmBase, |_data, wm, ev, _qh| {
    pong(wm, ev);
});
dispatch_event!(
    ScaleClientData,
    WpFractionalScaleV1,
    |data, _fs, ev, _qh| {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = ev {
            data.scales.push(scale);
        }
    }
);
delegate_noop!(ScaleClientData: ignore WlCompositor);
delegate_noop!(ScaleClientData: ignore WlShm);
delegate_noop!(ScaleClientData: ignore WlShmPool);
delegate_noop!(ScaleClientData: ignore WlBuffer);
delegate_noop!(ScaleClientData: ignore XdgToplevel);
delegate_noop!(ScaleClientData: ignore WpFractionalScaleManagerV1);

fn map_scaled_window(
    client: &mut TestClient<ScaleClientData>,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> (
    TestWindow,
    WpFractionalScaleV1,
    WlShmPool,
    WlBuffer,
    WindowId,
) {
    client.pump(display, state, 4);
    let qh = client.handle();
    let comp = client.data.compositor.as_ref().expect("wl_compositor");
    let wm = client.data.wm_base.as_ref().expect("xdg_wm_base");
    let mgr = client.data.frac_mgr.as_ref().expect("fractional_scale_mgr");
    let win = TestWindow::new(comp, wm, &qh);
    let frac = mgr.get_fractional_scale(&win.surface, &qh, ());
    win.surface.commit();
    client.pump(display, state, 4);

    let file = std::fs::File::from(
        rustix::fs::memfd_create(c"kylver-scale-test", rustix::fs::MemfdFlags::CLOEXEC)
            .expect("memfd"),
    );
    let len = 64 * 64 * 4;
    file.set_len(len as u64).expect("set_len");
    let shm = client.data.shm.as_ref().expect("wl_shm");
    let pool = shm.create_pool(std::os::fd::AsFd::as_fd(&file), len, &qh, ());
    let buf = pool.create_buffer(
        0,
        64,
        64,
        64 * 4,
        wayland_client::protocol::wl_shm::Format::Argb8888,
        &qh,
        (),
    );
    win.attach(&buf);
    client.pump(display, state, 4);

    let win_id = state.core.focused_window().expect("mapped window id");
    (win, frac, pool, buf, win_id)
}

fn step_ticks_until_settled(
    client: &mut TestClient<ScaleClientData>,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) {
    for _ in 0..180 {
        let now = state.last_tick + Duration::from_millis(16);
        let animating = state.tick_animations_at(now);
        client.pump(display, state, 1);
        if !animating {
            return;
        }
    }
    panic!("window pose spring never settled");
}

fn scale_layout_state() -> (tempfile::TempDir, Display<KylverState>, KylverState) {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let plugin_dir = dir.path().join("test_scale");
    std::fs::create_dir_all(&plugin_dir).expect("mkdir");
    std::fs::write(plugin_dir.join("manifest.toml"), SCALE_LAYOUT_MANIFEST).expect("manifest");
    std::fs::write(plugin_dir.join("layout.luau"), SCALE_LAYOUT_LUAU).expect("luau");
    let display = Display::new().expect("create Wayland display");
    let state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-frac-pose-scale".to_owned(),
        Size::new(1280, 720),
        true,
        Some(dir.path()),
        None,
        Some("kylver.test_scale"),
        ThemeStore::load_from_paths(None, None),
    )
    .expect("init scale layout state");
    assert_eq!(state.core.active_layout_id(), "kylver.test_scale");
    (dir, display, state)
}

fn set_layout_scale(state: &mut KylverState, scale: f64) {
    let mut args = BTreeMap::new();
    let _ = args.insert("scale".to_owned(), LayoutValue::Float(scale));
    state.dispatch(Action::LayoutCommand {
        command: "set_scale".to_owned(),
        args,
    });
}

fn set_primary_output_scale_120(state: &mut KylverState, scale_120: u32) {
    let out_id = state.primary_output().expect("primary output").id;
    let out = state.outputs.get_mut(out_id).expect("primary output mut");
    out.info.scale_120 = scale_120;
    state.sync_all_window_output_memberships();
}

#[test]
fn effective_window_preferred_scale_120_clamps_zoom_and_never_drops_below_output_scale() {
    assert_eq!(effective_window_preferred_scale_120(120, 0.35), 120);
    assert_eq!(effective_window_preferred_scale_120(180, 0.5), 180);
    assert_eq!(effective_window_preferred_scale_120(120, 1.0), 120);
    assert_eq!(effective_window_preferred_scale_120(120, 1.0005), 120);
    assert_eq!(effective_window_preferred_scale_120(120, 1.5), 180);
    assert_eq!(effective_window_preferred_scale_120(180, 1.5), 270);
    assert_eq!(
        effective_window_preferred_scale_120(240, 3.0),
        MAX_PREFERRED_SCALE_120
    );
    assert_eq!(effective_window_preferred_scale_120(180, f32::NAN), 180);
    assert_eq!(
        effective_window_preferred_scale_120(180, f32::INFINITY),
        180
    );
    assert_eq!(effective_window_preferred_scale_120(180, -2.0), 180);
}

fn assert_no_scale_event_during_grab(
    client: &mut TestClient<ScaleClientData>,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    win_id: WindowId,
) {
    set_layout_scale(state, 1.5);
    state.dispatch(Action::BeginMove {
        window: win_id,
        pointer: (100.0, 100.0),
    });
    for _ in 0..5 {
        let now = state.last_tick + Duration::from_millis(16);
        let _ = state.tick_animations_at(now);
        client.pump(display, state, 1);
    }
    assert!(
        client.data.scales.is_empty(),
        "must not emit fractional scale during active grab: {:?}",
        client.data.scales
    );
    state.dispatch(Action::EndGrab);
    step_ticks_until_settled(client, display, state);
    assert_eq!(client.data.scales.last().copied(), Some(180));
    client.data.scales.clear();
}

#[test]
fn fractional_scale_boosts_only_on_settle_and_never_mid_animation_or_below_output_scale() {
    let (_dir, mut display, mut state) = scale_layout_state();
    let mut client = TestClient::new(&display, ScaleClientData::default());
    let (win, frac, _pool, _buf, win_id) = map_scaled_window(&mut client, &mut display, &mut state);

    step_ticks_until_settled(&mut client, &mut display, &mut state);
    assert_eq!(client.data.scales.last().copied(), Some(120));
    client.data.scales.clear();
    client.data.buffer_scales.clear();

    set_layout_scale(&mut state, 2.0);
    let first_now = state.last_tick + Duration::from_millis(16);
    assert!(state.tick_animations_at(first_now));
    client.pump(&mut display, &mut state, 2);
    assert!(
        client.data.scales.is_empty(),
        "must not emit fractional scale mid-animation: {:?}",
        client.data.scales
    );
    step_ticks_until_settled(&mut client, &mut display, &mut state);
    assert_eq!(client.data.scales, vec![240]);
    assert_eq!(client.data.buffer_scales, vec![2]);
    client.data.scales.clear();

    assert_no_scale_event_during_grab(&mut client, &mut display, &mut state, win_id);

    set_layout_scale(&mut state, 0.35);
    step_ticks_until_settled(&mut client, &mut display, &mut state);
    assert_eq!(client.data.scales.last().copied(), Some(120));
    client.data.scales.clear();

    set_primary_output_scale_120(&mut state, 240);
    client.pump(&mut display, &mut state, 2);
    assert_eq!(client.data.scales.last().copied(), Some(240));
    client.data.scales.clear();

    set_layout_scale(&mut state, 3.0);
    step_ticks_until_settled(&mut client, &mut display, &mut state);
    assert_eq!(
        client.data.scales.last().copied(),
        Some(MAX_PREFERRED_SCALE_120)
    );
    client.data.scales.clear();

    set_layout_scale(&mut state, 1.0);
    let mid_now = state.last_tick + Duration::from_millis(16);
    assert!(state.tick_animations_at(mid_now));
    state.sync_window_output_membership(win_id);
    client.pump(&mut display, &mut state, 2);
    assert!(
        client.data.scales.is_empty(),
        "mid-animation membership sync must not drop preferred_scale early: {:?}",
        client.data.scales
    );
    step_ticks_until_settled(&mut client, &mut display, &mut state);
    assert_eq!(client.data.scales.last().copied(), Some(240));

    frac.destroy();
    win.destroy();
    client.pump(&mut display, &mut state, 2);
}

#[test]
fn fractional_scale_drops_on_output_downscale_settled_and_mid_animation() {
    let (_dir, mut display, mut state) = scale_layout_state();
    let mut client = TestClient::new(&display, ScaleClientData::default());
    let (win, frac, _pool, _buf, win_id) = map_scaled_window(&mut client, &mut display, &mut state);

    step_ticks_until_settled(&mut client, &mut display, &mut state);
    assert_eq!(client.data.scales.last().copied(), Some(120));

    set_primary_output_scale_120(&mut state, 240);
    client.pump(&mut display, &mut state, 2);
    assert_eq!(client.data.scales.last().copied(), Some(240));
    client.data.scales.clear();

    set_primary_output_scale_120(&mut state, 120);
    client.pump(&mut display, &mut state, 2);
    assert_eq!(
        client.data.scales.last().copied(),
        Some(120),
        "settled downscale must drop preferred_scale immediately"
    );
    client.data.scales.clear();

    set_primary_output_scale_120(&mut state, 240);
    client.pump(&mut display, &mut state, 2);
    assert_eq!(client.data.scales.last().copied(), Some(240));
    client.data.scales.clear();

    set_layout_scale(&mut state, 1.5);
    let mid_now = state.last_tick + Duration::from_millis(16);
    assert!(state.tick_animations_at(mid_now));
    state.sync_window_output_membership(win_id);
    client.pump(&mut display, &mut state, 2);
    assert!(
        client.data.scales.is_empty(),
        "mid-animation sync without output scale change must keep previous scale: {:?}",
        client.data.scales
    );

    set_primary_output_scale_120(&mut state, 120);
    client.pump(&mut display, &mut state, 2);
    assert_eq!(
        client.data.scales.last().copied(),
        Some(120),
        "mid-animation output downscale must drop preferred_scale to the new output scale"
    );

    frac.destroy();
    win.destroy();
    client.pump(&mut display, &mut state, 2);
}
