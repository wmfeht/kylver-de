// SPDX-License-Identifier: MIT

use super::pointer_focus::wayland::{
    ShmGlobals, TestClient, ack_configure, dispatch_event, pong, settle,
};
use super::*;
use kylver_core::WorkspaceKey;
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_keyboard::{self, WlKeyboard},
    wl_registry::{self, WlRegistry},
    wl_seat::{self, WlSeat},
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{Proxy, QueueHandle, WEnum};
use wayland_protocols::xdg::{
    dialog::v1::client::{xdg_dialog_v1::XdgDialogV1, xdg_wm_dialog_v1::XdgWmDialogV1},
    shell::client::{
        xdg_surface::XdgSurface,
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::XdgWmBase,
    },
};

#[derive(Default)]
struct RescueClient {
    globals: ShmGlobals,
    dialog_mgr: Option<XdgWmDialogV1>,
    keyboard: Option<WlKeyboard>,
    keyboard_enters: Vec<wayland_client::backend::ObjectId>,
    activated_toplevels: Vec<wayland_client::backend::ObjectId>,
}

dispatch_event!(RescueClient, WlRegistry, |c, reg, ev, qh| {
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
dispatch_event!(RescueClient, XdgWmBase, |_, wm, ev, _| pong(wm, ev));
dispatch_event!(RescueClient, XdgSurface, |_, s, ev, _| {
    ack_configure(s, ev)
});
dispatch_event!(RescueClient, WlSeat, |c, seat, ev, qh| {
    if let wl_seat::Event::Capabilities {
        capabilities: WEnum::Value(caps),
    } = ev
        && caps.contains(wl_seat::Capability::Keyboard)
        && c.keyboard.is_none()
    {
        c.keyboard = Some(seat.get_keyboard(qh, ()));
    }
});
dispatch_event!(RescueClient, WlKeyboard, |c, _, ev, _| {
    if let wl_keyboard::Event::Enter { surface, .. } = ev {
        c.keyboard_enters.push(surface.id());
    }
});
dispatch_event!(RescueClient, XdgToplevel, |c, top, ev, _| {
    if let xdg_toplevel::Event::Configure { states, .. } = ev {
        let activated = (xdg_toplevel::State::Activated as u32).to_ne_bytes();
        if states.as_chunks::<4>().0.contains(&activated) {
            c.activated_toplevels.push(top.id());
        }
    }
});
wayland_client::delegate_noop!(RescueClient: ignore WlCompositor);
wayland_client::delegate_noop!(RescueClient: ignore WlSurface);
wayland_client::delegate_noop!(RescueClient: ignore WlShm);
wayland_client::delegate_noop!(RescueClient: ignore WlShmPool);
wayland_client::delegate_noop!(RescueClient: ignore WlBuffer);
wayland_client::delegate_noop!(RescueClient: ignore XdgWmDialogV1);
wayland_client::delegate_noop!(RescueClient: ignore XdgDialogV1);

struct ClientWindow {
    id: WindowId,
    surface: WlSurface,
    xdg: XdgSurface,
    top: XdgToplevel,
    role: Option<XdgDialogV1>,
    _pool: WlShmPool,
    _buffer: WlBuffer,
}

impl ClientWindow {
    fn destroy(self) {
        if let Some(role) = self.role {
            role.destroy();
        }
        self.top.destroy();
        self.xdg.destroy();
        self.surface.destroy();
    }
}

struct RescueExpect {
    key: WorkspaceKey,
    other_b_ws: u32,
}

struct RescueHarness {
    display: Display<KylverState>,
    state: KylverState,
    client: TestClient<RescueClient>,
    out_a: OutputId,
    out_b: OutputId,
}

impl RescueHarness {
    fn new(name: &str) -> Self {
        let (mut display, mut state) = test_state(name, Size::new(1600, 900));
        let out_a = state.primary_output().expect("out_a").id;
        let out_b = state.add_output(OutputSummary {
            name: "HDMI-A-1".to_owned(),
            x: 1600,
            ..state.primary_output_info().expect("summary").clone()
        });
        let mut client = TestClient::new(&display, RescueClient::default());
        client.pump(&mut display, &mut state, 4);
        Self {
            display,
            state,
            client,
            out_a,
            out_b,
        }
    }

    fn pump(&mut self) {
        self.client.pump(&mut self.display, &mut self.state, 4);
    }

    fn clear_focus_events(&mut self) {
        self.client.data.keyboard_enters.clear();
        self.client.data.activated_toplevels.clear();
    }

    fn window_id_for_surface(&self, surface: &WlSurface) -> WindowId {
        use smithay::reexports::wayland_server::{
            Resource, protocol::wl_surface::WlSurface as SrvWl,
        };
        let srv_surface: SrvWl = self
            .client
            .server
            .object_from_protocol_id(&self.display.handle(), surface.id().protocol_id())
            .expect("server surface");
        self.state.surface_to_window[&srv_surface.id()]
    }

    fn map_window(&mut self, size: (i32, i32)) -> ClientWindow {
        self.map_surface(size, None, false)
    }

    fn map_dialog(&mut self, parent: Option<&ClientWindow>, is_modal: bool) -> ClientWindow {
        self.map_surface((360, 220), parent, is_modal)
    }

    fn map_surface(
        &mut self,
        size: (i32, i32),
        parent: Option<&ClientWindow>,
        is_modal: bool,
    ) -> ClientWindow {
        let qh: QueueHandle<RescueClient> = self.client.handle();
        let surface = self
            .client
            .data
            .globals
            .compositor
            .as_ref()
            .expect("wl_compositor")
            .create_surface(&qh, ());
        let xdg = self
            .client
            .data
            .globals
            .wm_base()
            .get_xdg_surface(&surface, &qh, ());
        let top = xdg.get_toplevel(&qh, ());
        if let Some(p) = parent {
            top.set_parent(Some(&p.top));
        }
        let role = is_modal.then(|| {
            let role = self
                .client
                .data
                .dialog_mgr
                .as_ref()
                .expect("dialog mgr")
                .get_xdg_dialog(&top, &qh, ());
            role.set_modal();
            role
        });
        surface.commit();
        self.pump();
        let (pool, buffer) = self.client.data.globals.buffer(&qh, c"rescue", size);
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        self.pump();
        let id = self.window_id_for_surface(&surface);
        ClientWindow {
            id,
            surface,
            xdg,
            top,
            role,
            _pool: pool,
            _buffer: buffer,
        }
    }

    fn setup_stashed_parent_on_b(&mut self, parent_ws: u32, other_b_ws: u32) -> ClientWindow {
        self.state.dispatch(Action::SwitchWorkspaceOnOutput {
            output: self.out_b,
            workspace: parent_ws,
        });
        self.state.dispatch(Action::FocusOutput { id: self.out_b });
        let parent = self.map_window((700, 500));
        self.state.dispatch(Action::StashWindow(parent.id));
        self.state.dispatch(Action::SwitchWorkspaceOnOutput {
            output: self.out_b,
            workspace: other_b_ws,
        });
        self.state.dispatch(Action::FocusOutput { id: self.out_a });
        self.state.dispatch(Action::SwitchWorkspaceOnOutput {
            output: self.out_a,
            workspace: 1,
        });
        self.pump();
        settle(&mut self.state);
        assert_eq!(
            (
                self.state.core.is_window_stashed(parent.id),
                self.state
                    .core
                    .window(parent.id)
                    .expect("parent")
                    .workspace_key(),
            ),
            (true, WorkspaceKey::new(self.out_b, parent_ws))
        );
        parent
    }

    fn open_overview_and_close(&mut self, id: WindowId) {
        self.state.dispatch(Action::OpenOverview);
        assert!(self.state.core.is_overview_active());
        assert!(self.state.close_window(id));
        self.pump();
        self.clear_focus_events();
    }

    fn assert_pair_rescued(
        &self,
        parent: &ClientWindow,
        dialog: &ClientWindow,
        expected: RescueExpect,
    ) {
        let actual_b_ws = self.state.core.active_workspace_on(self.out_b);
        let expected_b_ws = if expected.key.output == self.out_a {
            expected.other_b_ws
        } else {
            expected.key.index
        };
        assert_eq!(
            (
                self.state.core.is_overview_active(),
                self.state.core.is_window_stashed(parent.id),
                self.state.core.is_window_stashed(dialog.id),
                self.state
                    .core
                    .window(parent.id)
                    .expect("parent")
                    .workspace_key(),
                self.state
                    .core
                    .window(dialog.id)
                    .expect("dialog")
                    .workspace_key(),
                self.state.core.focused_output(),
                self.state.core.active_workspace_on(expected.key.output),
                actual_b_ws,
                self.state.core.focused_window(),
                self.state.core.is_window_visible(parent.id),
                self.state.core.is_window_visible(dialog.id),
            ),
            (
                false,
                false,
                false,
                expected.key,
                expected.key,
                expected.key.output,
                expected.key.index,
                expected_b_ws,
                Some(dialog.id),
                true,
                true,
            )
        );
        self.assert_focus_delivered_cleanly(parent, dialog);
    }

    fn assert_focus_delivered_cleanly(&self, parent: &ClientWindow, dialog: &ClientWindow) {
        assert_eq!(
            (
                self.client
                    .data
                    .keyboard_enters
                    .contains(&dialog.surface.id()),
                self.client
                    .data
                    .activated_toplevels
                    .contains(&dialog.top.id()),
                self.client
                    .data
                    .keyboard_enters
                    .contains(&parent.surface.id()),
                self.client
                    .data
                    .activated_toplevels
                    .contains(&parent.top.id()),
            ),
            (true, true, false, false),
            "dialog must receive focus/activation without spurious parent focus"
        );
    }

    fn verify_cancel_keeps_parent_reachable(
        &mut self,
        parent: &ClientWindow,
        dialog: ClientWindow,
        expected_key: WorkspaceKey,
    ) {
        self.clear_focus_events();
        dialog.destroy();
        self.pump();
        assert_eq!(
            (
                self.state.core.is_window_stashed(parent.id),
                self.state
                    .core
                    .window(parent.id)
                    .expect("parent")
                    .workspace_key(),
                self.state.core.focused_window(),
                self.client
                    .data
                    .keyboard_enters
                    .contains(&parent.surface.id()),
            ),
            (false, expected_key, Some(parent.id), true)
        );
    }
}

#[test]
fn rescue_early_parent_same_workspace_number_moves_pair_and_handles_cancel() {
    let mut h = RescueHarness::new("kylver-rescue-early-same-ws");
    let parent = h.setup_stashed_parent_on_b(1, 2);
    h.open_overview_and_close(parent.id);

    let dialog = h.map_dialog(Some(&parent), true);
    let dest = WorkspaceKey::new(h.out_a, 1);
    h.assert_pair_rescued(
        &parent,
        &dialog,
        RescueExpect {
            key: dest,
            other_b_ws: 2,
        },
    );
    h.verify_cancel_keeps_parent_reachable(&parent, dialog, dest);
}

#[test]
fn rescue_early_parent_different_workspace_numbers_moves_pair_and_handles_save() {
    let mut h = RescueHarness::new("kylver-rescue-early-diff-ws");
    let parent = h.setup_stashed_parent_on_b(2, 3);
    h.open_overview_and_close(parent.id);

    let dialog = h.map_dialog(Some(&parent), true);
    let dest = WorkspaceKey::new(h.out_a, 1);
    h.assert_pair_rescued(
        &parent,
        &dialog,
        RescueExpect {
            key: dest,
            other_b_ws: 3,
        },
    );

    let dialog_id = dialog.id;
    let parent_id = parent.id;
    dialog.destroy();
    parent.destroy();
    h.pump();
    assert_eq!(
        (
            h.state.core.window(dialog_id).is_none(),
            h.state.core.window(parent_id).is_none(),
            h.state.recent_overview_close_requests.is_empty(),
        ),
        (true, true, true)
    );
}

#[test]
fn rescue_early_non_modal_transient_same_workspace_number() {
    let mut h = RescueHarness::new("kylver-rescue-early-non-modal");
    let parent = h.setup_stashed_parent_on_b(1, 2);
    h.open_overview_and_close(parent.id);

    let dialog = h.map_dialog(Some(&parent), false);
    let dest = WorkspaceKey::new(h.out_a, 1);
    h.assert_pair_rescued(
        &parent,
        &dialog,
        RescueExpect {
            key: dest,
            other_b_ws: 2,
        },
    );
}

#[test]
fn rescue_late_parent_same_and_different_workspace_numbers() {
    for (name, parent_ws, other_b_ws) in [
        ("kylver-rescue-late-same-ws", 1, 2),
        ("kylver-rescue-late-diff-ws", 2, 3),
    ] {
        let mut h = RescueHarness::new(name);
        let parent = h.setup_stashed_parent_on_b(parent_ws, other_b_ws);
        h.open_overview_and_close(parent.id);

        let dialog = h.map_dialog(None, true);
        assert!(h.state.core.is_overview_active());
        assert!(h.state.core.is_window_stashed(parent.id));

        h.clear_focus_events();
        dialog.top.set_parent(Some(&parent.top));
        h.pump();

        let dest = WorkspaceKey::new(h.out_a, 1);
        h.assert_pair_rescued(
            &parent,
            &dialog,
            RescueExpect {
                key: dest,
                other_b_ws,
            },
        );
        h.verify_cancel_keeps_parent_reachable(&parent, dialog, dest);
    }
}

#[test]
fn rescue_already_mapped_dialog_on_other_output_same_workspace_number() {
    let mut h = RescueHarness::new("kylver-rescue-mapped-same-ws");
    let parent = h.setup_stashed_parent_on_b(1, 2);
    h.open_overview_and_close(parent.id);

    let dialog = h.map_dialog(None, true);
    h.state.dispatch(Action::RelocateWindowToWorkspace {
        windows: vec![dialog.id],
        output: Some(h.out_b),
        workspace: 1,
        restore_focus: None,
        restore_fullscreen: Box::new([]),
        restore_last_fullscreen_focus: None,
        restore_maximized: Box::new([]),
        restore_last_maximized_focus: None,
    });
    h.state.pending_toplevel_placement.remove(&dialog.id);
    assert_eq!(
        h.state
            .core
            .window(dialog.id)
            .expect("dialog")
            .workspace_key(),
        WorkspaceKey::new(h.out_b, 1)
    );

    h.clear_focus_events();
    dialog.top.set_parent(Some(&parent.top));
    h.pump();

    let dest = WorkspaceKey::new(h.out_a, 1);
    h.assert_pair_rescued(
        &parent,
        &dialog,
        RescueExpect {
            key: dest,
            other_b_ws: 2,
        },
    );
    h.verify_cancel_keeps_parent_reachable(&parent, dialog, dest);
}

#[test]
fn rescue_non_stashed_parent_pulls_dialog_from_same_ws_number_on_other_output() {
    let mut h = RescueHarness::new("kylver-rescue-non-stashed-same-ws");
    h.state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: h.out_b,
        workspace: 2,
    });
    h.state.dispatch(Action::FocusOutput { id: h.out_b });
    let parent = h.map_window((700, 500));
    h.state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: h.out_b,
        workspace: 3,
    });
    h.state.dispatch(Action::FocusOutput { id: h.out_a });
    h.state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: h.out_a,
        workspace: 2,
    });
    h.pump();
    h.open_overview_and_close(parent.id);

    let dialog = h.map_dialog(None, true);
    assert_eq!(
        h.state
            .core
            .window(dialog.id)
            .expect("dialog")
            .workspace_key(),
        WorkspaceKey::new(h.out_a, 2)
    );

    h.clear_focus_events();
    dialog.top.set_parent(Some(&parent.top));
    h.pump();

    let dest = WorkspaceKey::new(h.out_b, 2);
    h.assert_pair_rescued(
        &parent,
        &dialog,
        RescueExpect {
            key: dest,
            other_b_ws: 3,
        },
    );
    h.verify_cancel_keeps_parent_reachable(&parent, dialog, dest);
}

