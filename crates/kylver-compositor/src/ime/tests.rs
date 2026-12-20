// SPDX-License-Identifier: MIT

//! Headless Wayland focus, global visibility and parent geometry tests.
mod policy;
mod protocol;
mod wire;

use super::probe::{self, Probe};
use super::{ImeKeyRouting, route_hardware_key_with_ime, sync_text_input_focus};
use crate::{
    focus::FocusTarget,
    state::{ClientState, KylverState},
};
use kylver_core::{Action, Size as CoreSize};
use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
    PanelLayer as ClientPanelLayer, PanelRole as ClientPanelRole,
};
use smithay::{
    backend::input::{KeyState, Keycode},
    input::keyboard::FilterResult,
    reexports::wayland_server::{Display, Resource},
    utils::{Rectangle, SERIAL_COUNTER},
    wayland::{
        input_method::InputMethodHandler, security_context::SecurityContext,
        text_input::TextInputSeat,
    },
};
use std::{os::unix::net::UnixStream, sync::Arc};
fn test_server(name: &str, size: CoreSize) -> (Display<KylverState>, KylverState) {
    let display = Display::new().expect("display");
    let state = KylverState::new(
        display.handle(),
        name.to_owned(),
        size,
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    (display, state)
}

#[test]
fn ime_globals_enforce_sandbox_visibility_boundaries() {
    let (mut display, mut state) = test_server("kylver-ime-sandbox-test", CoreSize::new(1280, 720));
    let mut dh = display.handle();
    // 1. Regular (non-sandboxed) client sees ALL THREE IME globals.
    let (reg_srv, reg_cli) = UnixStream::pair().expect("pair");
    let reg_server_client = dh
        .insert_client(reg_srv, Arc::new(ClientState::default()))
        .expect("insert regular client");
    let regular = Probe::connect(reg_cli, &mut display, &mut state);
    let reg_client = &regular.client;

    assert!(
        reg_client.globals.contains("zwp_text_input_manager_v3"),
        "regular client must see zwp_text_input_manager_v3"
    );
    assert!(
        reg_client.globals.contains("zwp_input_method_manager_v2"),
        "regular client must see zwp_input_method_manager_v2"
    );
    assert!(
        reg_client
            .globals
            .contains("zwp_virtual_keyboard_manager_v1"),
        "regular client must see zwp_virtual_keyboard_manager_v1"
    );

    // 2. Sandboxed client (Flatpak/container via wp_security_context_v1) MUST see
    //    `zwp_text_input_manager_v3`, and MUST NOT see privileged IME/virtual-keyboard globals.
    let ctx = SecurityContext {
        sandbox_engine: Some("flatpak".to_owned()),
        app_id: Some("org.example.SandboxedEditor".to_owned()),
        instance_id: Some("inst-1".to_owned()),
        creator_client_id: reg_server_client.id(),
    };
    let (sbx_srv, sbx_cli) = UnixStream::pair().expect("pair");
    let _sbx_server_client = dh
        .insert_client(sbx_srv, Arc::new(ClientState::sandboxed(ctx)))
        .expect("insert sandboxed client");
    let sandboxed = Probe::connect(sbx_cli, &mut display, &mut state);
    let sbx_client = &sandboxed.client;

    assert!(
        sbx_client.globals.contains("zwp_text_input_manager_v3"),
        "sandboxed client must still see zwp_text_input_manager_v3 for CJK typing"
    );
    assert!(
        !sbx_client.globals.contains("zwp_input_method_manager_v2"),
        "sandboxed client MUST NOT see zwp_input_method_manager_v2"
    );
    assert!(
        !sbx_client
            .globals
            .contains("zwp_virtual_keyboard_manager_v1"),
        "sandboxed client MUST NOT see zwp_virtual_keyboard_manager_v1"
    );
}

fn assert_toplevel_geometry(
    state: &KylverState,
) -> smithay::reexports::wayland_server::protocol::wl_surface::WlSurface {
    let win_id = *state.windows.keys().next().expect("managed toplevel");
    let server_surface = state
        .windows
        .get(&win_id)
        .and_then(crate::xwayland::ManagedWindow::wl_surface)
        .expect("server wl_surface");

    // 1. Parent geometry for managed toplevel matches its SSD-insetted content rect.
    let pose = state.visual_pose(win_id).expect("visual pose");
    let insets = crate::ssd_input::window_content_insets(
        state,
        win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let expected_content = insets.content_rect(pose.rect);
    let resolved = state.parent_geometry(&server_surface);
    assert_eq!(resolved.loc.x, expected_content.x.round() as i32);
    assert_eq!(resolved.loc.y, expected_content.y.round() as i32);
    assert_eq!(resolved.size.w, expected_content.width.round() as i32);
    assert_eq!(resolved.size.h, expected_content.height.round() as i32);
    server_surface
}

fn assert_locked_and_virtual_routing(state: &mut KylverState) {
    // 6. Hardware key routing while locked always falls through to compositor/lock handling.
    let routing = route_hardware_key_with_ime(
        state,
        Keycode::new(38),
        KeyState::Pressed,
        SERIAL_COUNTER.next_serial(),
        100,
        |_, _, _| FilterResult::Intercept(42_u32),
    );
    assert_eq!(routing, ImeKeyRouting::Fallthrough(Some(42)));

    // 7. Hardware key routing during active virtual-keyboard dispatch always falls through.
    let _ = kylver_core::reduce(&mut state.core, Action::SessionUnlocked);
    {
        let _vk_guard = state.ime.enter_virtual_keyboard_dispatch();
        let vk_routing = route_hardware_key_with_ime(
            state,
            Keycode::new(38),
            KeyState::Pressed,
            SERIAL_COUNTER.next_serial(),
            120,
            |_, _, _| FilterResult::Intercept(99_u32),
        );
        assert_eq!(vk_routing, ImeKeyRouting::Fallthrough(Some(99)));
    }
}

#[test]
fn sync_text_input_focus_isolates_lock_screen_and_resolves_toplevel_geometry() {
    let (mut display, mut state) = test_server("kylver-ime-focus-test", CoreSize::new(1440, 900));
    let mut dh = display.handle();
    let (srv, cli) = UnixStream::pair().expect("pair");
    let _server_client = dh
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let mut probe = Probe::connect(cli, &mut display, &mut state);
    let _objects = probe.map_text_input(&mut display, &mut state);
    let server_surface = assert_toplevel_geometry(&state);
    // 2. Simulate an active IME daemon so `sync_text_input_focus` emits wire `enter`/`leave`.
    state.ime.active_input_method_count = 1;
    // Clear any initial focus set by `WlSurface::enter` during toplevel mapping so we test
    // explicit `sync_text_input_focus` transitions cleanly.
    state.seat.text_input().set_focus(None);

    sync_text_input_focus(
        &mut state,
        Some(&FocusTarget::Wayland(server_surface.clone())),
    );
    assert_eq!(
        state.seat.text_input().focus().map(|s| s.id()),
        Some(server_surface.id())
    );
    probe.pump(&mut display, &mut state);
    assert_eq!(probe.client.text_input_entered.len(), 1);

    // 3. Focusing a LockSurface clears text-input focus and sends `leave`.
    sync_text_input_focus(
        &mut state,
        Some(&FocusTarget::LockSurface(server_surface.clone())),
    );
    assert!(state.seat.text_input().focus().is_none());
    probe.pump(&mut display, &mut state);
    assert_eq!(probe.client.text_input_left, 1);

    // 4. Focusing a ShellPanel sets text-input focus when unlocked and sends `enter`.
    sync_text_input_focus(
        &mut state,
        Some(&FocusTarget::ShellPanel(server_surface.clone())),
    );
    assert_eq!(
        state.seat.text_input().focus().map(|s| s.id()),
        Some(server_surface.id())
    );
    probe.pump(&mut display, &mut state);
    assert_eq!(probe.client.text_input_entered.len(), 2);

    // 5. Locking the session forces text-input focus to `None` even if passed a Wayland target,
    //    and emits `leave` to the previously focused probe.client.
    let _ = kylver_core::reduce(&mut state.core, Action::LockSession);
    assert!(state.core.is_locked());
    sync_text_input_focus(&mut state, Some(&FocusTarget::Wayland(server_surface)));
    assert!(
        state.seat.text_input().focus().is_none(),
        "text-input focus MUST be None while session is locked"
    );
    probe.pump(&mut display, &mut state);
    assert_eq!(probe.client.text_input_left, 2);

    assert_locked_and_virtual_routing(&mut state);
}

#[test]
fn parent_geometry_resolves_shell_panel_and_subsurface_offsets() {
    let (mut display, mut state) =
        test_server("kylver-ime-parent-geo-test", CoreSize::new(1440, 900));
    let mut dh = display.handle();
    // Connect a trusted shell client that can create both an xdg_toplevel (+ subsurface)
    // and a privileged `kylver_shell_panel_v1`.
    let (srv, cli) = UnixStream::pair().expect("pair");
    let _server_client = dh
        .insert_client(srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell client");
    let mut probe = Probe::connect(cli, &mut display, &mut state);
    let qh = probe.queue.handle();
    let compositor = probe.client.compositor.clone().expect("wl_compositor");
    let subcompositor = probe
        .client
        .subcompositor
        .clone()
        .expect("wl_subcompositor");
    let wm_base = probe.client.wm_base.clone().expect("xdg_wm_base");
    let shell_mgr = probe
        .client
        .shell_mgr
        .clone()
        .expect("kylver_shell_manager_v1");

    // 1. Create a `kylver_shell_panel_v1` Launcher panel at (120, 48, 600, 420).
    let panel_surface = compositor.create_surface(&qh, ());
    let panel = shell_mgr.create_panel(
        &panel_surface,
        None,
        ClientPanelRole::Launcher,
        ClientPanelLayer::Overlay,
        "launcher:ime-test".to_owned(),
        &qh,
        (),
    );
    panel.set_geometry(120, 48, 600, 420);
    panel.set_visible(1);
    panel_surface.commit();

    // 2. Create a managed `xdg_toplevel` with a child `wl_subsurface` offset by (24, 16).
    let top_surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&top_surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    let sub_surface = compositor.create_surface(&qh, ());
    let subsurface = subcompositor.get_subsurface(&sub_surface, &top_surface, &qh, ());
    subsurface.set_position(24, 16);
    sub_surface.commit();
    top_surface.commit();

    probe.pump(&mut display, &mut state);

    // Verify `parent_geometry` for `kylver_shell_panel_v1`.
    let server_panel_surface = state
        .shell
        .panels()
        .find(|p| p.panel_key == "launcher:ime-test")
        .map(|p| p.surface.clone())
        .expect("registered shell panel");
    assert_eq!(
        state.parent_geometry(&server_panel_surface),
        Rectangle::new((120, 48).into(), (600, 420).into()),
        "IME parent_geometry must return exact output-local geometry for kylver_shell_panel_v1"
    );

    assert_subsurface_offset(&state);
}

fn assert_subsurface_offset(state: &KylverState) {
    // Verify `parent_geometry` accumulates subsurface offsets on top of the toplevel's SSD
    // content rect.
    let win_id = *state.windows.keys().next().expect("managed toplevel");
    let server_top_surface = state
        .windows
        .get(&win_id)
        .and_then(crate::xwayland::ManagedWindow::wl_surface)
        .expect("server toplevel surface");
    let top_geo = state.parent_geometry(&server_top_surface);

    let mut server_child: Option<
        smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    > = None;
    smithay::wayland::compositor::with_surface_tree_downward(
        &server_top_surface,
        (),
        |surf, _, ()| {
            if surf.id() != server_top_surface.id() && server_child.is_none() {
                server_child = Some(surf.clone());
            }
            smithay::wayland::compositor::TraversalAction::DoChildren(())
        },
        |_, _, ()| {},
        |_, _, ()| true,
    );
    let server_child = server_child.expect("child subsurface registered");
    let child_geo = state.parent_geometry(&server_child);
    assert_eq!(child_geo.loc.x, top_geo.loc.x + 24);
    assert_eq!(child_geo.loc.y, top_geo.loc.y + 16);
}

#[test]
fn client_lacking_client_state_is_denied_privileged_ime_and_vk_globals() {
    use smithay::reexports::wayland_server::backend::ClientData;

    struct ForeignClientData;
    impl ClientData for ForeignClientData {}

    let (mut display, mut state) =
        test_server("kylver-ime-foreign-client", CoreSize::new(1280, 720));
    let mut dh = display.handle();
    let (srv, cli) = UnixStream::pair().expect("pair");
    let _foreign = dh
        .insert_client(srv, Arc::new(ForeignClientData))
        .expect("insert foreign client");
    let probe = Probe::connect(cli, &mut display, &mut state);

    assert!(
        probe.client.globals.contains("zwp_text_input_manager_v3"),
        "zwp_text_input_manager_v3 remains visible to non-privileged clients"
    );
    assert!(
        !probe.client.globals.contains("zwp_input_method_manager_v2"),
        "client lacking ClientState MUST NOT see zwp_input_method_manager_v2"
    );
    assert!(
        !probe
            .client
            .globals
            .contains("zwp_virtual_keyboard_manager_v1"),
        "client lacking ClientState MUST NOT see zwp_virtual_keyboard_manager_v1"
    );
}

#[test]
fn resolve_parent_geometry_translates_second_output_to_output_local_coordinates() {
    use kylver_protocol::ipc::OutputSummary;

    let (mut display, mut state) =
        test_server("kylver-ime-multi-output-test", CoreSize::new(1920, 1080));
    let mut dh = display.handle();
    let out2 = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 1920,
        y: 0,
        ..OutputSummary::default()
    });
    state.dispatch(Action::FocusOutput { id: out2 });
    assert_eq!(state.core.focused_output(), out2);

    let (srv, cli) = UnixStream::pair().expect("pair");
    let _c = dh
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let mut probe = Probe::connect(cli, &mut display, &mut state);
    let _top = probe.create_toplevel();
    probe.pump(&mut display, &mut state);

    let win_id = *state.windows.keys().next().expect("second-output window");
    assert_eq!(state.core.output_for_window(win_id), Some(out2));
    let server_surf = state
        .windows
        .get(&win_id)
        .and_then(crate::xwayland::ManagedWindow::wl_surface)
        .expect("server surface");

    let pose = state.visual_pose(win_id).expect("pose");
    let insets = crate::ssd_input::window_content_insets(
        &state,
        win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let global_content = insets.content_rect(pose.rect);
    assert!(
        global_content.x >= 1920.0,
        "window on DP-2 should have global X >= 1920, got {}",
        global_content.x
    );

    let (local_rect, resolved_out) = super::resolve_parent_geometry(&state, &server_surf);
    assert_eq!(resolved_out, out2);
    assert_eq!(local_rect.loc.x, (global_content.x - 1920.0).round() as i32);
    assert_eq!(local_rect.loc.y, global_content.y.round() as i32);
}
