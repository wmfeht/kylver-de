// SPDX-License-Identifier: MIT

use super::pointer_focus::wayland::{
    ShmGlobals, TestClient, ack_configure, dispatch_event, pong, settle,
};
use super::*;
use smithay::backend::input::ButtonState;
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_pointer::{self, WlPointer},
    wl_registry::{self, WlRegistry},
    wl_seat::{self, WlSeat},
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{Proxy, QueueHandle, WEnum};
use wayland_protocols::xdg::{
    dialog::v1::client::{xdg_dialog_v1::XdgDialogV1, xdg_wm_dialog_v1::XdgWmDialogV1},
    shell::client::{xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel, xdg_wm_base::XdgWmBase},
};

const BTN_LEFT: u32 = 0x110;

#[derive(Default)]
struct ModalStashClient {
    globals: ShmGlobals,
    dialog_mgr: Option<XdgWmDialogV1>,
    pointer: Option<WlPointer>,
    current_pointer_surface: Option<wayland_client::backend::ObjectId>,
    button_presses: Vec<wayland_client::backend::ObjectId>,
}

dispatch_event!(ModalStashClient, WlRegistry, |c, reg, ev, qh| {
    c.globals.bind(reg, &ev, qh);
    if let wl_registry::Event::Global {
        name,
        interface,
        version,
    } = ev
        && interface == "xdg_wm_dialog_v1"
    {
        c.dialog_mgr = Some(reg.bind(name, version.min(1), qh, ()));
    }
});
dispatch_event!(ModalStashClient, XdgWmBase, |_, wm, ev, _| pong(wm, ev));
dispatch_event!(ModalStashClient, XdgSurface, |_, s, ev, _| {
    ack_configure(s, ev)
});
dispatch_event!(ModalStashClient, WlSeat, |c, seat, ev, qh| {
    if let wl_seat::Event::Capabilities {
        capabilities: WEnum::Value(caps),
    } = ev
        && caps.contains(wl_seat::Capability::Pointer)
        && c.pointer.is_none()
    {
        c.pointer = Some(seat.get_pointer(qh, ()));
    }
});
dispatch_event!(ModalStashClient, WlPointer, |c, _, ev, _| match ev {
    wl_pointer::Event::Enter { surface, .. } => {
        c.current_pointer_surface = Some(surface.id());
    }
    wl_pointer::Event::Leave { .. } => {
        c.current_pointer_surface = None;
    }
    wl_pointer::Event::Button {
        state: WEnum::Value(wl_pointer::ButtonState::Pressed),
        ..
    } => {
        if let Some(id) = c.current_pointer_surface.clone() {
            c.button_presses.push(id);
        }
    }
    _ => {}
});
wayland_client::delegate_noop!(ModalStashClient: ignore WlCompositor);
wayland_client::delegate_noop!(ModalStashClient: ignore WlSurface);
wayland_client::delegate_noop!(ModalStashClient: ignore WlShm);
wayland_client::delegate_noop!(ModalStashClient: ignore WlShmPool);
wayland_client::delegate_noop!(ModalStashClient: ignore WlBuffer);
wayland_client::delegate_noop!(ModalStashClient: ignore XdgToplevel);
wayland_client::delegate_noop!(ModalStashClient: ignore XdgWmDialogV1);
wayland_client::delegate_noop!(ModalStashClient: ignore XdgDialogV1);

#[derive(Clone)]
struct ModalWindow {
    surface: WlSurface,
    top: XdgToplevel,
    _pool: WlShmPool,
    _buffer: WlBuffer,
}

struct ModalHarness {
    display: Display<KylverState>,
    state: KylverState,
    client: TestClient<ModalStashClient>,
    unrelated_id: WindowId,
    parent_win: ModalWindow,
    parent_id: WindowId,
    parent_rect: Rect,
}

impl ModalHarness {
    fn new(name: &str) -> Self {
        let (mut display, mut state) = test_state(name, Size::new(1600, 900));
        let mut client = TestClient::new(&display, ModalStashClient::default());
        client.pump(&mut display, &mut state, 4);
        let (_, unrelated_id) = map_window(&mut display, &mut state, &mut client, (400, 300));
        let (parent_win, parent_id) = map_window(&mut display, &mut state, &mut client, (900, 620));
        let parent_rect = Rect::new(120.0, 100.0, 900.0, 620.0);
        state.dispatch(Action::SetFloatingRect {
            id: parent_id,
            rect: parent_rect,
        });
        settle(&mut state);
        Self {
            display,
            state,
            client,
            unrelated_id,
            parent_win,
            parent_id,
            parent_rect,
        }
    }

