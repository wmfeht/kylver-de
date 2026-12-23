// SPDX-License-Identifier: MIT

use super::*;
use crate::{state::window_scene::WindowKind, xwayland::XWaylandHost};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::x11rb::{
    self, COPY_FROM_PARENT,
    connection::Connection,
    protocol::xproto::{ConnectionExt, CreateWindowAux, WindowClass},
};

fn pump_until(
    display: &mut Display<KylverState>,
    host: &mut XWaylandHost,
    state: &mut KylverState,
    ready: impl Fn(&KylverState) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready(state) {
        assert!(Instant::now() < deadline, "private XWayland timed out");
        display.dispatch_clients(state).expect("dispatch");
        host.dispatch(state);
        display.flush_clients().expect("flush");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn broker_window_xwayland_requires_current_server_and_both_associations() -> anyhow::Result<()> {
    if !std::path::Path::new("/usr/bin/Xwayland").exists() {
        return Ok(());
    }
    let (mut display, mut state) = test_state("window-binding", Size::new(1280, 720));
    state.headless_mode = true;
    let mut host = XWaylandHost::start(&mut state)?;
    pump_until(&mut display, &mut host, &mut state, |s| {
        s.xwayland_display.is_some()
    });
    let name = state.xwayland_display.as_deref().expect("private display");
    let (conn, screen) = x11rb::connect(Some(name))?;
    let xid = conn.generate_id()?;
    conn.create_window(
        0,
        xid,
        conn.setup().roots[screen].root,
        0,
        0,
        480,
        320,
        0,
        WindowClass::INPUT_OUTPUT,
        COPY_FROM_PARENT,
        &CreateWindowAux::default(),
    )?;
    conn.map_window(xid)?;
    conn.flush()?;
    pump_until(&mut display, &mut host, &mut state, |s| {
        s.x11_to_window
            .get(&xid)
            .and_then(|id| s.windows.get(id))
            .and_then(ManagedWindow::wl_surface)
            .is_some()
    });
    let id = state.x11_to_window[&xid];
    state.dispatch(Action::FocusWindow { id });
    let now = state.last_tick;
    for frame in 1..=120 {
        state.tick_animations_at(now + Duration::from_millis(16 * frame));
    }
    let output = state.core.output_for_window(id).expect("output");
    assert!(
        state
            .focused_inspection_window(output, WindowKind::Native)
            .is_none()
    );
    let target = state
        .focused_inspection_window(output, WindowKind::Xwayland)
        .expect("mapped XWayland");
    let surface = state.windows[&id].wl_surface().expect("associated").id();
    assert_eq!(state.surface_to_window.remove(&surface), Some(id));
    assert!(!target.current(&state));
    state.surface_to_window.insert(surface, id);
    assert_eq!(state.x11_to_window.remove(&xid), Some(id));
    assert!(!target.current(&state));
    state.x11_to_window.insert(xid, id);
    let client = state.xwayland_client.take();
    assert!(!target.current(&state));
    state.xwayland_client = client;
    let xwm = state.xwm.take();
    assert!(!target.current(&state));
    state.xwm = xwm;
    assert!(target.current(&state));
    host.shutdown(&mut state);
    Ok(())
}
