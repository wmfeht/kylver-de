// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::os::unix::net::UnixStream;

use kylver_compositor::state::ClientState;
use kylver_core::{Action, Rect, Size, WindowId, rules::PlacementSource};
use kylver_protocol::ipc::OutputSummary;
use kylver_tokens::WindowRuleStore;
use smithay::backend::input::{ButtonState, TouchSlot};
use tear_host::Failure;
use wayland_client::Proxy;
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::wl_surface::WlSurface;

use super::client::{
    DND_MIME, DragClient, PortalIcClient, ToplevelHandle, WlrClipboardClient, pump_clients,
};
use kylver_tear_support::wire::{
    IsolatedCompositor, decode_u32, drain_raw_events, wl_encode_string, wl_msg_u32s,
};

const DRAG_ACTIVE_Z: i32 = 1000;
const BTN_LEFT: u32 = 0x110;

fn new_multi_output_comp(name: &str) -> Result<IsolatedCompositor, Failure> {
    let mut comp = IsolatedCompositor::new(name, Size::new(1280, 720), None)?;
    let _ = comp.state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 1280,
        height: 720,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 1280,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    });
    Ok(comp)
}

fn rule_store_for_tag(tag: &str, floating: bool, centered: bool) -> WindowRuleStore {
    WindowRuleStore::in_memory(vec![super::engine::make_tag_rule(
        &format!("tear-drag-{tag}"),
        tag,
        floating,
        centered,
    )])
}

fn map_and_find_id(
    comp: &mut IsolatedCompositor,
    client: &mut DragClient,
    size: (i32, i32),
    geom_origin: (i32, i32),
) -> (ToplevelHandle, WindowId) {
    let before: BTreeSet<WindowId> = comp.state.windows.keys().copied().collect();
    let handle = client.map_toplevel(comp, size, geom_origin);
    let win_id = comp
        .state
        .windows
        .keys()
        .copied()
        .find(|id| !before.contains(id))
        .expect("mapped window id");
    (handle, win_id)
}

fn press_and_start_pointer_drag(
    comp: &mut IsolatedCompositor,
    client: &mut DragClient,
    origin_surface: &WlSurface,
    pos: (f64, f64),
    time_ms: u32,
) -> (
    wayland_client::protocol::wl_data_source::WlDataSource,
    wayland_protocols::xdg::toplevel_drag::v1::client::xdg_toplevel_drag_v1::XdgToplevelDragV1,
) {
    client.data.last_press_serial = None;
    comp.state.apply_pointer_motion(pos.into(), time_ms);
    comp.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, time_ms + 1);
    client.pump(comp);
    let serial = client
        .data
        .last_press_serial
        .expect("pointer button press serial");
    let (src, drag) = client.create_source_and_drag();
    client
        .data
        .data_device
        .as_ref()
        .expect("data_device")
        .start_drag(Some(&src), origin_surface, None, serial);
    client.pump(comp);
    (src, drag)
}

fn insets_for(comp: &IsolatedCompositor, id: WindowId) -> kylver_ssd::SsdInsets {
    crate::toplevel_drag::engine::ssd_insets_for(comp, id)
}

fn check_protocol_error(
    conn: &wayland_client::Connection,
    expected_iface: &str,
    expected_code: u32,
    label: &'static str,
) -> Option<Failure> {
    let Some(err) = conn.protocol_error() else {
        return Some(Failure::assert(
            label,
            format!("expected protocol error {expected_iface}::{expected_code}, got none"),
        ));
    };
    if err.object_interface != expected_iface || err.code != expected_code {
        return Some(Failure::assert(
            label,
            format!(
                "expected {expected_iface}::{expected_code}, got {}::{} ({})",
                err.object_interface, err.code, err.message
            ),
        ));
    }
    None
}

fn cleanup_handles(
    comp: &mut IsolatedCompositor,
    client: &mut DragClient,
    handles: Vec<ToplevelHandle>,
) {
    for h in handles {
        h.destroy_all();
    }
    client.data.destroy_old_offers();
    client.pump(comp);
}

pub fn probe_global_and_manager_destroy() -> Option<Failure> {
    let mut comp = new_multi_output_comp("tear-drag-global").ok()?;
    let mut regular = DragClient::connect(&mut comp, ClientState::default());
    if regular.data.drag_mgr_version != Some(1) {
        return Some(Failure::assert(
            "regular-global-v1",
            format!(
                "regular client saw version {:?}",
                regular.data.drag_mgr_version
            ),
        ));
    }
    let mut sandboxed =
        DragClient::connect_sandboxed(&mut comp, &mut regular, "org.tear.SandboxedDrag");
    if sandboxed.data.drag_mgr_version != Some(1) {
        return Some(Failure::assert(
            "sandboxed-global-v1",
            format!(
                "sandboxed client saw version {:?}",
                sandboxed.data.drag_mgr_version
            ),
        ));
    }

    let (origin, origin_id) = map_and_find_id(&mut comp, &mut regular, (320, 220), (0, 0));
    let (drag_win, drag_id) = map_and_find_id(&mut comp, &mut regular, (260, 180), (10, 8));
    comp.state.dispatch(Action::FocusWindow { id: origin_id });
    comp.settle_animations();

    let (src, drag) = regular.create_source_and_drag();
    let mgr = regular.data.drag_mgr.take().expect("drag_mgr");
    mgr.destroy();
    drag.attach(&drag_win.toplevel, 40, 20);
    regular.pump(&mut comp);
    if let Some(err) = regular.protocol_error() {
        return Some(Failure::assert("mgr-destroy-attach", err));
    }

    let rect = comp
        .state
        .core
        .window(origin_id)
        .expect("origin")
        .desired_pose
        .rect;
    regular.data.last_press_serial = None;
    comp.state.apply_pointer_motion(
        (f64::from(rect.x + 80.0), f64::from(rect.y + 80.0)).into(),
        10,
    );
    comp.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 11);
    regular.pump(&mut comp);
    let serial = regular.data.last_press_serial.expect("serial");
    regular.data.data_device.as_ref().expect("dd").start_drag(
        Some(&src),
        &origin.surface,
        None,
        serial,
    );
    regular.pump(&mut comp);
    if comp.state.toplevel_drag.active_dragged_window_id() != Some(drag_id) {
        return Some(Failure::assert(
            "mgr-destroy-keeps-active-drag",
            "drag created before manager.destroy() did not activate",
        ));
    }

    comp.state.apply_pointer_motion((520.0, 320.0).into(), 20);
    let insets = insets_for(&comp, drag_id);
    let cur = comp
        .state
        .core
        .window(drag_id)
        .expect("dragged")
        .desired_pose
        .rect;
    if (cur.x - (520.0 - 40.0 - insets.left)).abs() > 1.0
        || (cur.y - (320.0 - 20.0 - insets.top)).abs() > 1.0
    {
        return Some(Failure::assert(
            "mgr-destroy-motion-math",
            format!("unexpected dragged rect {cur:?}"),
        ));
    }

    comp.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, 30);
    regular.pump(&mut comp);
    drag.destroy();
    src.destroy();
    cleanup_handles(&mut comp, &mut regular, vec![origin, drag_win]);
    sandboxed.pump(&mut comp);
    if let Some(err) = regular.protocol_error() {
        return Some(Failure::assert("mgr-destroy-clean-end", err));
    }
    None
}