    fn pump(&mut self) {
        self.client.pump(&mut self.display, &mut self.state, 4);
    }

    fn map_window(&mut self, size: (i32, i32)) -> (ModalWindow, WindowId) {
        map_window(&mut self.display, &mut self.state, &mut self.client, size)
    }

    fn make_dialog(
        &mut self,
        parent: &ModalWindow,
        is_modal: bool,
        rect: Option<Rect>,
    ) -> (ModalWindow, WindowId, XdgDialogV1) {
        let size = rect.map_or((360, 240), |r| (r.width as i32, r.height as i32));
        let (win, id) = self.map_window(size);
        win.top.set_parent(Some(&parent.top));
        let qh = self.client.handle();
        let mgr = self.client.data.dialog_mgr.as_ref().expect("dialog mgr");
        let role = mgr.get_xdg_dialog(&win.top, &qh, ());
        if is_modal {
            role.set_modal();
        }
        self.pump();
        if let Some(rect) = rect {
            self.state.dispatch(Action::SetFloatingRect { id, rect });
            settle(&mut self.state);
        }
        (win, id, role)
    }

    fn make_pre_stashed_modal(
        &mut self,
        parent: &ModalWindow,
        output: Option<OutputId>,
    ) -> (WindowId, XdgDialogV1) {
        let (win, id) = self.map_window((360, 240));
        if let Some(out) = output {
            self.state.dispatch(Action::MoveWindowToOutput {
                window: id,
                output: out,
            });
        }
        self.state.dispatch(Action::StashWindow(id));
        self.state.dispatch(Action::FocusWindow {
            id: self.unrelated_id,
        });
        self.pump();
        let qh = self.client.handle();
        let role = self
            .client
            .data
            .dialog_mgr
            .as_ref()
            .expect("dialog mgr")
            .get_xdg_dialog(&win.top, &qh, ());
        win.top.set_parent(Some(&parent.top));
        role.set_modal();
        self.pump();
        (id, role)
    }

    fn click(&mut self, pos: (f64, f64), time: u32) {
        self.state.apply_pointer_motion(pos.into(), time);
        self.pump();
        self.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, time + 1);
        self.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Released, time + 2);
        self.pump();
    }

    fn pressed(&self, win: &ModalWindow) -> bool {
        self.client.data.button_presses.contains(&win.surface.id())
    }
}

fn map_window(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    client: &mut TestClient<ModalStashClient>,
    size: (i32, i32),
) -> (ModalWindow, WindowId) {
    use smithay::reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface as SrvWl};
    let qh: QueueHandle<ModalStashClient> = client.handle();
    let surface = client
        .data
        .globals
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&qh, ());
    let xdg = client
        .data
        .globals
        .wm_base()
        .get_xdg_surface(&surface, &qh, ());
    let top = xdg.get_toplevel(&qh, ());
    surface.commit();
    client.pump(display, state, 4);
    let (pool, buffer) = client.data.globals.buffer(&qh, c"modal-stash", size);
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    client.pump(display, state, 4);
    let srv_surface: SrvWl = client
        .server
        .object_from_protocol_id(&display.handle(), surface.id().protocol_id())
        .expect("server surface");
    let id = state.surface_to_window[&srv_surface.id()];
    (
        ModalWindow {
            surface,
            top,
            _pool: pool,
            _buffer: buffer,
        },
        id,
    )
}

fn effective_z(state: &KylverState, id: WindowId) -> i32 {
    let base = state.visual_pose(id).expect("pose").z_index;
    state.effective_modal_z_index(id, base)
}

#[test]
fn non_modal_transient_stashes_independently_without_blocking_parent() {
    let mut h = ModalHarness::new("kylver-nonmodal-stash-e2e");
    let parent_win = h.parent_win.clone();
    let (_t_win, t_id, _t_role) = h.make_dialog(&parent_win, false, None);
    assert!(!h.state.modal_windows.contains(&t_id));

    h.state.dispatch(Action::StashWindow(t_id));
    h.pump();
    assert!(h.state.core.is_window_stashed(t_id));
    assert!(!h.state.core.is_window_stashed(h.parent_id));
    assert!(!h.state.has_active_modal_child(h.parent_id));

    h.client.data.button_presses.clear();
    h.click((150.0, 150.0), 10);
    assert!(h.pressed(&parent_win));

    h.state.dispatch(Action::UnstashWindow {
        id: t_id,
        target_workspace: 1,
    });
    h.pump();
    assert!(!h.state.core.is_window_stashed(t_id));
    assert!(effective_z(&h.state, t_id) > effective_z(&h.state, h.parent_id));
}

