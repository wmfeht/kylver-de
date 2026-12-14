use super::wayland_harness::ConnectedTestClient;
use super::*;

#[test]
fn collect_composited_explicit_sync_points_traverses_window_subsurfaces_and_cursor_without_deadlock()
 {
    use kylver_core::Size;
    use smithay::reexports::wayland_server::Display;

    use crate::state::KylverState;

    let mut display: Display<KylverState> = Display::new().expect("create Display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-drm-syncobj-test".to_owned(),
        Size::new(1920, 1080),
        true,
        None,
        None,
        None,
    )
    .expect("create KylverState");

    let mut client = ConnectedTestClient::connect(&mut display, &mut state);
    let comp = client.state.compositor.as_ref().expect("wl_compositor");
    let subcomp = client
        .state
        .subcompositor
        .as_ref()
        .expect("wl_subcompositor");
    let wm = client.state.wm_base.as_ref().expect("xdg_wm_base");

    let root_surface = comp.create_surface(&client.qh, ());
    let child_surface = comp.create_surface(&client.qh, ());
    let _subsurface = subcomp.get_subsurface(&child_surface, &root_surface, &client.qh, ());
    let xdg_surface = wm.get_xdg_surface(&root_surface, &client.qh, ());
    let _toplevel = xdg_surface.get_toplevel(&client.qh, ());
    child_surface.commit();
    root_surface.commit();
    client.pump(&mut display, &mut state);

    assert_eq!(state.windows.len(), 1);
    let server_surface = state
        .windows
        .values()
        .next()
        .and_then(|win| win.wl_surface())
        .expect("mapped toplevel server WlSurface");
    state.cursor_status = CursorImageStatus::Surface(server_surface);

    // Must traverse window root, child subsurface, and cursor surface without mutex deadlock.
    assert!(collect_composited_explicit_sync_points(&state).is_empty());
}

fn find_window_wl_id(
    state: &crate::state::KylverState,
    title: &str,
) -> smithay::reexports::wayland_server::backend::ObjectId {
    use smithay::reexports::wayland_server::Resource;

    let win = *state
        .windows
        .keys()
        .find(|&&id| state.core.window(id).is_some_and(|w| w.title == title))
        .expect("window");
    state.windows[&win].wl_surface().expect("wl_surface").id()
}

fn inactive_sync_root_membership(
    state: &crate::state::KylverState,
    include_captured: bool,
    a: &smithay::reexports::wayland_server::backend::ObjectId,
    b: &smithay::reexports::wayland_server::backend::ObjectId,
) -> (bool, bool) {
    use smithay::reexports::wayland_server::Resource;

    let ids: Vec<_> = collect_inactive_workspace_explicit_sync_roots(state, include_captured)
        .into_iter()
        .map(|s| s.id())
        .collect();
    (ids.contains(a), ids.contains(b))
}

#[test]
fn drm_inactive_explicit_sync_roots_filter_captured_vs_uncaptured_windows() {
    use kylver_core::{Action, Size};
    use smithay::reexports::wayland_server::Display;

    use crate::state::KylverState;

    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-drm-sync-filter-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init state");

    let mut app = ConnectedTestClient::connect(&mut display, &mut state);
    let (_file, _pool, buf) = app.create_shm_buffer(c"kylver-drm-sync-filter");
    let (_sa, _xa, _ta) = app.create_mapped_toplevel(&buf, "sync-captured");
    let (_sb, _xb, _tb) = app.create_mapped_toplevel(&buf, "sync-uncaptured");
    app.pump(&mut display, &mut state);

    let (wl_a_id, wl_b_id) = (
        find_window_wl_id(&state, "sync-captured"),
        find_window_wl_id(&state, "sync-uncaptured"),
    );

    state.dispatch(Action::SwitchWorkspace(2));
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 1.0, false);
    assert_eq!(
        inactive_sync_root_membership(&state, false, &wl_a_id, &wl_b_id),
        (true, true)
    );

    let mut cap = ConnectedTestClient::connect(&mut display, &mut state);
    let (_src_a, sess_a) = cap.start_toplevel_capture("sync-captured");
    cap.pump(&mut display, &mut state);
    assert_eq!(
        (
            inactive_sync_root_membership(&state, false, &wl_a_id, &wl_b_id),
            inactive_sync_root_membership(&state, true, &wl_a_id, &wl_b_id),
        ),
        ((false, true), (true, true))
    );

    state.dispatch(Action::LockSession);
    let locked = inactive_sync_root_membership(&state, false, &wl_a_id, &wl_b_id);
    state.dispatch(Action::SessionUnlocked);
    sess_a.destroy();
    cap.pump(&mut display, &mut state);
    let after = inactive_sync_root_membership(&state, false, &wl_a_id, &wl_b_id);
    assert_eq!((locked, after), ((true, true), (true, true)));
}