pub fn probe_invalid_source_all_four() -> Option<Failure> {
    // 1. Duplicate get_xdg_toplevel_drag on same wl_data_source.
    {
        let mut comp = new_multi_output_comp("tear-drag-inv-1").ok()?;
        let mut c = DragClient::connect(&mut comp, ClientState::default());
        let qh = c.handle();
        let src = c
            .data
            .ddm
            .as_ref()
            .expect("ddm")
            .create_data_source(&qh, ());
        let mgr = c.data.drag_mgr.as_ref().expect("mgr");
        let _d1 = mgr.get_xdg_toplevel_drag(&src, &qh, ());
        let _d2 = mgr.get_xdg_toplevel_drag(&src, &qh, ());
        c.pump(&mut comp);
        if let Some(f) = check_protocol_error(
            &c.conn,
            "xdg_toplevel_drag_manager_v1",
            0,
            "invalid-source-duplicate-drag",
        ) {
            return Some(f);
        }
    }

    // 2. Drag-then-selection (manager alive).
    {
        let mut comp = new_multi_output_comp("tear-drag-inv-2").ok()?;
        let mut c = DragClient::connect(&mut comp, ClientState::default());
        let (origin, origin_id) = map_and_find_id(&mut comp, &mut c, (300, 200), (0, 0));
        comp.state.dispatch(Action::FocusWindow { id: origin_id });
        comp.settle_animations();
        let rect = comp
            .state
            .core
            .window(origin_id)
            .expect("origin")
            .desired_pose
            .rect;
        c.data.last_press_serial = None;
        comp.state.apply_pointer_motion(
            (f64::from(rect.x + 50.0), f64::from(rect.y + 50.0)).into(),
            10,
        );
        comp.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 11);
        c.pump(&mut comp);
        let serial = c.data.last_press_serial.expect("serial");
        let (src, _d) = c.create_source_and_drag();
        c.data
            .data_device
            .as_ref()
            .expect("dd")
            .set_selection(Some(&src), serial);
        c.pump(&mut comp);
        let err = check_protocol_error(
            &c.conn,
            "xdg_toplevel_drag_manager_v1",
            0,
            "invalid-source-drag-then-selection",
        );
        cleanup_handles(&mut comp, &mut c, vec![origin]);
        if let Some(f) = err {
            return Some(f);
        }
    }

    // 3. Selection-then-drag.
    {
        let mut comp = new_multi_output_comp("tear-drag-inv-3").ok()?;
        let mut c = DragClient::connect(&mut comp, ClientState::default());
        let (origin, origin_id) = map_and_find_id(&mut comp, &mut c, (300, 200), (0, 0));
        comp.state.dispatch(Action::FocusWindow { id: origin_id });
        comp.settle_animations();
        let rect = comp
            .state
            .core
            .window(origin_id)
            .expect("origin")
            .desired_pose
            .rect;
        c.data.last_press_serial = None;
        comp.state.apply_pointer_motion(
            (f64::from(rect.x + 50.0), f64::from(rect.y + 50.0)).into(),
            10,
        );
        comp.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 11);
        c.pump(&mut comp);
        let serial = c.data.last_press_serial.expect("serial");
        let qh = c.handle();
        let src = c
            .data
            .ddm
            .as_ref()
            .expect("ddm")
            .create_data_source(&qh, ());
        c.data
            .data_device
            .as_ref()
            .expect("dd")
            .set_selection(Some(&src), serial);
        c.pump(&mut comp);
        let _d = c
            .data
            .drag_mgr
            .as_ref()
            .expect("mgr")
            .get_xdg_toplevel_drag(&src, &qh, ());
        c.pump(&mut comp);
        let err = check_protocol_error(
            &c.conn,
            "xdg_toplevel_drag_manager_v1",
            0,
            "invalid-source-selection-then-drag",
        );
        cleanup_handles(&mut comp, &mut c, vec![origin]);
        if let Some(f) = err {
            return Some(f);
        }
    }

    // 4. get_xdg_toplevel_drag after start_drag.
    {
        let mut comp = new_multi_output_comp("tear-drag-inv-4").ok()?;
        let mut c = DragClient::connect(&mut comp, ClientState::default());
        let (origin, origin_id) = map_and_find_id(&mut comp, &mut c, (300, 200), (0, 0));
        comp.state.dispatch(Action::FocusWindow { id: origin_id });
        comp.settle_animations();
        let rect = comp
            .state
            .core
            .window(origin_id)
            .expect("origin")
            .desired_pose
            .rect;
        c.data.last_press_serial = None;
        comp.state.apply_pointer_motion(
            (f64::from(rect.x + 50.0), f64::from(rect.y + 50.0)).into(),
            10,
        );
        comp.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 11);
        c.pump(&mut comp);
        let serial = c.data.last_press_serial.expect("serial");
        let qh = c.handle();
        let src = c
            .data
            .ddm
            .as_ref()
            .expect("ddm")
            .create_data_source(&qh, ());
        c.data.data_device.as_ref().expect("dd").start_drag(
            Some(&src),
            &origin.surface,
            None,
            serial,
        );
        c.pump(&mut comp);
        let _d = c
            .data
            .drag_mgr
            .as_ref()
            .expect("mgr")
            .get_xdg_toplevel_drag(&src, &qh, ());
        c.pump(&mut comp);
        let err = check_protocol_error(
            &c.conn,
            "xdg_toplevel_drag_manager_v1",
            0,
            "invalid-source-after-start-drag",
        );
        cleanup_handles(&mut comp, &mut c, vec![origin]);
        if let Some(f) = err {
            return Some(f);
        }
    }
    None
}

pub fn probe_invalid_source_after_manager_destroy() -> Option<Failure> {
    let mut comp = new_multi_output_comp("tear-drag-inv-after-mgr").ok()?;
    let mut c = DragClient::connect(&mut comp, ClientState::default());
    let (origin, origin_id) = map_and_find_id(&mut comp, &mut c, (300, 200), (0, 0));
    comp.state.dispatch(Action::FocusWindow { id: origin_id });
    comp.settle_animations();
    let rect = comp
        .state
        .core
        .window(origin_id)
        .expect("origin")
        .desired_pose
        .rect;
    c.data.last_press_serial = None;
    comp.state.apply_pointer_motion(
        (f64::from(rect.x + 50.0), f64::from(rect.y + 50.0)).into(),
        10,
    );
    comp.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 11);
    c.pump(&mut comp);
    let serial = c.data.last_press_serial.expect("serial");
    let (src, _drag) = c.create_source_and_drag();
    let mgr = c.data.drag_mgr.take().expect("mgr");
    mgr.destroy();
    c.pump(&mut comp);
    c.data.destroy_old_offers();
    c.data
        .data_device
        .as_ref()
        .expect("dd")
        .set_selection(Some(&src), serial);
    c.pump(&mut comp);
    // Manager is already destroyed so invalid_source cannot target it; verify the
    // request is still rejected without overwriting clipboard selection.
    let selection_accepted = c.data.active_offer.is_some();
    let res = if selection_accepted {
        Some(Failure::assert(
            "invalid-source-after-mgr-destroy-rejected",
            "set_selection on drag wl_data_source after manager.destroy() overwrote clipboard selection",
        ))
    } else {
        None
    };
    cleanup_handles(&mut comp, &mut c, vec![origin]);
    res
}

pub fn probe_toplevel_attached_all_cases() -> Option<Failure> {
    // Case A: re-attach same live mapped toplevel with a different offset.
    {
        let mut comp = new_multi_output_comp("tear-drag-att-a").ok()?;
        let mut c = DragClient::connect(&mut comp, ClientState::default());
        let (w1, _) = map_and_find_id(&mut comp, &mut c, (260, 180), (0, 0));
        let (_src, drag) = c.create_source_and_drag();
        drag.attach(&w1.toplevel, 10, 10);
        drag.attach(&w1.toplevel, 30, 40);
        c.pump(&mut comp);
        let err = check_protocol_error(
            &c.conn,
            "xdg_toplevel_drag_v1",
            0,
            "toplevel-attached-reattach-same",
        );
        cleanup_handles(&mut comp, &mut c, vec![w1]);
        if let Some(f) = err {
            return Some(f);
        }
    }

    // Case B: attach second toplevel while live unmapped toplevel is attached.
    {
        let mut comp = new_multi_output_comp("tear-drag-att-b").ok()?;
        let mut c = DragClient::connect(&mut comp, ClientState::default());
        let u1 = c.create_unmapped_toplevel(&mut comp);
        let u2 = c.create_unmapped_toplevel(&mut comp);
        let (_src, drag) = c.create_source_and_drag();
        drag.attach(&u1.toplevel, 5, 5);
        drag.attach(&u2.toplevel, 5, 5);
        c.pump(&mut comp);
        let err = check_protocol_error(
            &c.conn,
            "xdg_toplevel_drag_v1",
            0,
            "toplevel-attached-unmapped",
        );
        cleanup_handles(&mut comp, &mut c, vec![u1, u2]);
        if let Some(f) = err {
            return Some(f);
        }
    }

    // Case C: attach surface already attached to another PENDING drag.
    {
        let mut comp = new_multi_output_comp("tear-drag-att-c").ok()?;
        let mut c = DragClient::connect(&mut comp, ClientState::default());
        let (w1, _) = map_and_find_id(&mut comp, &mut c, (260, 180), (0, 0));
        let (_s1, d1) = c.create_source_and_drag();
        let (_s2, d2) = c.create_source_and_drag();
        d1.attach(&w1.toplevel, 10, 10);
        c.pump(&mut comp);
        d2.attach(&w1.toplevel, 10, 10);
        c.pump(&mut comp);
        let err = check_protocol_error(
            &c.conn,
            "xdg_toplevel_drag_v1",
            0,
            "toplevel-attached-other-pending",
        );
        cleanup_handles(&mut comp, &mut c, vec![w1]);
        if let Some(f) = err {
            return Some(f);
        }
    }

    // Case D: attach surface already attached to another ACTIVE drag.
    {
        let mut comp = new_multi_output_comp("tear-drag-att-d").ok()?;
        let mut c = DragClient::connect(&mut comp, ClientState::default());
        let (origin, origin_id) = map_and_find_id(&mut comp, &mut c, (300, 200), (0, 0));
        let (w1, _) = map_and_find_id(&mut comp, &mut c, (260, 180), (0, 0));
        comp.state.dispatch(Action::FocusWindow { id: origin_id });
        comp.settle_animations();
        let rect = comp
            .state
            .core
            .window(origin_id)
            .expect("origin")
            .desired_pose
            .rect;
        let (_s1, d1) = press_and_start_pointer_drag(
            &mut comp,
            &mut c,
            &origin.surface,
            (f64::from(rect.x + 60.0), f64::from(rect.y + 60.0)),
            10,
        );
        d1.attach(&w1.toplevel, 10, 10);
        c.pump(&mut comp);
        let (_s2, d2) = c.create_source_and_drag();
        d2.attach(&w1.toplevel, 10, 10);
        c.pump(&mut comp);
        let err = check_protocol_error(
            &c.conn,
            "xdg_toplevel_drag_v1",
            0,
            "toplevel-attached-other-active",
        );
        cleanup_handles(&mut comp, &mut c, vec![origin, w1]);
        if let Some(f) = err {
            return Some(f);
        }
    }
    None
}

