// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn client_maximize_before_ghost_routing_to_tiled_workspace() {
    check_ghost_maximize("kylver.floating", "kylver.master", false);
}

#[test]
fn client_maximize_before_ghost_routing_to_floating_workspace() {
    check_ghost_maximize("kylver.master", "kylver.floating", false);
}

#[test]
fn client_maximize_before_ghost_geometry_commit_to_tiled_workspace() {
    check_ghost_maximize("kylver.floating", "kylver.master", true);
}

#[test]
fn client_maximize_before_ghost_geometry_commit_to_floating_workspace() {
    check_ghost_maximize("kylver.master", "kylver.floating", true);
}

fn check_ghost_maximize(source: &str, destination: &str, declare_geometry: bool) {
    let (mut display, mut state, mut client) =
        desktop("kylver-ghost-maximize", Size::new(1600, 900));
    state.dispatch(Action::SetWorkspaceLayout(destination.into()));
    state.dispatch(Action::SwitchWorkspace(2));
    state.dispatch(Action::SetWorkspaceLayout(source.into()));
    let app = "org.kylver.Ghost";
    state.record_ghost_launch_affinity(
        (1, app),
        (1, state.core.workspace_output(1)),
        Instant::now(),
    );
    let window = client.shell(5, 6).window();
    window.top.set_maximized();
    if declare_geometry {
        window.xdg.set_window_geometry(0, 0, 640, 480);
        window.surface.commit();
        client.pump(&mut display, &mut state);
    }
    window.top.set_app_id(app.into());
    let id = client.map(&mut display, &mut state, &window);
    let routed = state.core.window(id).expect("ghost window");
    assert_eq!(routed.workspace, 1);
    assert_eq!(state.core.active_workspace(), 2);
    let floating = destination == "kylver.floating";
    assert_eq!(routed.maximized, floating);
    let states = &client.events.last_states;
    let maximized = u32::from(xdg_toplevel::State::Maximized);
    let tiled = u32::from(xdg_toplevel::State::TiledLeft);
    assert_eq!(states.contains(&maximized), floating);
    assert_eq!(states.contains(&tiled), !floating);
    let buffer = commits_and_frames::square_buffer(&client, 640);
    window.surface.attach(Some(&buffer), 0, 0);
    window.surface.commit();
    client.pump(&mut display, &mut state);
    let mapped = state.core.window(id).expect("mapped ghost");
    assert_eq!(mapped.workspace, 1);
    assert_eq!(mapped.maximized, floating);
    assert!(!state.pending_toplevel_placement.contains_key(&id));
}

#[test]
fn late_ghost_affinity_routes_across_outputs_with_same_workspace_number() {
    let (mut display, mut state, mut client) =
        desktop("kylver-ghost-late-cross-output", Size::new(1600, 900));
    let out_a = state.primary_output().expect("out_a").id;
    let out_b = state.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        x: 1600,
        ..state.primary_output_info().expect("summary").clone()
    });
    state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: out_a,
        workspace: 1,
    });
    state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: out_b,
        workspace: 1,
    });
    state.dispatch(Action::FocusOutput { id: out_b });

    let window = client.shell(5, 6).window();
    let id = client.map(&mut display, &mut state, &window);
    assert_eq!(
        state.core.window(id).expect("mapped").workspace_key(),
        kylver_core::WorkspaceKey::new(out_b, 1)
    );

    let app = "org.kylver.LateGhost";
    state.record_ghost_launch_affinity((1, app), (1, out_a), Instant::now());
    window.top.set_app_id(app.into());
    window.surface.commit();
    client.pump(&mut display, &mut state);

    assert_eq!(
        state.core.window(id).expect("routed").workspace_key(),
        kylver_core::WorkspaceKey::new(out_a, 1)
    );
}