#[test]
fn native_and_nested_modals_stash_restore_stack_block_clicks_and_cancel() {
    let mut h = ModalHarness::new("kylver-nested-modal-stash-e2e");
    let parent_win = h.parent_win.clone();
    let m1_rect = Rect::new(260.0, 200.0, 620.0, 420.0);
    let m2_rect = Rect::new(400.0, 260.0, 340.0, 260.0);
    let (m1_win, m1_id, m1_role) = h.make_dialog(&parent_win, true, Some(m1_rect));
    let (m2_win, m2_id, m2_role) = h.make_dialog(&m1_win, true, Some(m2_rect));

    h.state.dispatch(Action::StashFocused);
    h.pump();
    for id in [h.parent_id, m1_id, m2_id] {
        assert!(h.state.core.is_window_stashed(id));
    }
    assert_eq!(h.state.core.focused_window(), Some(h.unrelated_id));

    h.state.dispatch(Action::UnstashWindow {
        id: h.parent_id,
        target_workspace: 1,
    });
    h.pump();
    settle(&mut h.state);
    assert_eq!(h.state.core.focused_window(), Some(m2_id));
    assert!(effective_z(&h.state, m2_id) > effective_z(&h.state, m1_id));
    assert!(effective_z(&h.state, m1_id) > effective_z(&h.state, h.parent_id));

    h.client.data.button_presses.clear();
    h.click((150.0, 150.0), 10);
    h.click((280.0, 220.0), 20);
    assert!(!h.pressed(&parent_win));
    assert!(!h.pressed(&m1_win));
    h.click((m2_rect.x as f64 + 80.0, m2_rect.y as f64 + 80.0), 25);
    assert!(h.pressed(&m2_win));
    assert_eq!(h.state.core.focused_window(), Some(m2_id));

    m2_role.unset_modal();
    h.pump();
    assert_eq!(h.state.core.focused_window(), Some(m1_id));
    m1_role.unset_modal();
    h.pump();
    assert_eq!(h.state.core.focused_window(), Some(h.parent_id));
    assert!(!h.state.has_active_modal_child(h.parent_id));

    h.client.data.button_presses.clear();
    h.click((150.0, 150.0), 30);
    assert!(h.pressed(&parent_win));
}

#[test]
fn pre_stashed_dialog_becoming_modal_restores_on_parent_activation() {
    let mut h = ModalHarness::new("kylver-late-modal-stash-e2e");
    let parent_win = h.parent_win.clone();
    let (late_id, late_role) = h.make_pre_stashed_modal(&parent_win, None);
    assert!(h.state.core.is_window_stashed(late_id));
    assert_eq!(h.state.topmost_modal_descendant(h.parent_id), Some(late_id));

    h.state.dispatch(Action::FocusWindow { id: h.unrelated_id });
    h.state.apply_pointer_motion((150.0, 150.0).into(), 40);
    h.pump();
    assert!(h.state.core.is_window_stashed(late_id));
    assert_eq!(h.state.core.focused_window(), Some(h.unrelated_id));

    settle(&mut h.state);
    let ssd = crate::ssd_input::route_ssd_button_press(
        &h.state,
        h.parent_rect.x + 12.0,
        h.parent_rect.y + 12.0,
        true,
    );
    assert!(matches!(
        ssd,
        crate::ssd_input::SsdPointerOutcome::HandledAction {
            window_id,
            action: Some(Action::UnstashWindow { id, target_workspace: 1 }),
            close_window: false,
            start_move: false,
            ..
        } if window_id == late_id && id == late_id
    ));

    h.client.data.button_presses.clear();
    h.click((150.0, 150.0), 50);
    assert!(!h.state.core.is_window_stashed(late_id));
    assert_eq!(h.state.core.focused_window(), Some(late_id));
    assert!(!h.pressed(&parent_win));

    late_role.unset_modal();
    h.pump();
    h.state.dispatch(Action::StashWindow(late_id));
    h.state.dispatch(Action::FocusWindow { id: h.unrelated_id });
    h.pump();
    late_role.set_modal();
    h.pump();
    assert!(h.state.core.is_window_stashed(late_id));

    h.state.dispatch(Action::FocusWindow { id: h.parent_id });
    h.pump();
    assert!(!h.state.core.is_window_stashed(late_id));
    assert_eq!(h.state.core.focused_window(), Some(late_id));

    late_role.unset_modal();
    h.pump();
    h.state.dispatch(Action::StashWindow(late_id));
    h.pump();
    assert_eq!(h.state.core.focused_window(), Some(h.parent_id));
    late_role.set_modal();
    h.pump();
    assert!(!h.state.core.is_window_stashed(late_id));
    assert_eq!(h.state.core.focused_window(), Some(late_id));
}

