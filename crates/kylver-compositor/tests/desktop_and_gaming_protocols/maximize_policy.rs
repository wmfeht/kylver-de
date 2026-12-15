//! Client `xdg_toplevel.set_maximized` on tiling layouts versus floating workspaces.
//!
//! Tiling layouts decline the request and answer with the tiled slot. Floating workspaces
//! and floating windows still maximize and restore. User `ToggleMaximize` / `SetMaximized`
//! stays available on tiled windows, and a later client `unset_maximized` is honoured.

use super::fixture::{Desktop, Toplevel};
use kylver_core::{Action, Rect, WindowId};
use wayland_protocols::xdg::shell::client::xdg_toplevel;

const TILING_LAYOUTS: [&str; 3] = ["kylver.master", "kylver.dwindle", "kylver.scroll"];

fn maximized_bit() -> u32 {
    u32::from(xdg_toplevel::State::Maximized)
}

fn tiled_bits() -> [u32; 4] {
    [
        u32::from(xdg_toplevel::State::TiledLeft),
        u32::from(xdg_toplevel::State::TiledRight),
        u32::from(xdg_toplevel::State::TiledTop),
        u32::from(xdg_toplevel::State::TiledBottom),
    ]
}

fn map_titled(desktop: &mut Desktop, title: &str, size: (i32, i32)) -> (Toplevel, WindowId) {
    let window = desktop.app.titled(title);
    desktop.map(&window, size);
    let id = desktop.find_window_by_title(title);
    (window, id)
}

fn assert_declined_tiled_configure(desktop: &Desktop, id: WindowId, layout: &str) {
    let states = &desktop.app.client.last_states;
    assert!(
        !states.contains(&maximized_bit()),
        "{layout}: configure must omit Maximized, got {states:?}"
    );
    for bit in tiled_bits() {
        assert!(
            states.contains(&bit),
            "{layout}: configure must advertise tiled state {bit}, got {states:?}"
        );
    }
    let frame = desktop.frame(id);
    let insets = desktop.insets(id);
    let outer_w = (frame.width.round() as i32).max(1);
    let outer_h = (frame.height.round() as i32).max(1);
    let expected = (
        ((outer_w as f32) - insets.left - insets.right).round() as i32,
        ((outer_h as f32) - insets.top - insets.bottom).round() as i32,
    );
    assert!(
        expected.0 > 0 && expected.1 > 0,
        "{layout}: tiled configure must carry a positive size, got {expected:?}"
    );
    assert_eq!(
        desktop.app.client.last_size, expected,
        "{layout}: configure size must match the tiled content slot"
    );
}

pub(super) fn decline_pre_map_on_tiling() {
    for layout in TILING_LAYOUTS {
        let mut desktop = Desktop::with_layout(layout);
        let window = desktop.app.titled("pre-map-tiled");
        let before = desktop.app.client.configure_count;
        window.role.set_maximized();
        desktop.map(&window, (800, 600));
        let id = desktop.find_window_by_title("pre-map-tiled");
        let mapped = desktop.state.core.window(id).expect("mapped window");
        assert!(!mapped.maximized, "{layout}");
        assert!(!mapped.floating, "{layout}");
        assert!(
            desktop.app.client.configure_count > before,
            "{layout}: pre-map set_maximized must still produce a configure"
        );
        assert_declined_tiled_configure(&desktop, id, layout);
    }
}

pub(super) fn decline_post_map_on_tiling() {
    for layout in TILING_LAYOUTS {
        let mut desktop = Desktop::with_layout(layout);
        let (_first, first_id) = map_titled(&mut desktop, "tile-a", (400, 300));
        let (second, second_id) = map_titled(&mut desktop, "tile-b", (400, 300));
        desktop.settle();
        let first_rect = desktop.frame(first_id);
        let second_rect = desktop.frame(second_id);

        let before = desktop.app.client.configure_count;
        second.role.set_maximized();
        desktop.pump();
        assert!(
            desktop.app.client.configure_count > before,
            "{layout}: post-map set_maximized must emit a configure"
        );
        assert!(
            !desktop
                .state
                .core
                .window(second_id)
                .expect("second")
                .maximized,
            "{layout}"
        );
        assert!(
            !desktop
                .state
                .core
                .window(first_id)
                .expect("first")
                .maximized,
            "{layout}"
        );
        assert_eq!(desktop.frame(first_id), first_rect, "{layout}");
        assert_eq!(desktop.frame(second_id), second_rect, "{layout}");
        assert_declined_tiled_configure(&desktop, second_id, layout);

        let redundant = desktop.app.client.configure_count;
        second.role.set_maximized();
        desktop.pump();
        assert!(
            desktop.app.client.configure_count > redundant,
            "{layout}: redundant set_maximized must still emit a configure"
        );
        assert_eq!(desktop.frame(second_id), second_rect, "{layout}");
        assert_declined_tiled_configure(&desktop, second_id, layout);
    }
}

pub(super) fn honor_on_floating_workspace() {
    honor_pre_map_floating();
    honor_post_map_floating();
    honor_floating_window_on_tiling_layout();
}