#[test]
fn floating_ssd_configure_subtracts_chrome_and_expands_fixed_size_windows() {
    let (mut display, mut state, mut client) =
        desktop("kylver-floating-ssd-size-test", Size::new(1920, 1080));
    state.dispatch(Action::SetAvailableLayouts {
        layouts: vec![
            kylver_core::DEFAULT_LAYOUT_ID.to_owned(),
            kylver_core::FLOATING_LAYOUT_ID.to_owned(),
        ],
        default_layout: kylver_core::FLOATING_LAYOUT_ID.to_owned(),
    });
    let window = client.shell(6, 5).window();
    let win_id = client.map(&mut display, &mut state, &window);
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(100.0, 100.0, 800.0, 600.0),
    });
    client.pump(&mut display, &mut state);

    let insets = crate::ssd_input::desired_window_content_insets(
        &state,
        win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    assert!(
        insets.top > 0.0,
        "floating non-CSD window must reserve FloatingTitlebar top inset"
    );
    let expected_w = (800.0 - insets.left - insets.right).round() as i32;
    let expected_h = (600.0 - insets.top - insets.bottom).round() as i32;
    assert_eq!(
        client.events.last_size,
        (expected_w, expected_h),
        "Wayland floating window must be configured with inner content dimensions"
    );

    // Fixed-size game (`min_size == max_size == 800x600`) must expand outer frame by chrome
    // insets so inner content_rect preserves the full 800x600 without bottom cropping.
    window.top.set_min_size(800, 600);
    window.top.set_max_size(800, 600);
    window.surface.commit();
    client.pump(&mut display, &mut state);

    let outer = state.core.window(win_id).expect("window").desired_pose.rect;
    let content = insets.content_rect(outer);
    assert!(
        (content.width - 800.0).abs() <= 1.0 && (content.height - 600.0).abs() <= 1.0,
        "fixed-size floating window content_rect must stay 800x600, got {}x{} (outer {}x{})",
        content.width,
        content.height,
        outer.width,
        outer.height
    );
    assert_eq!(
        client.events.last_size,
        (800, 600),
        "expanded fixed-size floating window must receive 800x600 configure"
    );
}

fn assert_maximized_content(state: &KylverState, win_id: WindowId, client: &DesktopProtoClient) {
    // Titlebar SSD insets remain reserved on maximized floating windows.
    let insets = crate::ssd_input::desired_window_content_insets(
        state,
        win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    assert!(
        insets.top > 0.0,
        "maximized floating window must retain titlebar inset"
    );
    assert_eq!(
        client.last_size,
        (
            (1600.0 - insets.left - insets.right).round() as i32,
            (864.0 - insets.top - insets.bottom).round() as i32,
        )
    );
}

#[test]
fn wayland_toplevel_maximize_and_unmaximize_configure_state_and_restore_rect() {
    let (mut display, mut state, mut client) =
        desktop("kylver-wayland-maximize-test", Size::new(1600, 900));
    state.dispatch(Action::SetAvailableLayouts {
        layouts: vec![
            kylver_core::DEFAULT_LAYOUT_ID.to_owned(),
            kylver_core::FLOATING_LAYOUT_ID.to_owned(),
        ],
        default_layout: kylver_core::FLOATING_LAYOUT_ID.to_owned(),
    });
    state.dispatch(Action::SetTopInset(36));
    let window = client.shell(6, 6).window();
    let win_id = client.map(&mut display, &mut state, &window);
    let original_rect = Rect::new(180.0, 120.0, 640.0, 420.0);
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: original_rect,
    });
    client.pump(&mut display, &mut state);

    let maximized_state_code = u32::from(xdg_toplevel::State::Maximized);
    assert!(!client.events.last_states.contains(&maximized_state_code));

    // Client requests `xdg_toplevel::set_maximized`.
    let cfg_before = client.events.configure_count;
    window.top.set_maximized();
    client.pump(&mut display, &mut state);

    let win = state.core.window(win_id).expect("win");
    assert!(win.maximized);
    assert_eq!(win.pre_maximize_floating_rect, Some(original_rect));
    assert_eq!(win.desired_pose.rect, Rect::new(0.0, 36.0, 1600.0, 864.0));
    assert!(client.events.configure_count > cfg_before);
    assert!(
        client.events.last_states.contains(&maximized_state_code),
        "xdg_toplevel::configure must advertise State::Maximized"
    );
    assert_maximized_content(&state, win_id, &client.events);

    // Redundant `set_maximized` MUST still send a configure (xdg-shell contract) without
    // clobbering `pre_maximize_floating_rect`.
    let cfg_redundant = client.events.configure_count;
    window.top.set_maximized();
    client.pump(&mut display, &mut state);
    assert!(
        client.events.configure_count > cfg_redundant,
        "redundant maximize_request must still emit xdg_surface::configure"
    );
    assert_eq!(
        state
            .core
            .window(win_id)
            .expect("win")
            .pre_maximize_floating_rect,
        Some(original_rect)
    );

    // Client requests `xdg_toplevel::unset_maximized` -> restores original floating rect.
    let cfg_unmax = client.events.configure_count;
    window.top.unset_maximized();
    client.pump(&mut display, &mut state);

    let restored = state.core.window(win_id).expect("win");
    assert!(!restored.maximized);
    assert_eq!(restored.pre_maximize_floating_rect, None);
    assert_eq!(restored.desired_pose.rect, original_rect);
    assert!(client.events.configure_count > cfg_unmax);
    assert!(
        !client.events.last_states.contains(&maximized_state_code),
        "unmaximized configure must clear State::Maximized"
    );

    // Redundant `unset_maximized` MUST still send a configure.
    let cfg_redundant_unmax = client.events.configure_count;
    window.top.unset_maximized();
    client.pump(&mut display, &mut state);
    assert!(
        client.events.configure_count > cfg_redundant_unmax,
        "redundant unmaximize_request must still emit xdg_surface::configure"
    );
}