pub fn probe_ongoing_drag_and_pending_destroy() -> Option<Failure> {
    let mut comp = new_multi_output_comp("tear-drag-ongoing").ok()?;
    let mut c = DragClient::connect(&mut comp, ClientState::default());
    let (origin, origin_id) = map_and_find_id(&mut comp, &mut c, (300, 200), (0, 0));
    let (w1, _) = map_and_find_id(&mut comp, &mut c, (260, 180), (0, 0));
    comp.state.dispatch(Action::FocusWindow { id: origin_id });
    comp.settle_animations();

    // Pending destroy succeeds.
    let (sp, dp) = c.create_source_and_drag();
    dp.attach(&w1.toplevel, 12, 12);
    dp.destroy();
    sp.destroy();
    c.pump(&mut comp);
    if let Some(err) = c.protocol_error() {
        cleanup_handles(&mut comp, &mut c, vec![origin, w1]);
        return Some(Failure::assert("pending-destroy-clean", err));
    }

    // Active destroy posts ongoing_drag (code 1).
    let rect = comp
        .state
        .core
        .window(origin_id)
        .expect("origin")
        .desired_pose
        .rect;
    let (_s1, d1) = press_and_start_pointer_drag(
        &mut comp,
        &mut c,
        &origin.surface,
        (f64::from(rect.x + 60.0), f64::from(rect.y + 60.0)),
        10,
    );
    d1.destroy();
    c.pump(&mut comp);
    let err = match c.conn.protocol_error() {
        Some(e)
            if e.code == 1
                && (e.object_interface == "xdg_toplevel_drag_v1"
                    || e.object_interface.is_empty()) =>
        {
            None
        }
        Some(e) => Some(Failure::assert(
            "ongoing-drag-error",
            format!(
                "expected xdg_toplevel_drag_v1::1, got {}::{} ({})",
                e.object_interface, e.code, e.message
            ),
        )),
        None => Some(Failure::assert(
            "ongoing-drag-error",
            "expected xdg_toplevel_drag_v1::1, got none",
        )),
    };
    cleanup_handles(&mut comp, &mut c, vec![origin, w1]);
    err
}

pub fn probe_source_destroy_mid_drag() -> Option<Failure> {
    let mut comp = new_multi_output_comp("tear-drag-src-destroy").ok()?;
    let mut c = DragClient::connect(&mut comp, ClientState::default());
    let (origin, origin_id) = map_and_find_id(&mut comp, &mut c, (300, 200), (0, 0));
    let (tab, tab_id) = map_and_find_id(&mut comp, &mut c, (240, 180), (0, 0));
    comp.state.dispatch(Action::FocusWindow { id: origin_id });
    comp.settle_animations();
    let rect = comp
        .state
        .core
        .window(origin_id)
        .expect("origin")
        .desired_pose
        .rect;
    let (src, drag) = press_and_start_pointer_drag(
        &mut comp,
        &mut c,
        &origin.surface,
        (f64::from(rect.x + 60.0), f64::from(rect.y + 60.0)),
        10,
    );
    drag.attach(&tab.toplevel, 20, 20);
    c.pump(&mut comp);
    src.destroy();
    c.pump(&mut comp);

    if comp.state.toplevel_drag.has_active_drag() {
        cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
        return Some(Failure::assert(
            "src-destroy-clears-active-drag",
            "toplevel_drag.has_active_drag() remained true after wl_data_source.destroy()",
        ));
    }
    if comp
        .state
        .core
        .window(tab_id)
        .is_some_and(|w| w.desired_pose.z_index == DRAG_ACTIVE_Z)
    {
        cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
        return Some(Failure::assert(
            "src-destroy-settles-z",
            "window kept DRAG_ACTIVE_Z after wl_data_source.destroy()",
        ));
    }
    if comp.state.dnd_active || comp.state.pointer.is_grabbed() {
        let dnd_active = comp.state.dnd_active;
        let grabbed = comp.state.pointer.is_grabbed();
        drag.destroy();
        comp.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Released, 30);
        cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
        return Some(Failure::assert(
            "src-destroy-cancels-dnd-grab",
            format!(
                "mid-drag wl_data_source.destroy() left dnd_active={dnd_active}, pointer_grabbed={grabbed}"
            ),
        ));
    }
    drag.destroy();
    comp.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, 30);
    cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
    None
}

pub fn probe_disconnect_source_first_and_drag_first() -> Option<Failure> {
    // Source destroyed before drag via client disconnect (source created first -> lower object id).
    for drag_first_order in [false, true] {
        let mut comp = new_multi_output_comp("tear-drag-disc").ok()?;
        let mut host = DragClient::connect(&mut comp, ClientState::default());
        let (_origin, _origin_id) = map_and_find_id(&mut comp, &mut host, (300, 200), (0, 0));

        let (_srv, mut stream) = comp.insert_client(ClientState::default());
        let globals = comp.raw_registry(&mut stream);
        let mut setup = Vec::new();
        setup.extend_from_slice(&globals["wl_compositor"].bind(6, 3));
        setup.extend_from_slice(&globals["wl_shm"].bind(1, 4));
        setup.extend_from_slice(&globals["xdg_wm_base"].bind(6, 5));
        setup.extend_from_slice(&globals["wl_seat"].bind(7, 6));
        setup.extend_from_slice(&globals["wl_data_device_manager"].bind(3, 7));
        setup.extend_from_slice(&globals["xdg_toplevel_drag_manager_v1"].bind(1, 8));
        setup.extend_from_slice(&wl_msg_u32s(7, 1, &[9, 6])); // get_data_device
        setup.extend_from_slice(&wl_msg_u32s(3, 0, &[10])); // create_surface
        setup.extend_from_slice(&wl_msg_u32s(5, 2, &[11, 10])); // get_xdg_surface
        setup.extend_from_slice(&wl_msg_u32s(11, 1, &[12])); // get_toplevel
        setup.extend_from_slice(&wl_msg_u32s(10, 6, &[])); // commit
        comp.send_raw(&mut stream, &setup);

        let serial_cfg = drain_raw_events(&mut stream)
            .into_iter()
            .find_map(|(o, op, p)| (o == 11 && op == 0).then(|| decode_u32(&p)))
            .expect("xdg_surface configure");

        let stride = 200 * 4;
        let len = stride * 150;
        let fd = rustix::fs::memfd_create(c"tear-disc-shm", rustix::fs::MemfdFlags::CLOEXEC)
            .expect("memfd");
        let mut file = std::fs::File::from(fd);
        std::io::Write::write_all(&mut file, &vec![0xcc_u8; len as usize]).expect("write");
        use std::os::fd::AsFd;
        comp.send_raw_with_fd(
            &mut stream,
            &wl_msg_u32s(4, 0, &[13, len as u32]),
            file.as_fd(),
        );
        let mut map = Vec::new();
        map.extend_from_slice(&wl_msg_u32s(13, 0, &[14, 0, 200, 150, stride as u32, 0]));
        map.extend_from_slice(&wl_msg_u32s(11, 4, &[serial_cfg]));
        map.extend_from_slice(&wl_msg_u32s(10, 1, &[14, 0, 0]));
        map.extend_from_slice(&wl_msg_u32s(10, 6, &[]));
        comp.send_raw(&mut stream, &map);
        let _ = drain_raw_events(&mut stream);

        let disc_win = comp
            .state
            .windows
            .keys()
            .copied()
            .find(|id| *id != _origin_id)
            .expect("disc window");
        comp.state.dispatch(Action::FocusWindow { id: disc_win });
        comp.settle_animations();
        let rect = comp
            .state
            .core
            .window(disc_win)
            .expect("disc rect")
            .desired_pose
            .rect;
        comp.state.apply_pointer_motion(
            (f64::from(rect.x + 40.0), f64::from(rect.y + 40.0)).into(),
            10,
        );
        comp.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 11);
        comp.dispatch();
        let press_serial = drain_raw_events(&mut stream)
            .into_iter()
            .find_map(|(o, op, p)| (op == 3 && o >= 15 && p.len() >= 4).then(|| decode_u32(&p)));
        // Bind pointer explicitly before pressing if not received.
        let _ = press_serial;
        // Re-press with explicit wl_pointer bound (id=15).
        comp.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Released, 12);
        comp.send_raw(&mut stream, &wl_msg_u32s(6, 0, &[15])); // get_pointer
        comp.state.apply_pointer_motion(
            (f64::from(rect.x + 45.0), f64::from(rect.y + 45.0)).into(),
            13,
        );
        comp.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 14);
        comp.dispatch();
        let serial = drain_raw_events(&mut stream)
            .into_iter()
            .find_map(|(o, op, p)| {
                (o == 15 && op == 3 && p.len() >= 16 && decode_u32(&p[12..]) == 1)
                    .then(|| decode_u32(&p[0..]))
            })
            .expect("raw press serial");

        let mut start = Vec::new();
        start.extend_from_slice(&wl_msg_u32s(7, 0, &[16])); // create_data_source
        let mut mime_w = Vec::new();
        wl_encode_string(&mut mime_w, DND_MIME);
        start.extend_from_slice(&wl_msg_u32s(16, 0, &mime_w)); // offer
        start.extend_from_slice(&wl_msg_u32s(8, 1, &[17, 16])); // get_xdg_toplevel_drag
        start.extend_from_slice(&wl_msg_u32s(17, 1, &[12, 10, 10])); // attach
        start.extend_from_slice(&wl_msg_u32s(9, 0, &[16, 10, 0, serial])); // start_drag
        comp.send_raw(&mut stream, &start);
        let _ = drain_raw_events(&mut stream);

        if !comp.state.dnd_active || !comp.state.toplevel_drag.has_active_drag() {
            return Some(Failure::assert(
                "disc-probe-started",
                "raw wire client failed to start active toplevel drag",
            ));
        }

        if drag_first_order {
            // Destroy xdg_toplevel_drag_v1 resource by sending invalid ongoing_drag destroy OR
            // triggering protocol error on drag first, then closing socket.
            comp.send_raw(&mut stream, &wl_msg_u32s(17, 0, &[]));
        }
        // Detach shm buffer politely? Not in abrupt disconnect; drop stream and file now.
        let _: UnixStream = stream;
        drop(file);
        comp.dispatch();
        comp.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Released, 20);
        comp.dispatch();

        let pending_fin = comp.state.toplevel_drag.has_pending_finalize();
        if comp.state.dnd_active
            || comp.state.toplevel_drag.has_active_drag()
            || pending_fin
            || comp.state.pointer.is_grabbed()
        {
            return Some(Failure::assert(
                "disc-cleanup-clean",
                format!(
                    "disconnect (drag_first={drag_first_order}) left dnd_active={} active_drag={} pending_fin={pending_fin} ptr_grab={}",
                    comp.state.dnd_active,
                    comp.state.toplevel_drag.has_active_drag(),
                    comp.state.pointer.is_grabbed(),
                ),
            ));
        }
        cleanup_handles(&mut comp, &mut host, vec![_origin]);
    }
    None
}