fn honor_pre_map_floating() {
    let mut desktop = Desktop::with_layout("kylver.floating");
    let window = desktop.app.titled("pre-float");
    let before = desktop.app.client.configure_count;
    window.role.set_maximized();
    desktop.map(&window, (640, 420));
    let id = desktop.find_window_by_title("pre-float");
    let mapped = desktop.state.core.window(id).expect("mapped window");
    assert!(mapped.maximized, "pre-map set_maximized on kylver.floating");
    assert!(desktop.app.client.configure_count > before);
    assert!(desktop.app.client.last_states.contains(&maximized_bit()));
    let saved = mapped
        .pre_maximize_floating_rect
        .expect("saved floating rect");

    window.role.unset_maximized();
    desktop.pump();
    let restored = desktop.state.core.window(id).expect("restored window");
    assert!(!restored.maximized);
    assert!(!desktop.app.client.last_states.contains(&maximized_bit()));
    assert_eq!(restored.desired_pose.rect, saved);
}

fn honor_post_map_floating() {
    let mut desktop = Desktop::with_layout("kylver.floating");
    let (window, id) = map_titled(&mut desktop, "post-float", (640, 420));
    let original = Rect::new(180.0, 120.0, 640.0, 420.0);
    desktop
        .state
        .dispatch(Action::SetFloatingRect { id, rect: original });
    desktop.pump();

    let before = desktop.app.client.configure_count;
    window.role.set_maximized();
    desktop.pump();
    let maximized = desktop.state.core.window(id).expect("maximized window");
    assert!(maximized.maximized);
    assert_eq!(maximized.pre_maximize_floating_rect, Some(original));
    assert!(desktop.app.client.configure_count > before);
    assert!(desktop.app.client.last_states.contains(&maximized_bit()));

    window.role.unset_maximized();
    desktop.pump();
    let restored = desktop.state.core.window(id).expect("restored window");
    assert!(!restored.maximized);
    assert_eq!(restored.pre_maximize_floating_rect, None);
    assert_eq!(restored.desired_pose.rect, original);
    assert!(!desktop.app.client.last_states.contains(&maximized_bit()));
}

fn honor_floating_window_on_tiling_layout() {
    let mut desktop = Desktop::with_layout("kylver.dwindle");
    let (window, id) = map_titled(&mut desktop, "float-on-tile", (500, 360));
    let original = Rect::new(80.0, 64.0, 500.0, 360.0);
    desktop
        .state
        .dispatch(Action::SetFloatingRect { id, rect: original });
    desktop.pump();

    window.role.set_maximized();
    desktop.pump();
    assert!(
        desktop.state.core.window(id).expect("maximized").maximized,
        "floating window on a tiling workspace still honors set_maximized"
    );
    assert!(desktop.app.client.last_states.contains(&maximized_bit()));

    window.role.unset_maximized();
    desktop.pump();
    let restored = desktop.state.core.window(id).expect("restored");
    assert!(!restored.maximized);
    assert_eq!(restored.desired_pose.rect, original);
}

pub(super) fn user_maximize_then_client_unset() {
    let mut desktop = Desktop::with_layout("kylver.master");
    let (window, id) = map_titled(&mut desktop, "user-max", (720, 480));
    desktop.state.dispatch(Action::FocusWindow { id });
    desktop.state.dispatch(Action::ToggleMaximize);
    desktop.pump();
    desktop.settle();
    assert!(
        desktop
            .state
            .core
            .window(id)
            .expect("user maximized")
            .maximized,
        "ToggleMaximize must still maximize a tiled window"
    );
    assert!(desktop.app.client.last_states.contains(&maximized_bit()));
    let maximized_rect = desktop.frame(id);

    let before = desktop.app.client.configure_count;
    window.role.set_maximized();
    desktop.pump();
    assert!(desktop.app.client.configure_count > before);
    assert!(
        desktop
            .state
            .core
            .window(id)
            .expect("still maximized")
            .maximized,
        "client set_maximized must not clear a user maximize"
    );
    assert_eq!(desktop.frame(id), maximized_rect);
    assert!(desktop.app.client.last_states.contains(&maximized_bit()));

    window.role.unset_maximized();
    desktop.pump();
    desktop.settle();
    let restored = desktop.state.core.window(id).expect("restored");
    assert!(
        !restored.maximized,
        "client unset_maximized must clear a user maximize on a tiled window"
    );
    assert_declined_tiled_configure(&desktop, id, "kylver.master");
}

pub(super) fn decline_unmapped_remap_on_tiling() {
    let mut desktop = Desktop::with_layout("kylver.master");
    let window = desktop.app.titled("remap-tiled");
    desktop.map(&window, (640, 480));
    desktop.unmap(&window);

    let before = desktop.app.client.configure_count;
    window.role.set_maximized();
    desktop.pump();
    assert_eq!(
        desktop.app.client.configure_count, before,
        "set_maximized before the remap initial commit must not emit a premature configure"
    );

    desktop.commit(&window);
    assert!(
        desktop.app.client.configure_count > before,
        "initial remap commit must still emit a configure"
    );
    assert!(
        !desktop.app.client.last_states.contains(&maximized_bit()),
        "initial remap configure must not advertise Maximized, got {:?}",
        desktop.app.client.last_states
    );

    desktop.attach(&window, (640, 480));
    let id = desktop.find_window_by_title("remap-tiled");
    let remapped = desktop.state.core.window(id).expect("remapped window");
    assert!(!remapped.maximized);
    assert!(!remapped.floating);
    assert_declined_tiled_configure(&desktop, id, "kylver.master");
}