fn enter_fullscreen(state: &mut KylverState, win_id: WindowId, is_floating: bool) {
    if is_floating {
        state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(200.0, 100.0, 640.0, 480.0),
        });
    } else if state.core.window(win_id).expect("win").floating {
        state.dispatch(Action::ToggleFloating { id: win_id });
    }
    state.dispatch(Action::FocusWindow { id: win_id });
    state.dispatch(Action::SetFullscreen {
        id: win_id,
        fullscreen: true,
    });
    for _ in 0..120 {
        state.last_tick = state
            .last_tick
            .checked_sub(Duration::from_millis(16))
            .unwrap_or(state.last_tick);
        if !state.tick_animations() {
            break;
        }
    }
}

fn assert_fullscreen(state: &KylverState, id: WindowId) {
    let win = state.core.window(id).expect("fullscreen window");
    assert!(win.fullscreen);
    assert_eq!(win.desired_pose.rect, Rect::new(0.0, 0.0, 1600.0, 900.0));
    assert!((win.desired_pose.opacity - 1.0).abs() < f32::EPSILON);
}

#[test]
fn fullscreen_mod_drag_and_xdg_toplevel_move_request_are_refused() {
    let (mut display, mut state, mut client) = desktop("kylver-fs-move-test", Size::new(1600, 900));
    let seat = client.bind::<WlSeat>(7);
    let window = client.shell(6, 6).window();
    let win_id = client.map(&mut display, &mut state, &window);
    for is_floating in [true, false] {
        enter_fullscreen(&mut state, win_id, is_floating);
        assert_fullscreen(&state, win_id);

        // A. Mod+left-drag must be refused and leave the fullscreen window untouched.
        state.apply_pointer_motion(Point::from((1100.0, 700.0)), 100);
        state.modifiers.logo = true;
        state.apply_pointer_button(0x110, ButtonState::Pressed, 101);
        assert!(
            state.core.active_grab().is_none(),
            "Mod+left-press on fullscreen window (floating={is_floating}) must not start grab"
        );
        state.apply_pointer_motion(Point::from((1250.0, 500.0)), 102);
        assert_fullscreen(&state, win_id);
        state.apply_pointer_button(0x110, ButtonState::Released, 103);
        state.modifiers.logo = false;
        assert_fullscreen(&state, win_id);

        // B. Client `xdg_toplevel.move` and `xdg_toplevel.resize` requests must also be
        //    refused while fullscreen.
        window.top._move(&seat, 1);
        client.pump(&mut display, &mut state);
        assert!(
            state.core.active_grab().is_none(),
            "xdg_toplevel.move on fullscreen window (floating={is_floating}) must not start grab"
        );
        state.apply_pointer_motion(Point::from((900.0, 400.0)), 104);
        assert_fullscreen(&state, win_id);

        window
            .top
            .resize(&seat, 2, client_toplevel::ResizeEdge::BottomRight);
        client.pump(&mut display, &mut state);
        assert!(
            state.core.active_grab().is_none(),
            "xdg_toplevel.resize on fullscreen window (floating={is_floating}) must not start grab"
        );

        state.dispatch(Action::SetFullscreen {
            id: win_id,
            fullscreen: false,
        });
    }
}

#[test]
fn wayland_minimize_before_and_after_initial_commit_restores_on_focus() {
    let (mut display, mut state, mut client) =
        desktop("kylver-wayland-minimize", Size::new(1280, 720));
    let window = client.shell(6, 6).window();
    window.top.set_minimized();
    let id = client.map(&mut display, &mut state, &window);
    assert_eq!(state.core.minimized_window_order(), &[id]);
    assert!(state.focus_window(id));
    assert_eq!(state.core.focused_window(), Some(id));
    window.top.set_minimized();
    client.pump(&mut display, &mut state);
    let windows = state.window_summaries();
    assert!(
        matches!(windows.as_slice(), [w] if w.id == id.0 && w.minimized && !w.stashed && !w.focused)
    );
    assert!(!state.is_window_visible(id));
    assert!(state.core.stashed_window_order().is_empty());
}