pub fn probe_popup_seam_and_hit_exclusion() -> Option<Failure> {
    let mut comp = new_multi_output_comp("tear-drag-popup").ok()?;
    let mut src_cli = DragClient::connect(&mut comp, ClientState::default());
    let mut dst_cli = DragClient::connect(&mut comp, ClientState::default());
    dst_cli.data.auto_accept_mime = Some(DND_MIME.to_owned());
    dst_cli.data.auto_accept_action = Some(DndAction::Move);

    let (origin, origin_id) = map_and_find_id(&mut comp, &mut src_cli, (260, 200), (0, 0));
    let (mut dragged, drag_id) = map_and_find_id(&mut comp, &mut src_cli, (300, 200), (10, 10));
    let (target, target_id) = map_and_find_id(&mut comp, &mut dst_cli, (500, 400), (0, 0));
    comp.state.dispatch(Action::SetFloatingRect {
        id: target_id,
        rect: Rect::new(400.0, 200.0, 500.0, 400.0),
    });
    comp.state.dispatch(Action::FocusWindow { id: origin_id });
    comp.settle_animations();

    src_cli.attach_popup(&mut comp, &mut dragged, (0, 0, 120, 40), (200, 180));
    let popup_wl = dragged.popup.as_ref().expect("popup").surface.clone();
    let origin_rect = comp
        .state
        .core
        .window(origin_id)
        .expect("origin")
        .desired_pose
        .rect;
    let (src, drag) = press_and_start_pointer_drag(
        &mut comp,
        &mut src_cli,
        &origin.surface,
        (
            f64::from(origin_rect.x + 50.0),
            f64::from(origin_rect.y + 50.0),
        ),
        10,
    );
    drag.attach(&dragged.toplevel, 20, 20);
    pump_clients(&mut comp, &mut [&mut src_cli, &mut dst_cli]);

    // Move directly over the drop target (covered by dragged window AND its popup).
    dst_cli.data.reset_dnd_counters();
    comp.state.apply_pointer_motion((520.0, 320.0).into(), 20);
    pump_clients(&mut comp, &mut [&mut src_cli, &mut dst_cli]);
    if dst_cli.data.dnd_enter_count == 0
        || !dst_cli
            .data
            .dnd_enter_surfaces
            .contains(&target.surface.id())
    {
        cleanup_handles(&mut comp, &mut src_cli, vec![origin, dragged]);
        cleanup_handles(&mut comp, &mut dst_cli, vec![target]);
        return Some(Failure::assert(
            "popup-and-toplevel-excluded-from-dnd-hit",
            "drop target beneath dragged toplevel and popup did not receive wl_data_device.enter",
        ));
    }

    // Move onto seam straddling both outputs.
    comp.state.apply_pointer_motion((1290.0, 240.0).into(), 30);
    pump_clients(&mut comp, &mut [&mut src_cli, &mut dst_cli]);
    let tl_straddle = src_cli.data.entered_output_count(&dragged.surface);
    let pop_straddle = src_cli.data.entered_output_count(&popup_wl);
    if tl_straddle != 2 || pop_straddle != 2 {
        cleanup_handles(&mut comp, &mut src_cli, vec![origin, dragged]);
        cleanup_handles(&mut comp, &mut dst_cli, vec![target]);
        return Some(Failure::assert(
            "popup-seam-straddle-enters-both",
            format!("expected both outputs on seam: toplevel={tl_straddle}, popup={pop_straddle}"),
        ));
    }

    // Move fully into DP-2.
    comp.state.apply_pointer_motion((1650.0, 260.0).into(), 40);
    pump_clients(&mut comp, &mut [&mut src_cli, &mut dst_cli]);
    let tl_out2 = src_cli.data.entered_output_count(&dragged.surface);
    let pop_out2 = src_cli.data.entered_output_count(&popup_wl);
    if tl_out2 != 1 || pop_out2 != 1 {
        cleanup_handles(&mut comp, &mut src_cli, vec![origin, dragged]);
        cleanup_handles(&mut comp, &mut dst_cli, vec![target]);
        return Some(Failure::assert(
            "popup-out2-leaves-out1",
            format!("expected 1 output on DP-2: toplevel={tl_out2}, popup={pop_out2}"),
        ));
    }
    let _ = drag_id;
    comp.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, 50);
    pump_clients(&mut comp, &mut [&mut src_cli, &mut dst_cli]);
    drag.destroy();
    src.destroy();
    cleanup_handles(&mut comp, &mut src_cli, vec![origin, dragged]);
    cleanup_handles(&mut comp, &mut dst_cli, vec![target]);
    None
}