#[test]
fn rescue_cancelled_overview_and_locked_session_do_not_rescue() {
    let mut h = RescueHarness::new("kylver-rescue-cancel-safety");
    let parent = h.setup_stashed_parent_on_b(1, 2);
    h.open_overview_and_close(parent.id);
    h.state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
    let _dialog = h.map_dialog(Some(&parent), true);
    assert!(
        h.state.core.is_window_stashed(parent.id),
        "cancelling overview before dialog maps must not rescue stashed parent"
    );

    let mut h = RescueHarness::new("kylver-rescue-locked-safety");
    let parent = h.setup_stashed_parent_on_b(1, 2);
    h.open_overview_and_close(parent.id);
    h.state.dispatch(Action::LockSession);
    let dialog = h.map_dialog(Some(&parent), true);
    assert_eq!(
        (
            h.state.core.is_window_stashed(parent.id),
            h.state.core.is_overview_active(),
            h.state.core.focused_window() == Some(dialog.id),
        ),
        (true, false, false)
    );
}

#[test]
fn rescue_with_hidden_child_focuses_parent_instead() {
    let mut h = RescueHarness::new("kylver-rescue-hidden-child-safety");
    let parent = h.setup_stashed_parent_on_b(1, 2);
    h.state.dispatch(Action::FocusOutput { id: h.out_b });
    h.state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: h.out_b,
        workspace: 2,
    });
    let dialog = h.map_dialog(None, false);
    h.state.dispatch(Action::StashWindow(dialog.id));
    h.state.dispatch(Action::FocusOutput { id: h.out_a });
    h.state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: h.out_a,
        workspace: 1,
    });
    h.open_overview_and_close(parent.id);
    dialog.top.set_parent(Some(&parent.top));
    h.pump();

    assert_eq!(
        (
            h.state.core.is_overview_active(),
            h.state.core.is_window_stashed(parent.id),
            h.state.core.is_window_stashed(dialog.id),
            h.state.core.focused_window(),
            h.client.data.keyboard_enters.contains(&parent.surface.id()),
        ),
        (false, false, true, Some(parent.id), true),
        "parent must receive focus when child remains hidden"
    );
}