#[test]
fn multi_output_ssd_modal_restore_keeps_group_on_parent_output() {
    let mut h = ModalHarness::new("kylver-multi-output-ssd-modal-stash");
    let out1 = h.state.primary_output().expect("out1").id;
    let out2 = h.state.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        x: 1600,
        ..h.state.primary_output_info().expect("summary").clone()
    });
    h.state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: out2,
        workspace: 2,
    });
    h.state.dispatch(Action::MoveWindowToOutput {
        window: h.parent_id,
        output: out2,
    });
    let parent_rect = Rect::new(1720.0, 100.0, 900.0, 620.0);
    h.state.dispatch(Action::SetFloatingRect {
        id: h.parent_id,
        rect: parent_rect,
    });
    let parent_win = h.parent_win.clone();
    let (late_id, _late_role) = h.make_pre_stashed_modal(&parent_win, Some(out2));

    h.state.dispatch(Action::FocusWindow { id: h.unrelated_id });
    h.pump();
    settle(&mut h.state);
    assert_eq!(h.state.core.focused_output(), out1);
    assert_eq!(h.state.core.active_workspace_on(out1), 1);
    assert_eq!(h.state.core.active_workspace_on(out2), 2);
    assert!(h.state.core.is_window_stashed(late_id));

    let crate::ssd_input::SsdPointerOutcome::HandledAction {
        window_id,
        action,
        close_window,
        ..
    } = crate::ssd_input::route_ssd_button_press(
        &h.state,
        parent_rect.x + 12.0,
        parent_rect.y + 12.0,
        true,
    )
    else {
        panic!("expected SSD modal redirect action on non-focused output");
    };
    assert_eq!(window_id, late_id);
    assert!(!close_window);

    h.state
        .apply_ssd_chrome_action(window_id, close_window, action);
    h.pump();
    assert!(!h.state.core.is_window_stashed(late_id));
    assert_eq!(h.state.core.focused_output(), out2);
    assert_eq!(h.state.core.focused_window(), Some(late_id));
    assert_eq!(
        h.state.core.window(late_id).expect("late").workspace_key(),
        kylver_core::WorkspaceKey::new(out2, 2)
    );
    assert_eq!(
        h.state
            .core
            .window(h.parent_id)
            .expect("parent")
            .workspace_key(),
        kylver_core::WorkspaceKey::new(out2, 2)
    );
    assert_eq!(h.state.core.active_workspace_on(out1), 1);
    assert_eq!(h.state.core.active_workspace_on(out2), 2);
}

#[test]
fn non_focus_window_activation_restores_pre_stashed_modal() {
    let mut h = ModalHarness::new("kylver-non-focus-modal-stash-e2e");
    let parent_win = h.parent_win.clone();
    let (late_id, late_role) = h.make_pre_stashed_modal(&parent_win, None);

    h.state.dispatch(Action::FocusWindow { id: h.unrelated_id });
    h.pump();
    assert!(h.state.core.is_window_stashed(late_id));
    assert_eq!(h.state.core.focused_window(), Some(h.unrelated_id));

    h.state.dispatch(Action::FocusNext);
    h.pump();
    assert!(!h.state.core.is_window_stashed(late_id));
    assert_eq!(h.state.core.focused_window(), Some(late_id));

    late_role.unset_modal();
    h.pump();
    h.state.dispatch(Action::StashWindow(late_id));
    h.state.dispatch(Action::FocusWindow { id: h.unrelated_id });
    h.pump();
    late_role.set_modal();
    h.pump();
    assert!(h.state.core.is_window_stashed(late_id));
    assert_eq!(h.state.core.focused_window(), Some(h.unrelated_id));

    h.state
        .dispatch(Action::WindowRemoved { id: h.unrelated_id });
    h.pump();
    assert!(!h.state.core.is_window_stashed(late_id));
    assert_eq!(h.state.core.focused_window(), Some(late_id));
}