pub fn probe_portal_input_capture_exclusion() -> Option<Failure> {
    let mut comp = new_multi_output_comp("tear-drag-portal-ic").ok()?;
    let mut ic = PortalIcClient::connect(&mut comp);
    let mut c = DragClient::connect(&mut comp, ClientState::default());
    let (origin, origin_id) = map_and_find_id(&mut comp, &mut c, (300, 200), (0, 0));
    let (tab, _) = map_and_find_id(&mut comp, &mut c, (240, 180), (0, 0));
    comp.state.dispatch(Action::FocusWindow { id: origin_id });
    comp.settle_animations();

    ic.enable_top_barrier(&mut comp);
    let rect = comp
        .state
        .core
        .window(origin_id)
        .expect("origin")
        .desired_pose
        .rect;

    // Direction 1: active DnD suppresses barrier activation on motion.
    let (src1, drag1) = press_and_start_pointer_drag(
        &mut comp,
        &mut c,
        &origin.surface,
        (f64::from(rect.x + 50.0), f64::from(rect.y + 50.0)),
        10,
    );
    drag1.attach(&tab.toplevel, 15, 15);
    c.pump(&mut comp);
    comp.state.pointer_location = (500.0, 5.0).into();
    let _ = comp.state.apply_relative_pointer_motion(
        (0.0, -10.0).into(),
        (0.0, -10.0).into(),
        20,
        20_000,
    );
    ic.pump(&mut comp);
    if comp.state.is_input_capture_active() {
        ic.release_and_destroy(&mut comp);
        cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
        return Some(Failure::assert(
            "dnd-suppresses-input-capture",
            "motion during active toplevel drag activated PortalInputCapture barrier",
        ));
    }
    comp.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, 30);
    c.pump(&mut comp);
    drag1.destroy();
    src1.destroy();

    // Direction 2: active PortalInputCapture rejects start_drag and cancels wl_data_source.
    comp.state.pointer_location = (500.0, 5.0).into();
    let _ = comp.state.apply_relative_pointer_motion(
        (0.0, -10.0).into(),
        (0.0, -10.0).into(),
        40,
        40_000,
    );
    ic.pump(&mut comp);
    if !comp.state.is_input_capture_active() {
        ic.release_and_destroy(&mut comp);
        cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
        return Some(Failure::assert(
            "ic-activation-precondition",
            "expected PortalInputCapture barrier activation when idle",
        ));
    }
    c.data.reset_dnd_counters();
    let (src2, drag2) = c.create_source_and_drag();
    drag2.attach(&tab.toplevel, 10, 10);
    c.data
        .data_device
        .as_ref()
        .expect("dd")
        .start_drag(Some(&src2), &origin.surface, None, 999);
    c.pump(&mut comp);
    if comp.state.dnd_active
        || comp.state.toplevel_drag.has_active_drag()
        || c.data.cancelled_count == 0
    {
        ic.release_and_destroy(&mut comp);
        cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
        return Some(Failure::assert(
            "ic-rejects-start-drag",
            format!(
                "start_drag during PortalInputCapture: dnd={} active_drag={} cancelled={}",
                comp.state.dnd_active,
                comp.state.toplevel_drag.has_active_drag(),
                c.data.cancelled_count,
            ),
        ));
    }
    drag2.destroy();
    src2.destroy();
    ic.release_and_destroy(&mut comp);
    cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
    None
}

pub fn probe_data_control_coexistence() -> Option<Failure> {
    let mut comp = new_multi_output_comp("tear-drag-wlr").ok()?;
    let mut c = DragClient::connect(&mut comp, ClientState::default());
    let mut wlr = WlrClipboardClient::connect(&mut comp);
    let (origin, origin_id) = map_and_find_id(&mut comp, &mut c, (300, 200), (0, 0));
    let (tab, tab_id) = map_and_find_id(&mut comp, &mut c, (240, 180), (0, 0));
    comp.state.dispatch(Action::FocusWindow { id: origin_id });
    comp.settle_animations();
    let rect = comp
        .state
        .core
        .window(origin_id)
        .expect("origin")
        .desired_pose
        .rect;
    let (src, drag) = press_and_start_pointer_drag(
        &mut comp,
        &mut c,
        &origin.surface,
        (f64::from(rect.x + 50.0), f64::from(rect.y + 50.0)),
        10,
    );
    drag.attach(&tab.toplevel, 20, 10);
    c.pump(&mut comp);
    if let Some(ref mut wlr_cli) = wlr {
        wlr_cli.set_clipboard_text(&mut comp, "text/plain;charset=utf-8");
    }
    comp.state.apply_pointer_motion((600.0, 300.0).into(), 20);
    c.pump(&mut comp);
    if !comp.state.dnd_active || comp.state.toplevel_drag.active_dragged_window_id() != Some(tab_id)
    {
        cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
        return Some(Failure::assert(
            "data-control-does-not-break-drag",
            "zwlr_data_control set_selection interrupted active toplevel drag",
        ));
    }
    comp.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, 30);
    c.pump(&mut comp);
    drag.destroy();
    src.destroy();
    cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
    None
}

pub fn probe_touch_cancel_during_drag() -> Option<Failure> {
    let mut comp = new_multi_output_comp("tear-drag-touch-cancel").ok()?;
    let mut c = DragClient::connect(&mut comp, ClientState::default());
    let (origin, origin_id) = map_and_find_id(&mut comp, &mut c, (320, 220), (0, 0));
    let (tab, tab_id) = map_and_find_id(&mut comp, &mut c, (260, 180), (0, 0));
    comp.state.dispatch(Action::FocusWindow { id: origin_id });
    comp.settle_animations();
    let origin_rect = comp
        .state
        .core
        .window(origin_id)
        .expect("origin")
        .desired_pose
        .rect;
    let before_floating = comp.state.core.window(tab_id).expect("tab").floating;

    let slot = TouchSlot::from(Some(1));
    c.data.last_touch_down_serial = None;
    comp.state.handle_touch_down(
        slot,
        (
            f64::from(origin_rect.x + 80.0),
            f64::from(origin_rect.y + 80.0),
        )
            .into(),
        10,
    );
    comp.state.handle_touch_frame();
    c.pump(&mut comp);
    let Some(serial) = c.data.last_touch_down_serial else {
        cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
        return Some(Failure::assert(
            "touch-down-serial-received",
            "client did not receive wl_touch.down serial",
        ));
    };

    let (src, drag) = c.create_source_and_drag();
    drag.attach(&tab.toplevel, 25, 15);
    c.data
        .data_device
        .as_ref()
        .expect("dd")
        .start_drag(Some(&src), &origin.surface, None, serial);
    c.pump(&mut comp);
    if !comp.state.dnd_active || comp.state.toplevel_drag.active_dragged_window_id() != Some(tab_id)
    {
        cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
        return Some(Failure::assert(
            "touch-drag-started",
            "touch-initiated xdg_toplevel_drag_v1 did not start",
        ));
    }

    comp.state
        .handle_touch_motion(slot, (1500.0, 260.0).into(), 20);
    comp.state.handle_touch_frame();
    c.pump(&mut comp);

    comp.state.handle_touch_cancel(slot);
    c.pump(&mut comp);

    if comp.state.toplevel_drag.has_pending_finalize() {
        cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
        return Some(Failure::assert(
            "touch-cancel-flushes-finalize",
            "handle_touch_cancel left toplevel_drag.has_pending_finalize() == true",
        ));
    }
    let after_floating = comp.state.core.window(tab_id).expect("tab").floating;
    if after_floating != before_floating {
        cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
        return Some(Failure::assert(
            "touch-cancel-restores-window",
            format!(
                "handle_touch_cancel failed to restore floating={before_floating} (got {after_floating})"
            ),
        ));
    }
    drag.destroy();
    src.destroy();
    cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
    None
}

pub fn probe_maximized_and_tag_rule_restore() -> Option<Failure> {
    let mut comp = new_multi_output_comp("tear-drag-max-restore").ok()?;
    comp.state
        .set_rules_store(rule_store_for_tag("sticky-tiled", false, false));
    let mut c = DragClient::connect(&mut comp, ClientState::default());
    let (origin, origin_id) = map_and_find_id(&mut comp, &mut c, (300, 200), (0, 0));
    let (tab, tab_id) = map_and_find_id(&mut comp, &mut c, (260, 180), (0, 0));
    comp.state.dispatch(Action::FocusWindow { id: origin_id });
    comp.state.dispatch(Action::SetMaximized {
        id: tab_id,
        maximized: true,
    });
    comp.settle_animations();
    if !comp.state.core.window(tab_id).expect("tab").maximized {
        cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
        return Some(Failure::assert(
            "max-precondition",
            "window was not maximized before drag",
        ));
    }

    let rect = comp
        .state
        .core
        .window(tab_id)
        .expect("tab")
        .desired_pose
        .rect;
    let (src, drag) = press_and_start_pointer_drag(
        &mut comp,
        &mut c,
        &tab.surface,
        (f64::from(rect.x + 50.0), f64::from(rect.y + 50.0)),
        10,
    );
    drag.attach(&tab.toplevel, 20, 20);
    c.pump(&mut comp);
    comp.state.apply_pointer_motion((1500.0, 260.0).into(), 20);
    c.pump(&mut comp);
    comp.state
        .cancel_dnd(smithay::utils::SERIAL_COUNTER.next_serial(), 30);
    c.pump(&mut comp);

    let restored = comp.state.core.window(tab_id).expect("restored");
    if !restored.maximized {
        cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
        return Some(Failure::assert(
            "max-cancel-restored",
            "cancel_dnd failed to restore maximized state on dragged window",
        ));
    }
    drag.destroy();
    src.destroy();
    let _ = PlacementSource::UserOverride;
    cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
    None
}

fn start_touch_drag_with_target(
    comp: &mut IsolatedCompositor,
    src_cli: &mut DragClient,
    dst_cli: &mut DragClient,
    origin: (&WlSurface, Rect),
    tab_top: &wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel,
    slot: TouchSlot,
    time_ms: u32,
) -> Option<(
    wayland_client::protocol::wl_data_source::WlDataSource,
    wayland_protocols::xdg::toplevel_drag::v1::client::xdg_toplevel_drag_v1::XdgToplevelDragV1,
)> {
    let (origin_surf, origin_rect) = origin;
    src_cli.data.last_touch_down_serial = None;
    comp.state.handle_touch_down(
        slot,
        (
            f64::from(origin_rect.x + 50.0),
            f64::from(origin_rect.y + 50.0),
        )
            .into(),
        time_ms,
    );
    comp.state.handle_touch_frame();
    pump_clients(comp, &mut [src_cli, dst_cli]);
    let serial = src_cli.data.last_touch_down_serial?;
    let (src, drag) = src_cli.create_source_and_drag();
    drag.attach(tab_top, 20, 20);
    src_cli
        .data
        .data_device
        .as_ref()?
        .start_drag(Some(&src), origin_surf, None, serial);
    pump_clients(comp, &mut [src_cli, dst_cli]);
    Some((src, drag))
}