#[test]
fn rescue_non_stashed_parent_with_hidden_child_and_other_last_focused_focuses_parent() {
    let mut h = RescueHarness::new("kylver-rescue-hidden-child-other-focused");
    h.state.dispatch(Action::FocusOutput { id: h.out_b });
    h.state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: h.out_b,
        workspace: 2,
    });
    let parent = h.map_window((700, 500));
    let other = h.map_window((700, 500));
    let dialog = h.map_dialog(None, false);
    h.state.dispatch(Action::StashWindow(dialog.id));
    h.state.dispatch(Action::FocusWindow { id: other.id });
    h.state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: h.out_b,
        workspace: 3,
    });
    h.state.dispatch(Action::FocusOutput { id: h.out_a });
    h.state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: h.out_a,
        workspace: 1,
    });
    h.pump();
    settle(&mut h.state);

    h.open_overview_and_close(parent.id);
    dialog.top.set_parent(Some(&parent.top));
    h.pump();

    assert_eq!(
        (
            h.state.core.is_overview_active(),
            h.state.core.is_window_stashed(parent.id),
            h.state.core.is_window_stashed(dialog.id),
            h.state.core.focused_output(),
            h.state.core.active_workspace_on(h.out_b),
            h.state.core.focused_window(),
            h.state.core.window(parent.id).expect("parent").activated,
            h.state.core.window(other.id).expect("other").activated,
            h.client.data.keyboard_enters.contains(&parent.surface.id()),
            h.client.data.activated_toplevels.contains(&parent.top.id()),
            h.client.data.keyboard_enters.contains(&other.surface.id()),
            h.client.data.activated_toplevels.contains(&other.top.id()),
        ),
        (
            false,
            false,
            true,
            h.out_b,
            2,
            Some(parent.id),
            true,
            false,
            true,
            true,
            false,
            false,
        ),
        "parent must receive focus and activation instead of last-focused sibling when child stays hidden"
    );
}
