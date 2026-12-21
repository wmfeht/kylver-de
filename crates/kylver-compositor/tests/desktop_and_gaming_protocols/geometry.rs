// SPDX-License-Identifier: MIT

//! XDG geometry clamping with CSD and synchronized subsurfaces.
use super::fixture::{Desktop, Toplevel};
use kylver_compositor::state::{effective_window_geometry, window_geometry_offset};
use kylver_core::{Action, Size, WindowId};

pub(super) fn clamp_root(float_before_commit: bool) {
    let mut desktop = Desktop::with_layout("kylver.dwindle");
    let win = desktop.app.titled("issue-164-clamped");
    desktop.commit(&win);
    let win_id = desktop.find_window_by_title("issue-164-clamped");

    if float_before_commit {
        desktop
            .state
            .dispatch(Action::ToggleFloating { id: win_id });
        desktop.pump();
    }

    // Attach 300x200 buffer, declare geometry (0, -50, 300, 250) and min = max = 300x250.
    win.xdg.set_window_geometry(0, -50, 300, 250);
    win.role.set_min_size(300, 250);
    win.role.set_max_size(300, 250);
    desktop.attach(&win, (300, 200));

    if !float_before_commit {
        assert!(
            desktop.state.core.window(win_id).expect("win").floating,
            "fixed-size window must auto-float on commit"
        );
        // Toggle back to tiled, then floating again to verify floating transition pre-syncs
        // floating SSD insets and frame/configure at the clamped 300x200 content size.
        desktop
            .state
            .dispatch(Action::ToggleFloating { id: win_id });
        desktop.pump();
        desktop
            .state
            .dispatch(Action::ToggleFloating { id: win_id });
        desktop.pump();
    }

    let wl_surface = desktop.server_surface(win_id);
    let eff_geo = effective_window_geometry(&wl_surface, None).expect("effective geometry");
    assert_eq!(
        (eff_geo.loc.x, eff_geo.loc.y, eff_geo.size.w, eff_geo.size.h),
        (0, 0, 300, 200),
        "float_before={float_before_commit}: effective geometry must clamp (0,-50,300,250) to (0,0,300,200)"
    );
    assert_eq!(
        window_geometry_offset(&wl_surface),
        (0, 0).into(),
        "float_before={float_before_commit}: clamped window_geometry_offset must be (0, 0)"
    );

    assert_clamped_frame(&desktop, win_id, float_before_commit);
    let last_cfg = desktop.app.last_configure(&win).expect("configure");
    assert_eq!(
        last_cfg,
        (300, 200),
        "float_before={float_before_commit}: configure must match clamped 300x200 content"
    );
}

fn assert_clamped_frame(desktop: &Desktop, win_id: WindowId, float_before_commit: bool) {
    let win = desktop.state.core.window(win_id).expect("win");
    assert_eq!(win.committed_size, Size::new(300, 200));
    let insets = desktop.insets(win_id);
    let expected_w = 300.0 + insets.left + insets.right;
    let expected_h = 200.0 + insets.top + insets.bottom;
    assert_eq!(
        win.desired_pose.rect.width, expected_w,
        "float_before={float_before_commit}: floating frame width must match clamped 300 + chrome"
    );
    assert_eq!(
        win.desired_pose.rect.height, expected_h,
        "float_before={float_before_commit}: floating frame height must match clamped 200 + chrome"
    );
}

pub(super) fn preserve_shadows_and_subsurfaces() {
    let mut desktop = Desktop::with_layout("kylver.floating");
    let qh = desktop.app.queue.handle();
    let subcomp = desktop
        .app
        .client
        .subcompositor
        .clone()
        .expect("wl_subcompositor");

    let _csd = map_csd(&mut desktop);
    // 2b. Negative-offset subsurface at (0, -30) with size 300x30 above 300x200 root surface:
    //     set_window_geometry(0, -50, 300, 250) clamps to (0, -30, 300, 230).
    let sub_window = desktop.app.titled("issue-164-subsurface");
    desktop.commit(&sub_window);
    let child_surf = desktop
        .app
        .client
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&qh, ());
    let child_sub = subcomp.get_subsurface(&child_surf, &sub_window.surface, &qh, ());
    child_sub.set_position(0, -30);
    let child_buf = desktop.app.attach_solid_shm(&child_surf, (300, 30));
    sub_window.xdg.set_window_geometry(0, -50, 300, 250);
    let root_buf = desktop
        .app
        .attach_solid_shm(&sub_window.surface, (300, 200));
    desktop.pump();
    let sub_id = desktop.find_window_by_title("issue-164-subsurface");
    let sub_wl = desktop.server_surface(sub_id);
    let sub_geo = effective_window_geometry(&sub_wl, None).expect("sub effective geo");
    assert_eq!(
        (sub_geo.loc.x, sub_geo.loc.y, sub_geo.size.w, sub_geo.size.h),
        (0, -30, 300, 230),
        "subsurface extending to y=-30 must be included in surface tree bounding box"
    );
    assert_eq!(window_geometry_offset(&sub_wl), (0, -30).into());
    assert_eq!(
        desktop
            .state
            .core
            .window(sub_id)
            .expect("sub win")
            .committed_size,
        Size::new(300, 230)
    );

    // Destroying already-committed `wl_buffer` objects under `track_renderer_buffers == false`
    // must keep both the root surface and subsurface mapped via `CachedSurfaceBufferSize`.
    child_buf.destroy();
    root_buf.destroy();
    desktop.pump();
    let sub_geo_after_destroy =
        effective_window_geometry(&sub_wl, None).expect("effective geo after wl_buffer.destroy");
    assert_eq!(
        (
            sub_geo_after_destroy.loc.x,
            sub_geo_after_destroy.loc.y,
            sub_geo_after_destroy.size.w,
            sub_geo_after_destroy.size.h
        ),
        (0, -30, 300, 230),
        "destroying committed wl_buffers in headless mode must not drop mapped surface bounds"
    );
    assert_eq!(window_geometry_offset(&sub_wl), (0, -30).into());
}

fn map_csd(desktop: &mut Desktop) -> Toplevel {
    // 2a. Positive CSD geometry inside 400x300 root buffer.
    let csd_window = desktop.app.titled("issue-164-csd");
    desktop.commit(&csd_window);
    csd_window.xdg.set_window_geometry(20, 20, 360, 260);
    desktop.attach(&csd_window, (400, 300));
    let csd_id = desktop.find_window_by_title("issue-164-csd");
    let csd_wl = desktop.server_surface(csd_id);
    let csd_geo = effective_window_geometry(&csd_wl, None).expect("csd effective geo");
    assert_eq!(
        (csd_geo.loc.x, csd_geo.loc.y, csd_geo.size.w, csd_geo.size.h),
        (20, 20, 360, 260)
    );
    assert_eq!(window_geometry_offset(&csd_wl), (20, 20).into());
    assert_eq!(
        desktop
            .state
            .core
            .window(csd_id)
            .expect("csd win")
            .committed_size,
        Size::new(360, 260)
    );
    csd_window
}