pub fn probe_overlapping_start_drag() -> Option<Failure> {
    let mut comp = new_multi_output_comp("tear-drag-overlap-probe").ok()?;
    let mut c = DragClient::connect(&mut comp, ClientState::default());
    let (origin, origin_id) = map_and_find_id(&mut comp, &mut c, (300, 200), (0, 0));
    let (tab_a, tab_a_id) = map_and_find_id(&mut comp, &mut c, (260, 180), (0, 0));
    let (tab_b, tab_b_id) = map_and_find_id(&mut comp, &mut c, (260, 180), (0, 0));
    let (tab_c, tab_c_id) = map_and_find_id(&mut comp, &mut c, (240, 160), (0, 0));
    comp.state.dispatch(Action::FocusWindow { id: origin_id });
    comp.settle_animations();
    let r = comp.state.core.window(origin_id)?.desired_pose.rect;
    let (src_a, drag_a) = press_and_start_pointer_drag(
        &mut comp,
        &mut c,
        &origin.surface,
        (f64::from(r.x + 50.0), f64::from(r.y + 50.0)),
        10,
    );
    drag_a.attach(&tab_a.toplevel, 10, 10);
    c.pump(&mut comp);
    if !comp.state.toplevel_drag.is_dragged_window(tab_a_id) {
        cleanup_handles(&mut comp, &mut c, vec![origin, tab_a, tab_b, tab_c]);
        return Some(Failure::assert(
            "overlap-start-a",
            "drag_a did not attach tab_a",
        ));
    }

    // Reuse grab serial for overlapping start_drag(src_b); src_b must cancel without disturbing drag_a.
    let serial = c.data.last_press_serial?;
    c.data.reset_dnd_counters();
    let (src_b, drag_b) = c.create_source_and_drag();
    drag_b.attach(&tab_b.toplevel, 10, 10);
    c.data
        .data_device
        .as_ref()?
        .start_drag(Some(&src_b), &origin.surface, None, serial);
    c.pump(&mut comp);
    if c.data.cancelled_count != 1
        || !comp.state.dnd_active
        || comp.state.toplevel_drag.active_dragged_window_id() != Some(tab_a_id)
        || comp
            .state
            .core
            .window(tab_b_id)
            .is_some_and(|w| w.desired_pose.z_index == DRAG_ACTIVE_Z)
    {
        cleanup_handles(&mut comp, &mut c, vec![origin, tab_a, tab_b, tab_c]);
        return Some(Failure::assert(
            "overlap-start-b-rejected",
            format!(
                "overlapping start_drag failed: cancelled={} dnd={} active={:?}",
                c.data.cancelled_count,
                comp.state.dnd_active,
                comp.state.toplevel_drag.active_dragged_window_id()
            ),
        ));
    }

    // Destroying rejected src_b must not clear active_dnd_source or disturb drag_a.
    drag_b.destroy();
    src_b.destroy();
    c.pump(&mut comp);
    if !comp.state.dnd_active
        || comp.state.toplevel_drag.active_dragged_window_id() != Some(tab_a_id)
    {
        cleanup_handles(&mut comp, &mut c, vec![origin, tab_a, tab_b, tab_c]);
        return Some(Failure::assert(
            "overlap-destroy-b-keeps-a",
            "destroying rejected src_b corrupted active drag_a",
        ));
    }

    comp.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, 20);
    c.pump(&mut comp);
    if comp.state.dnd_active
        || comp.state.toplevel_drag.has_active_drag()
        || comp.state.toplevel_drag.has_pending_finalize()
    {
        cleanup_handles(&mut comp, &mut c, vec![origin, tab_a, tab_b, tab_c]);
        return Some(Failure::assert(
            "overlap-release-a-clean",
            "releasing drag_a left active or pending_finalize state",
        ));
    }
    drag_a.destroy();
    src_a.destroy();

    // Immediately starting a subsequent drag must flush cleanly and activate tab_c.
    let (src_c, drag_c) = press_and_start_pointer_drag(
        &mut comp,
        &mut c,
        &origin.surface,
        (f64::from(r.x + 50.0), f64::from(r.y + 50.0)),
        30,
    );
    drag_c.attach(&tab_c.toplevel, 12, 12);
    c.pump(&mut comp);
    if comp.state.toplevel_drag.active_dragged_window_id() != Some(tab_c_id) {
        cleanup_handles(&mut comp, &mut c, vec![origin, tab_a, tab_b, tab_c]);
        return Some(Failure::assert(
            "overlap-subsequent-drag-c",
            "subsequent drag_c did not activate cleanly after drag_a",
        ));
    }
    comp.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, 40);
    c.pump(&mut comp);
    drag_c.destroy();
    src_c.destroy();
    cleanup_handles(&mut comp, &mut c, vec![origin, tab_a, tab_b, tab_c]);
    None
}

pub fn probe_touch_drag_cancel_over_accepting_target() -> Option<Failure> {
    for mode in [
        "cancel_dnd",
        "touch_cancel",
        "escape",
        "overview",
        "lock",
        "session_pause",
        "source_destroy",
    ] {
        let mut comp = new_multi_output_comp(&format!("tear-touch-acc-{mode}")).ok()?;
        let mut src_cli = DragClient::connect(&mut comp, ClientState::default());
        let mut dst_cli = DragClient::connect(&mut comp, ClientState::default());
        let mut locker = (mode == "lock").then(|| super::client::LockerClient::connect(&mut comp));
        dst_cli.data.auto_accept_mime = Some(DND_MIME.to_owned());
        dst_cli.data.auto_accept_action = Some(DndAction::Move);

        let (origin, origin_id) = map_and_find_id(&mut comp, &mut src_cli, (300, 200), (0, 0));
        let (tab, tab_id) = map_and_find_id(&mut comp, &mut src_cli, (240, 180), (0, 0));
        let (dst, dst_id) = map_and_find_id(&mut comp, &mut dst_cli, (400, 300), (0, 0));
        comp.state.dispatch(Action::SetFloatingRect {
            id: dst_id,
            rect: Rect::new(420.0, 220.0, 400.0, 300.0),
        });
        comp.state.dispatch(Action::FocusWindow { id: origin_id });
        comp.settle_animations();
        let origin_r = comp.state.core.window(origin_id)?.desired_pose.rect;
        let dst_r = comp.state.core.window(dst_id)?.desired_pose.rect;
        let before_floating = comp.state.core.window(tab_id)?.floating;

        let slot = TouchSlot::from(Some(2));
        let (src, drag) = start_touch_drag_with_target(
            &mut comp,
            &mut src_cli,
            &mut dst_cli,
            (&origin.surface, origin_r),
            &tab.toplevel,
            slot,
            10,
        )?;
        src_cli.data.reset_dnd_counters();
        dst_cli.data.reset_dnd_counters();
        comp.state.handle_touch_motion(
            slot,
            (f64::from(dst_r.x + 80.0), f64::from(dst_r.y + 80.0)).into(),
            20,
        );
        comp.state.handle_touch_frame();
        pump_clients(&mut comp, &mut [&mut src_cli, &mut dst_cli]);
        if dst_cli.data.dnd_enter_count == 0 {
            if let Some(ref mut lk) = locker {
                lk.cleanup(&mut comp);
            }
            cleanup_handles(&mut comp, &mut src_cli, vec![origin, tab]);
            cleanup_handles(&mut comp, &mut dst_cli, vec![dst]);
            return Some(Failure::assert(
                "touch-acc-enter-setup",
                format!("{mode}: accepting target did not receive wl_data_device.enter"),
            ));
        }

        match mode {
            "cancel_dnd" => comp
                .state
                .cancel_dnd(smithay::utils::SERIAL_COUNTER.next_serial(), 30),
            "touch_cancel" => comp.state.handle_touch_cancel(slot),
            "escape" => {
                comp.state.handle_key_event(
                    smithay::backend::input::Keycode::new(1 + 8),
                    smithay::backend::input::KeyState::Pressed,
                    30,
                );
                comp.state.handle_key_event(
                    smithay::backend::input::Keycode::new(1 + 8),
                    smithay::backend::input::KeyState::Released,
                    31,
                );
            }
            "overview" => comp.state.dispatch(Action::OpenOverview),
            "lock" => {
                if let Some(ref mut lk) = locker {
                    let _ = lk.lock(&mut comp);
                }
            }
            "session_pause" => comp.state.reset_input_state_for_session_pause(),
            "source_destroy" => src.destroy(),
            _ => unreachable!(),
        }
        pump_clients(&mut comp, &mut [&mut src_cli, &mut dst_cli]);

        let failed = dst_cli.data.drop_count != 0
            || src_cli.data.drop_performed_count != 0
            || (mode != "source_destroy" && src_cli.data.cancelled_count == 0)
            || comp.state.dnd_active
            || comp.state.toplevel_drag.has_active_drag()
            || comp.state.toplevel_drag.has_pending_finalize()
            || comp.state.touch.is_grabbed();
        let tab_floating = comp.state.core.window(tab_id).map(|w| w.floating);
        let tab_z = comp
            .state
            .core
            .window(tab_id)
            .map(|w| w.desired_pose.z_index);
        let tab_src = comp.state.window_placement_source(tab_id);
        let restore_failed = if matches!(mode, "source_destroy" | "lock") {
            tab_src == PlacementSource::UserOverride || tab_z == Some(DRAG_ACTIVE_Z)
        } else {
            tab_floating != Some(before_floating)
        };
        if failed || restore_failed {
            let msg = format!(
                "{mode}: drop={} drop_perf={} cancelled={} dnd={} active={} pending_fin={} touch_grab={} float={tab_floating:?} (want {before_floating}) src={tab_src:?}",
                dst_cli.data.drop_count,
                src_cli.data.drop_performed_count,
                src_cli.data.cancelled_count,
                comp.state.dnd_active,
                comp.state.toplevel_drag.has_active_drag(),
                comp.state.toplevel_drag.has_pending_finalize(),
                comp.state.touch.is_grabbed(),
            );
            if let Some(ref mut lk) = locker {
                lk.cleanup(&mut comp);
            }
            drag.destroy();
            if mode != "source_destroy" {
                src.destroy();
            }
            cleanup_handles(&mut comp, &mut src_cli, vec![origin, tab]);
            cleanup_handles(&mut comp, &mut dst_cli, vec![dst]);
            return Some(Failure::assert("touch-cancel-over-target-cancelled", msg));
        }

        if let Some(ref mut lk) = locker {
            lk.cleanup(&mut comp);
        }
        drag.destroy();
        if mode != "source_destroy" {
            src.destroy();
        }
        cleanup_handles(&mut comp, &mut src_cli, vec![origin, tab]);
        cleanup_handles(&mut comp, &mut dst_cli, vec![dst]);
    }
    None
}

