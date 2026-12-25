// SPDX-License-Identifier: MIT

//! Exercise XWM requests against a private headless XWayland server.
mod common;

use std::time::{Duration, Instant};

use kylver_compositor::{state::KylverState, xwayland::XWaylandHost};
use kylver_core::{Action, CloseOverviewMode, Rect, Size};
use smithay::{
    reexports::{
        wayland_server::Display,
        x11rb::{
            self, COPY_FROM_PARENT,
            connection::Connection,
            protocol::xproto::{
                ClientMessageEvent, ConfigureWindowAux, ConnectionExt, CreateWindowAux, EventMask,
                WindowClass,
            },
        },
    },
    xwayland::xwm::{Atoms, XwmHandler},
};

fn pump_until(
    display: &mut Display<KylverState>,
    host: &mut XWaylandHost,
    state: &mut KylverState,
    ready: impl Fn(&KylverState) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready(state) {
        assert!(Instant::now() < deadline, "headless XWayland timed out");
        display.dispatch_clients(state).expect("dispatch");
        host.dispatch(state);
        display.flush_clients().expect("flush");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn map_requesting_maximize(conn: &impl Connection, root: u32) -> anyhow::Result<u32> {
    let window = conn.generate_id()?;
    conn.create_window(
        0,
        window,
        root,
        0,
        0,
        480,
        320,
        0,
        WindowClass::INPUT_OUTPUT,
        COPY_FROM_PARENT,
        &CreateWindowAux::default(),
    )?;
    request_maximize(conn, root, window)?;
    conn.map_window(window)?;
    conn.flush()?;
    Ok(window)
}

fn request_maximize(conn: &impl Connection, root: u32, window: u32) -> anyhow::Result<()> {
    let atoms = Atoms::new(conn)?.reply()?;
    let request = ClientMessageEvent::new(
        32,
        window,
        atoms._NET_WM_STATE,
        [
            1,
            atoms._NET_WM_STATE_MAXIMIZED_HORZ,
            atoms._NET_WM_STATE_MAXIMIZED_VERT,
            1,
            0,
        ],
    );
    conn.send_event(false, root, EventMask::SUBSTRUCTURE_REDIRECT, request)?;
    conn.flush()?;
    Ok(())
}

fn private_xwayland() -> anyhow::Result<(
    Display<KylverState>,
    XWaylandHost,
    KylverState,
    Option<tempfile::TempDir>,
)> {
    let mut display = Display::new()?;
    let (mut state, _tmp) = common::TestConfig::new().new_state(
        display.handle(),
        "x11-maximize".into(),
        Size::new(1280, 720),
    )?;
    state.headless_mode = true;
    let mut host = XWaylandHost::start(&mut state)?;
    pump_until(&mut display, &mut host, &mut state, |s| {
        s.xwayland_display.is_some()
    });
    Ok((display, host, state, _tmp))
}

#[test]
fn x11_client_maximize_respects_placement_and_user_actions() -> anyhow::Result<()> {
    if !std::path::Path::new("/usr/bin/Xwayland").exists() {
        return Ok(());
    }
    let (mut display, mut host, mut state, _tmp) = private_xwayland()?;
    let name = state.xwayland_display.as_deref().expect("private display");
    let (conn, screen) = x11rb::connect(Some(name))?;
    let root = conn.setup().roots[screen].root;
    for layout in ["kylver.master", "kylver.floating"] {
        state.dispatch(Action::SetWorkspaceLayout(layout.into()));
        let window = map_requesting_maximize(&conn, root)?;
        pump_until(&mut display, &mut host, &mut state, |s| {
            s.x11_to_window.contains_key(&window)
        });
        let id = state.x11_to_window[&window];
        let surface = state.windows[&id].as_x11().expect("X11").clone();
        let xwm = surface.xwm_id().expect("managed");
        let floating = layout == "kylver.floating";
        assert_eq!(state.core.window(id).expect("mapped").maximized, floating);
        assert_eq!(surface.is_maximized(), floating);
        state.unmaximize_request(xwm, surface.clone());
        state.maximize_request(xwm, surface.clone());
        assert_eq!(
            state.core.window(id).expect("requested").maximized,
            floating
        );
        assert_eq!(surface.is_maximized(), floating);
        if !floating {
            state.dispatch(Action::ToggleMaximize);
            assert!(surface.is_maximized());
        }
        // A hidden window still belongs to its own workspace and needs correct X11 state.
        state.dispatch(Action::SwitchWorkspace(2));
        state.unmaximize_request(xwm, surface.clone());
        assert!(!state.core.window(id).expect("restored").maximized);
        assert!(!state.core.window(id).expect("hidden").configured_maximized);
        assert!(!surface.is_maximized());
        state.dispatch(Action::SwitchWorkspace(1));
    }
    host.shutdown(&mut state);
    Ok(())
}

#[test]
fn x11_client_maximize_after_overview_cancel_accepts_another_add() -> anyhow::Result<()> {
    if !std::path::Path::new("/usr/bin/Xwayland").exists() {
        return Ok(());
    }
    let (mut display, mut host, mut state, _tmp) = private_xwayland()?;
    let name = state.xwayland_display.as_deref().expect("private display");
    let (conn, screen) = x11rb::connect(Some(name))?;
    let root = conn.setup().roots[screen].root;
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    let window = map_requesting_maximize(&conn, root)?;
    pump_until(&mut display, &mut host, &mut state, |s| {
        s.x11_to_window.contains_key(&window)
    });
    let id = state.x11_to_window[&window];
    let surface = state.windows[&id].as_x11().expect("X11").clone();
    let rect = Rect::new(150.0, 80.0, 640.0, 480.0);
    state.dispatch(Action::SetFloatingRect { id, rect });
    let peer = map_requesting_maximize(&conn, root)?;
    pump_until(&mut display, &mut host, &mut state, |s| {
        s.x11_to_window.contains_key(&peer)
    });
    let focused = state.x11_to_window[&peer];
    assert_eq!(state.core.focused_window(), Some(focused));
    assert!(!state.core.window(focused).expect("tiled peer").floating);
    state.dispatch(Action::OpenOverview);
    request_maximize(&conn, root, window)?;
    pump_until(&mut display, &mut host, &mut state, |s| {
        s.core.window(id).expect("floating").maximized
    });
    assert!(surface.is_maximized());
    let advertised = state.core.window(id).expect("overview");
    assert!(advertised.configured_maximized);
    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
    let restored = state.core.window(id).expect("restored");
    assert_eq!(state.core.focused_window(), Some(focused));
    assert_eq!(restored.desired_pose.rect, rect);
    assert!(!restored.maximized);
    assert!(!surface.is_maximized());
    assert!(!restored.configured_maximized);
    request_maximize(&conn, root, window)?;
    pump_until(&mut display, &mut host, &mut state, |s| {
        s.core.window(id).expect("new ADD").maximized
    });
    assert!(surface.is_maximized());
    host.shutdown(&mut state);
    Ok(())
}

#[test]
fn x11_override_redirect_popup_invalidates_scene() -> anyhow::Result<()> {
    if !std::path::Path::new("/usr/bin/Xwayland").exists() {
        return Ok(());
    }
    let (mut display, mut host, mut state, _tmp) = private_xwayland()?;
    let name = state.xwayland_display.as_deref().expect("private display");
    let (conn, screen) = x11rb::connect(Some(name))?;
    let window = conn.generate_id()?;
    conn.create_window(
        0,
        window,
        conn.setup().roots[screen].root,
        0,
        0,
        240,
        180,
        0,
        WindowClass::INPUT_OUTPUT,
        COPY_FROM_PARENT,
        &CreateWindowAux::default().override_redirect(1),
    )?;
    let initial = state.public_compositor_snapshot().structural_revision;
    conn.map_window(window)?;
    conn.flush()?;
    pump_until(&mut display, &mut host, &mut state, |s| {
        s.override_redirect_windows
            .iter()
            .any(|w| w.window_id() == window && w.wl_surface().is_some())
    });
    let mapped = state.public_compositor_snapshot().structural_revision;
    assert!(mapped > initial);

    conn.configure_window(window, &ConfigureWindowAux::default().x(100))?;
    conn.flush()?;
    pump_until(&mut display, &mut host, &mut state, |s| {
        s.override_redirect_windows
            .iter()
            .any(|w| w.window_id() == window && w.geometry().loc.x == 100)
    });
    let moved = state.public_compositor_snapshot().structural_revision;
    assert!(moved > mapped);

    conn.unmap_window(window)?;
    conn.flush()?;
    pump_until(&mut display, &mut host, &mut state, |s| {
        s.override_redirect_windows
            .iter()
            .all(|w| w.window_id() != window)
    });
    assert!(state.public_compositor_snapshot().structural_revision > moved);
    host.shutdown(&mut state);
    Ok(())
}