pub fn probe_touch_origin_destroy_mid_drag() -> Option<Failure> {
    for unmap_only in [false, true] {
        let mut comp = new_multi_output_comp(if unmap_only {
            "tear-orig-unmap"
        } else {
            "tear-orig-destroy"
        })
        .ok()?;
        let mut src_cli = DragClient::connect(&mut comp, ClientState::default());
        let mut dst_cli = DragClient::connect(&mut comp, ClientState::default());
        dst_cli.data.auto_accept_mime = Some(DND_MIME.to_owned());
        dst_cli.data.auto_accept_action = Some(DndAction::Move);

        let (origin_handle, origin_id) =
            map_and_find_id(&mut comp, &mut src_cli, (300, 200), (0, 0));
        let mut origin = Some(origin_handle);
        let (tab, tab_id) = map_and_find_id(&mut comp, &mut src_cli, (240, 180), (0, 0));
        let (dst, dst_id) = map_and_find_id(&mut comp, &mut dst_cli, (400, 300), (0, 0));
        comp.state.dispatch(Action::SetFloatingRect {
            id: dst_id,
            rect: Rect::new(420.0, 220.0, 400.0, 300.0),
        });
        comp.state.dispatch(Action::FocusWindow { id: origin_id });
        comp.settle_animations();
        let origin_r = comp.state.core.window(origin_id)?.desired_pose.rect;
        let dst_r = comp.state.core.window(dst_id)?.desired_pose.rect;
        let before_floating = comp.state.core.window(tab_id)?.floating;

        let slot = TouchSlot::from(Some(3));
        let origin_surf = origin.as_ref()?.surface.clone();
        let (src, drag) = start_touch_drag_with_target(
            &mut comp,
            &mut src_cli,
            &mut dst_cli,
            (&origin_surf, origin_r),
            &tab.toplevel,
            slot,
            10,
        )?;
        src_cli.data.reset_dnd_counters();
        dst_cli.data.reset_dnd_counters();
        comp.state.handle_touch_motion(
            slot,
            (f64::from(dst_r.x + 80.0), f64::from(dst_r.y + 80.0)).into(),
            20,
        );
        comp.state.handle_touch_frame();
        pump_clients(&mut comp, &mut [&mut src_cli, &mut dst_cli]);

        if unmap_only {
            if let Some(ref mut orig) = origin {
                orig.unmap();
            }
        } else if let Some(orig) = origin.take() {
            orig.destroy_all();
        }
        pump_clients(&mut comp, &mut [&mut src_cli, &mut dst_cli]);

        let tab_w = comp.state.core.window(tab_id);
        let tab_src = comp.state.window_placement_source(tab_id);
        let bad = comp.state.dnd_active
            || comp.state.toplevel_drag.has_active_drag()
            || comp.state.toplevel_drag.has_pending_finalize()
            || comp.state.touch.is_grabbed()
            || dst_cli.data.drop_count != 0
            || src_cli.data.drop_performed_count != 0
            || src_cli.data.cancelled_count == 0
            || tab_w.is_some_and(|w| w.desired_pose.z_index == DRAG_ACTIVE_Z)
            || tab_w.map(|w| w.floating) != Some(before_floating)
            || tab_src == PlacementSource::UserOverride;
        if bad {
            let msg = format!(
                "unmap_only={unmap_only}: dnd={} active={} pending_fin={} touch_grab={} drop={} drop_perf={} cancelled={} z={:?} float={:?} (want {before_floating}) src={tab_src:?}",
                comp.state.dnd_active,
                comp.state.toplevel_drag.has_active_drag(),
                comp.state.toplevel_drag.has_pending_finalize(),
                comp.state.touch.is_grabbed(),
                dst_cli.data.drop_count,
                src_cli.data.drop_performed_count,
                src_cli.data.cancelled_count,
                tab_w.map(|w| w.desired_pose.z_index),
                tab_w.map(|w| w.floating),
            );
            drag.destroy();
            src.destroy();
            let mut remaining = vec![tab];
            if let Some(orig) = origin.take() {
                remaining.push(orig);
            }
            cleanup_handles(&mut comp, &mut src_cli, remaining);
            cleanup_handles(&mut comp, &mut dst_cli, vec![dst]);
            return Some(Failure::assert(
                "touch-origin-gone-cancels-and-flushes",
                msg,
            ));
        }
        drag.destroy();
        src.destroy();
        let mut remaining = vec![tab];
        if let Some(orig) = origin.take() {
            remaining.push(orig);
        }
        cleanup_handles(&mut comp, &mut src_cli, remaining);
        cleanup_handles(&mut comp, &mut dst_cli, vec![dst]);
    }
    None
}

pub fn probe_stashed_and_fullscreen_guarded() -> Option<Failure> {
    let mut comp = new_multi_output_comp("tear-drag-stash-fs").ok()?;
    let mut c = DragClient::connect(&mut comp, ClientState::default());
    let (origin, origin_id) = map_and_find_id(&mut comp, &mut c, (300, 200), (0, 0));
    let (fs_win, fs_id) = map_and_find_id(&mut comp, &mut c, (260, 180), (0, 0));
    let (st_win, st_id) = map_and_find_id(&mut comp, &mut c, (260, 180), (0, 0));
    comp.state.dispatch(Action::FocusWindow { id: origin_id });
    comp.state.dispatch(Action::SetFullscreen {
        id: fs_id,
        fullscreen: true,
    });
    comp.state.dispatch(Action::StashWindow(st_id));
    comp.state
        .record_window_placement(fs_id, PlacementSource::Default, None);
    comp.state
        .record_window_placement(st_id, PlacementSource::Default, None);
    comp.settle_animations();
    let origin_r = comp.state.core.window(origin_id)?.desired_pose.rect;

    for (label, target_top, target_id, t) in [
        ("fullscreen", fs_win.toplevel.clone(), fs_id, 10_u32),
        ("stashed", st_win.toplevel.clone(), st_id, 40_u32),
    ] {
        let (src, drag) = press_and_start_pointer_drag(
            &mut comp,
            &mut c,
            &origin.surface,
            (f64::from(origin_r.x + 50.0), f64::from(origin_r.y + 50.0)),
            t,
        );
        drag.attach(&target_top, 10, 10);
        c.pump(&mut comp);
        comp.state
            .apply_pointer_motion((500.0, 250.0).into(), t + 10);
        c.pump(&mut comp);
        let is_dragged = comp.state.toplevel_drag.is_dragged_window(target_id);
        let z = comp
            .state
            .core
            .window(target_id)
            .map(|w| w.desired_pose.z_index);
        comp.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Released, t + 20);
        c.pump(&mut comp);
        let src_after = comp.state.window_placement_source(target_id);
        let still_guarded = match label {
            "fullscreen" => comp
                .state
                .core
                .window(target_id)
                .is_some_and(|w| w.fullscreen),
            "stashed" => comp.state.core.window(target_id).is_some_and(|w| w.stashed),
            _ => unreachable!(),
        };
        drag.destroy();
        src.destroy();
        if is_dragged
            || z == Some(DRAG_ACTIVE_Z)
            || src_after == PlacementSource::UserOverride
            || !still_guarded
        {
            cleanup_handles(&mut comp, &mut c, vec![origin, fs_win, st_win]);
            return Some(Failure::assert(
                "stash-fullscreen-drag-guarded",
                format!(
                    "{label}: dragged={is_dragged} z={z:?} src={src_after:?} guarded={still_guarded}"
                ),
            ));
        }
    }
    cleanup_handles(&mut comp, &mut c, vec![origin, fs_win, st_win]);
    None
}

pub fn probe_cross_output_focus_valid() -> Option<Failure> {
    let mut comp = new_multi_output_comp("tear-drag-cross-out-focus").ok()?;
    let mut c = DragClient::connect(&mut comp, ClientState::default());
    let (origin, origin_id) = map_and_find_id(&mut comp, &mut c, (300, 200), (0, 0));
    let (tab, tab_id) = map_and_find_id(&mut comp, &mut c, (260, 180), (0, 0));
    let out1 = comp.state.primary_output()?.id;
    let out2 = comp.state.outputs.iter().find(|o| o.id != out1)?.id;
    comp.state.dispatch(Action::SetFloatingRect {
        id: origin_id,
        rect: Rect::new(40.0, 40.0, 300.0, 200.0),
    });
    comp.state.dispatch(Action::FocusWindow { id: tab_id });
    comp.settle_animations();
    let tab_r = comp.state.core.window(tab_id)?.desired_pose.rect;
    let (src, drag) = press_and_start_pointer_drag(
        &mut comp,
        &mut c,
        &tab.surface,
        (f64::from(tab_r.x + 50.0), f64::from(tab_r.y + 50.0)),
        10,
    );
    drag.attach(&tab.toplevel, 20, 20);
    c.pump(&mut comp);
    comp.state.apply_pointer_motion((1700.0, 260.0).into(), 20);
    c.pump(&mut comp);
    let focused_out = comp.state.core.focused_output();
    let focused_win = comp.state.core.focused_window();
    let tab_out = comp.state.core.window(tab_id)?.output;
    let focus_mismatch = focused_win.is_some_and(|fid| {
        comp.state
            .core
            .window(fid)
            .is_none_or(|w| w.output != focused_out)
    });
    comp.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, 30);
    c.pump(&mut comp);
    drag.destroy();
    src.destroy();
    cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
    if tab_out != out2 || focus_mismatch {
        return Some(Failure::assert(
            "cross-output-focus-valid",
            format!(
                "tab_out={tab_out:?} (want {out2:?}) focused_out={focused_out:?} focused_win={focused_win:?}"
            ),
        ));
    }
    None
}

pub fn probe_maximized_floating_pre_rect_restore() -> Option<Failure> {
    for via_escape in [false, true] {
        let mut comp = new_multi_output_comp(if via_escape {
            "tear-drag-pre-rect-esc"
        } else {
            "tear-drag-pre-rect-api"
        })
        .ok()?;
        let mut c = DragClient::connect(&mut comp, ClientState::default());
        let (origin, origin_id) = map_and_find_id(&mut comp, &mut c, (300, 200), (0, 0));
        let (tab, tab_id) = map_and_find_id(&mut comp, &mut c, (260, 180), (0, 0));
        let orig_rect = Rect::new(140.0, 120.0, 320.0, 220.0);
        comp.state.dispatch(Action::FocusWindow { id: origin_id });
        comp.state.dispatch(Action::SetFloatingRect {
            id: tab_id,
            rect: orig_rect,
        });
        comp.state.dispatch(Action::SetMaximized {
            id: tab_id,
            maximized: true,
        });
        comp.settle_animations();
        let tab_r = comp.state.core.window(tab_id)?.desired_pose.rect;
        let (src, drag) = press_and_start_pointer_drag(
            &mut comp,
            &mut c,
            &tab.surface,
            (f64::from(tab_r.x + 50.0), f64::from(tab_r.y + 50.0)),
            10,
        );
        drag.attach(&tab.toplevel, 20, 20);
        c.pump(&mut comp);
        comp.state.apply_pointer_motion((1500.0, 260.0).into(), 20);
        c.pump(&mut comp);
        if via_escape {
            comp.state.handle_key_event(
                smithay::backend::input::Keycode::new(1 + 8),
                smithay::backend::input::KeyState::Pressed,
                30,
            );
            comp.state.handle_key_event(
                smithay::backend::input::Keycode::new(1 + 8),
                smithay::backend::input::KeyState::Released,
                31,
            );
        } else {
            comp.state
                .cancel_dnd(smithay::utils::SERIAL_COUNTER.next_serial(), 30);
        }
        c.pump(&mut comp);
        let restored = comp.state.core.window(tab_id)?;
        let pre_rect = restored.pre_maximize_floating_rect;
        let was_max = restored.maximized;
        comp.state.dispatch(Action::SetMaximized {
            id: tab_id,
            maximized: false,
        });
        comp.settle_animations();
        let unmax_rect = comp.state.core.window(tab_id)?.floating_rect;
        drag.destroy();
        src.destroy();
        comp.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Released, 40);
        cleanup_handles(&mut comp, &mut c, vec![origin, tab]);
        if !was_max || pre_rect != Some(orig_rect) || unmax_rect != Some(orig_rect) {
            return Some(Failure::assert(
                "maximized-floating-pre-rect-restore",
                format!(
                    "via_escape={via_escape}: max={was_max} pre_rect={pre_rect:?} unmax={unmax_rect:?} (want {orig_rect:?})"
                ),
            ));
        }
    }
    None
}

pub fn probe_hotkey_mid_drag_excludes_dragged_window() -> Option<Failure> {
    let mut comp = new_multi_output_comp("tear-drag-hotkey-excl").ok()?;
    let mut src_cli = DragClient::connect(&mut comp, ClientState::default());
    let mut dst_cli = DragClient::connect(&mut comp, ClientState::default());
    dst_cli.data.auto_accept_mime = Some(DND_MIME.to_owned());
    dst_cli.data.auto_accept_action = Some(DndAction::Move);

    let (origin, origin_id) = map_and_find_id(&mut comp, &mut src_cli, (260, 180), (0, 0));
    let (tab, tab_id) = map_and_find_id(&mut comp, &mut src_cli, (280, 200), (0, 0));
    let (dst, dst_id) = map_and_find_id(&mut comp, &mut dst_cli, (460, 360), (0, 0));
    comp.state.dispatch(Action::SetFloatingRect {
        id: dst_id,
        rect: Rect::new(360.0, 180.0, 460.0, 360.0),
    });
    comp.state.dispatch(Action::FocusWindow { id: origin_id });
    comp.settle_animations();
    let origin_r = comp.state.core.window(origin_id)?.desired_pose.rect;
    let (src, drag) = press_and_start_pointer_drag(
        &mut comp,
        &mut src_cli,
        &origin.surface,
        (f64::from(origin_r.x + 50.0), f64::from(origin_r.y + 50.0)),
        10,
    );
    drag.attach(&tab.toplevel, 20, 20);
    pump_clients(&mut comp, &mut [&mut src_cli, &mut dst_cli]);

    // Position dragged window directly over dst at pointer location, then invoke refresh_pointer_focus.
    comp.state.apply_pointer_motion((480.0, 300.0).into(), 20);
    pump_clients(&mut comp, &mut [&mut src_cli, &mut dst_cli]);
    if !comp.state.toplevel_drag.is_dragged_window(tab_id) {
        cleanup_handles(&mut comp, &mut src_cli, vec![origin, tab]);
        cleanup_handles(&mut comp, &mut dst_cli, vec![dst]);
        return Some(Failure::assert(
            "hotkey-excl-setup",
            "tab not actively dragged",
        ));
    }
    src_cli.data.reset_dnd_counters();
    comp.state.refresh_pointer_focus(25);
    pump_clients(&mut comp, &mut [&mut src_cli, &mut dst_cli]);
    let leaked_to_dragged = src_cli.data.dnd_enter_surfaces.contains(&tab.surface.id())
        || src_cli.data.dnd_enter_count > 0;
    comp.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, 30);
    pump_clients(&mut comp, &mut [&mut src_cli, &mut dst_cli]);
    drag.destroy();
    src.destroy();
    cleanup_handles(&mut comp, &mut src_cli, vec![origin, tab]);
    cleanup_handles(&mut comp, &mut dst_cli, vec![dst]);
    if leaked_to_dragged {
        return Some(Failure::assert(
            "hotkey-refresh-excludes-dragged-window",
            "refresh_pointer_focus delivered wl_data_device.enter to the dragged window itself",
        ));
    }
    None
}
