// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn floating_focus_leaves_background_tiled_strip_untouched_and_resizes_floating_window() {
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2, 3]);

    // Float window 3; it stays focused above the tiled strip of columns [1] and [2].
    layout.apply(Action::ToggleFloating { id: WindowId(3) });
    assert!(layout.window(WindowId(3)).floating);
    assert_eq!(layout.state.focused_window(), Some(WindowId(3)));

    let w1_before = layout.pose(1).clone();
    let w2_before = layout.pose(2).clone();
    let floating = layout.rect(3);
    let order_before = layout.order(1);
    assert_half_columns(&w1_before, &w2_before);

    assert_eq!(order_before, [1, 2].map(WindowId));

    let background = Background {
        first: w1_before,
        second: w2_before,
        order: order_before,
    };
    check_column_commands_declined(&mut layout, &background);
    check_background_cannot_move(&mut layout, &background);
    check_floating_resize(&mut layout, &background, floating);

    // Workspace-level and explicit strip-focus commands still work while a floating window
    // is focused.
    let center_args = text_arg("mode", "always");

    let center_fx = layout
        .reg
        .on_command(
            1,
            "set_center_focused_column",
            &center_args,
            &layout.state.layout_input_for_workspace(1),
        )
        .expect("set_center_focused_column must not error");
    assert!(center_fx.handled);

    layout.command("focus_column_first");
    assert_eq!(layout.state.focused_window(), Some(WindowId(1)));
    assert_eq!(layout.rect(1).width, 943.0);

    // Once focus is back on tiled window 1, scroll column commands and resize work as normal.
    layout.command("maximize_column");
    assert_eq!(layout.rect(1).width, 1896.0);
    layout.resize(-100.0, 0.0);
    assert_eq!(layout.rect(1).width, 1796.0);
}

#[test]
fn only_floating_window_on_workspace_rejects_column_commands_and_allows_resize() {
    let mut layout = Layout::scroll();
    layout.add(1);
    layout.apply(Action::ToggleFloating { id: WindowId(1) });
    assert!(layout.window(WindowId(1)).floating);
    assert_eq!(layout.state.focused_window(), Some(WindowId(1)));
    assert!(layout.order(1).is_empty());

    let before = layout.rect(1);
    for command in [
        "maximize_column",
        "consume_or_expel_right",
        "switch_preset_column_width",
        "center_column",
    ] {
        let fx = layout
            .reg
            .on_command(
                1,
                command,
                &BTreeMap::new(),
                &layout.state.layout_input_for_workspace(1),
            )
            .expect("on_command must not error");
        assert!(
            !fx.handled,
            "`{command}` must return handled = false when only a floating window exists"
        );
    }

    layout.resize(80.0, -40.0);
    assert!((layout.rect(1).width - (before.width + 80.0)).abs() <= 1.0);
    assert!((layout.rect(1).height - (before.height - 40.0)).abs() <= 1.0);
}

#[test]
fn floating_focus_direction_navigates_floating_windows_without_touching_tiled_strip_or_switching_workspace()
 {
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2, 3, 4]);

    // Float windows 3 (left) and 4 (right) above tiled columns [1] and [2], with window 3 focused.
    float_pair(&mut layout, 3, 4);

    for id in [1, 2] {
        assert!(!layout.window(WindowId(id)).floating);
    }
    for id in [3, 4] {
        assert!(layout.window(WindowId(id)).floating);
    }

    assert_eq!(layout.state.focused_window(), Some(WindowId(3)));
    assert_eq!(layout.state.active_workspace(), 1);

    let w1_before = layout.pose(1).clone();
    let w2_before = layout.pose(2).clone();
    let order_before = layout.order(1);
    assert_eq!(order_before, [1, 2].map(WindowId));

    let background = Background {
        first: w1_before,
        second: w2_before,
        order: order_before,
    };
    check_directional_fallback(&mut layout, &background);
    check_horizontal_navigation(&mut layout, &background);
    check_vertical_navigation(&mut layout, &background);

    // Once focus returns to the tiled strip, normal scroll directional focus and workspace-edge
    // switching still work as before.
    layout.focus(2);
    layout.apply(Action::FocusDirection(Direction::Left));
    assert_eq!(layout.state.focused_window(), Some(WindowId(1)));
    layout.apply(Action::FocusDirection(Direction::Right));
    assert_eq!(layout.state.focused_window(), Some(WindowId(2)));
    layout.apply(Action::FocusDirection(Direction::Down));
    assert_eq!(layout.state.active_workspace(), 2);
}

#[test]
fn only_floating_windows_on_workspace_focus_direction_navigates_between_them() {
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2]);

    float_pair(&mut layout, 1, 2);

    for id in [1, 2] {
        assert!(layout.window(WindowId(id)).floating);
    }

    assert!(layout.order(1).is_empty());
    assert_eq!(layout.state.focused_window(), Some(WindowId(1)));

    // Scroll layout declines FocusDirection even when `#state.columns == 0` because a floating
    // window is focused.
    for dir in DIRECTIONS {
        let fx = layout
            .reg
            .on_event(
                1,
                &LayoutEvent::FocusDirection { dir },
                &layout.state.layout_input_for_workspace(1),
            )
            .expect("focus_direction must not error");
        assert!(
            !fx.handled,
            "scroll layout must return handled = false for FocusDirection({dir:?}) on floating-only workspace"
        );
        assert_eq!(fx.switch_workspace, None);
    }

    // Repro bullet 4: Right moves focus from floating window 1 to floating window 2.
    layout.apply(Action::FocusDirection(Direction::Right));
    assert_eq!(layout.state.focused_window(), Some(WindowId(2)));
    assert_eq!(layout.state.active_workspace(), 1);

    // Left moves focus back from floating window 2 to floating window 1.
    layout.apply(Action::FocusDirection(Direction::Left));
    assert_eq!(layout.state.focused_window(), Some(WindowId(1)));
    assert_eq!(layout.state.active_workspace(), 1);

    // Down / Up do not switch workspaces while floating windows are focused.
    layout.apply(Action::FocusDirection(Direction::Down));
    layout.assert_focus_on(1, WindowId(1));
    layout.apply(Action::FocusDirection(Direction::Up));
    layout.assert_focus_on(1, WindowId(1));

    // On a genuinely empty workspace (no tiled or floating windows), Down still switches workspace.
    layout.apply(Action::SwitchWorkspace(2));
    assert_eq!(layout.state.active_workspace(), 2);
    assert_eq!(layout.state.focused_window(), None);
    layout.apply(Action::FocusDirection(Direction::Down));
    assert_eq!(layout.state.active_workspace(), 3);
}

#[test]
fn toggle_floating_on_scrolled_off_column_clamps_into_owning_output() {
    let mut layout = Layout::scroll();
    layout.apply(Action::SetTopInset(36));
    layout.add_windows(1..=4);

    // With 4 half-width columns focused on column 4, column 1 is scrolled completely off-screen left.
    let col1_before = layout.rect(1);
    assert!(
        col1_before.x + col1_before.width <= 0.0,
        "expected column 1 to be scrolled off-screen before ToggleFloating, got {col1_before:?}"
    );

    let floated1 = float_column(&mut layout, 1);

    assert!(
        floated1.x >= 0.0
            && floated1.x + floated1.width <= 1920.0
            && floated1.y >= 36.0
            && floated1.y + floated1.height <= 1080.0,
        "floating a scrolled-off column must land inside primary usable area [0..1920]x[36..1080], got {floated1:?}"
    );

    // Repeat on a non-origin secondary output at (1920, 0, 1920, 1080) with top inset=36.
    layout.add_right_output(kylver_core::OutputInsets::new(36, 0, 0, 0));

    layout.apply(Action::FocusOutput {
        id: kylver_core::OutputId(2),
    });
    layout.add_windows(11..=14);

    let col11_before = layout.rect(11);
    assert!(
        col11_before.x + col11_before.width <= 1920.0,
        "expected output 2 column 11 to be scrolled left of output 2, got {col11_before:?}"
    );

    let floated11 = float_column(&mut layout, 11);

    assert!(
        floated11.x >= 1920.0
            && floated11.x + floated11.width <= 3840.0
            && floated11.y >= 36.0
            && floated11.y + floated11.height <= 1080.0,
        "floating a scrolled-off column on output 2 must land inside output 2 [1920..3840]x[36..1080], got {floated11:?}"
    );
}

struct Background {
    first: WindowPose,
    second: WindowPose,
    order: Vec<WindowId>,
}

impl Background {
    fn assert_poses(&self, layout: &Layout) {
        assert_eq!(layout.pose(1), &self.first);
        assert_eq!(layout.pose(2), &self.second);
    }

    fn assert_focus_and_order(&self, layout: &mut Layout) {
        layout.assert_workspace(&[1, 2], 1);
        layout.assert_focus_on(1, WindowId(3));
        assert_eq!(layout.order(1), self.order);
    }
}

const DIRECTIONS: [Direction; 4] = [
    Direction::Left,
    Direction::Right,
    Direction::Up,
    Direction::Down,
];

fn assert_half_columns(w1_before: &WindowPose, w2_before: &WindowPose) {
    assert_eq!(w1_before.rect.width, 943.0);
    assert_eq!(w2_before.rect.width, 943.0);
    assert_ne!(w1_before.rect.x, w2_before.rect.x);
}

fn column_commands() -> Vec<(&'static str, Args)> {
    vec![
        ("consume_or_expel_right", Args::new()),
        ("consume_or_expel_left", Args::new()),
        ("consume_window_into_column", Args::new()),
        ("expel_window_from_column", Args::new()),
        ("maximize_column", Args::new()),
        ("expand_column_to_available_width", Args::new()),
        ("toggle_maximize_window_to_edges", Args::new()),
        ("switch_preset_column_width", Args::new()),
        ("set_column_width", text_arg("spec", "1000px")),
        ("switch_preset_window_height", Args::new()),
        ("reset_window_height", Args::new()),
        ("set_window_height", text_arg("spec", "400px")),
        ("toggle_column_tabbed_display", Args::new()),
        ("center_column", Args::new()),
        ("center_visible_columns", Args::new()),
        ("move_column_to_first", Args::new()),
        ("move_column_to_last", Args::new()),
        (
            "move_column_to_index",
            Args::from([("index".to_owned(), LayoutValue::Int(2))]),
        ),
        (
            "move_column_to_workspace",
            Args::from([("target".to_owned(), LayoutValue::Int(2))]),
        ),
    ]
}

fn check_column_commands_declined(layout: &mut Layout, background: &Background) {
    // Focused-column and focused-window commands must return `handled = false` and must NOT
    // mutate background tiled columns or camera when a floating window is focused.
    for (command, args) in column_commands() {
        let input = layout.state.layout_input_for_workspace(1);
        let fx = layout
            .reg
            .on_command(1, command, &args, &input)
            .expect("on_command must not error");
        assert!(
            !fx.handled,
            "command `{command}` must return handled = false when a floating window is focused"
        );
        layout.command_with(command, args);
        assert_eq!(
            layout.pose(1),
            &background.first,
            "command `{command}` must not mutate tiled window 1"
        );
        assert_eq!(
            layout.pose(2),
            &background.second,
            "command `{command}` must not mutate tiled window 2"
        );
        background.assert_focus_and_order(layout);
    }
}

fn check_background_cannot_move(layout: &mut Layout, background: &Background) {
    // `MoveDirection` and `Mod+Ctrl+Scroll` must not swap or move background tiled columns.
    for dir in DIRECTIONS {
        layout.apply(Action::MoveDirection(dir));
        background.assert_poses(layout);
        background.assert_focus_and_order(layout);
    }
    layout.apply(Action::LayoutScrollAxis {
        dx: 0.0,
        dy: 1.0,
        modifiers: KeyModifiers {
            mod_key: true,
            shift: false,
            ctrl: true,
        },
    });
    background.assert_poses(layout);
    assert_eq!(layout.order(1), background.order);
}

fn check_floating_resize(layout: &mut Layout, background: &Background, floating: Rect) {
    // `ResizeFocused` must return `handled = false` from scroll layout so `kylver-core`'s
    // floating fallback resizes window 3 while keeping tiled windows 1 and 2 untouched.
    let resize_effects = layout.resize(100.0, 50.0);
    background.assert_poses(layout);
    assert!(
        (layout.rect(3).width - (floating.width + 100.0)).abs() <= 1.0,
        "floating window 3 width must grow by +100: before={}, after={}",
        floating.width,
        layout.rect(3).width
    );
    assert!(
        (layout.rect(3).height - (floating.height + 50.0)).abs() <= 1.0,
        "floating window 3 height must grow by +50: before={}, after={}",
        floating.height,
        layout.rect(3).height
    );
    assert!(
        resize_effects.iter().any(|fx| matches!(
            fx,
            Effect::ConfigureWindow {
                id: WindowId(3),
                tiled: false,
                ..
            }
        )),
        "resizing floating window 3 must emit ConfigureWindow for window 3"
    );

    // Non-finite `ResizeFocused` deltas on a focused floating window must be rejected safely.
    let w3_resized = layout.rect(3);
    layout.resize(f32::NAN, f32::INFINITY);
    assert_eq!(layout.rect(3), w3_resized);
}

fn float_pair(layout: &mut Layout, left: u64, right: u64) {
    layout.apply(Action::SetFloatingRect {
        id: WindowId(left),
        rect: Rect::new(100.0, 100.0, 400.0, 300.0),
    });
    layout.apply(Action::SetFloatingRect {
        id: WindowId(right),
        rect: Rect::new(700.0, 100.0, 400.0, 300.0),
    });
    layout.focus(left);
}

fn check_directional_fallback(layout: &mut Layout, background: &Background) {
    // Scroll layout must decline `FocusDirection` (`handled = false`) in all four directions
    // whenever a floating window is focused so `kylver-core`'s directional fallback runs.
    for dir in DIRECTIONS {
        let fx = layout
            .reg
            .on_event(
                1,
                &LayoutEvent::FocusDirection { dir },
                &layout.state.layout_input_for_workspace(1),
            )
            .expect("focus_direction must not error");
        assert!(
            !fx.handled,
            "scroll layout must return handled = false for FocusDirection({dir:?}) while floating window 3 is focused"
        );
        assert_eq!(fx.focus, None);
        assert_eq!(fx.switch_workspace, None);
    }

    // `Mod+Scroll` (without Ctrl) must also decline while a floating window is focused and must
    // not jump focus into the background tiled strip.
    let scroll_fx = layout
        .reg
        .on_event(
            1,
            &LayoutEvent::ScrollAxis {
                dx: 0.0,
                dy: -1.0,
                modifiers: KeyModifiers {
                    mod_key: true,
                    shift: false,
                    ctrl: false,
                },
            },
            &layout.state.layout_input_for_workspace(1),
        )
        .expect("scroll_axis must not error");
    assert!(!scroll_fx.handled);
    layout.apply(Action::LayoutScrollAxis {
        dx: 0.0,
        dy: -1.0,
        modifiers: KeyModifiers {
            mod_key: true,
            shift: false,
            ctrl: false,
        },
    });
    assert_eq!(layout.state.focused_window(), Some(WindowId(3)));
    background.assert_poses(layout);
}

fn check_horizontal_navigation(layout: &mut Layout, background: &Background) {
    // Repro bullet 1: Right from floating window 3 (x=100) focuses floating window 4 (x=700).
    let right_fx = layout.apply(Action::FocusDirection(Direction::Right));
    assert_eq!(layout.state.focused_window(), Some(WindowId(4)));
    assert_eq!(layout.state.active_workspace(), 1);
    assert!(
        layout.pose(4).z_index > layout.pose(3).z_index,
        "newly focused floating window 4 must be raised above floating window 3"
    );
    assert!(right_fx.contains(&Effect::SetKeyboardFocus {
        id: Some(WindowId(4))
    }));
    background.assert_poses(layout);

    // Right again from rightmost floating window 4 stays on 4 (never jumps into tiled strip).
    layout.apply(Action::FocusDirection(Direction::Right));
    assert_eq!(layout.state.focused_window(), Some(WindowId(4)));
    assert_eq!(layout.state.active_workspace(), 1);

    // Left from floating window 4 returns focus to floating window 3.
    layout.apply(Action::FocusDirection(Direction::Left));
    assert_eq!(layout.state.focused_window(), Some(WindowId(3)));
    assert_eq!(layout.state.active_workspace(), 1);

    // Repro bullet 2: Left from leftmost floating window 3 must NOT jump to tiled window 1 or 2.
    layout.apply(Action::FocusDirection(Direction::Left));
    assert_eq!(layout.state.focused_window(), Some(WindowId(3)));
    assert_eq!(layout.state.active_workspace(), 1);
    background.assert_poses(layout);
}

fn check_vertical_navigation(layout: &mut Layout, background: &Background) {
    // Repro bullet 3: Down / Up from floating window 3 must NOT switch workspaces or clear focus.
    layout.apply(Action::FocusDirection(Direction::Down));
    layout.assert_focus_on(1, WindowId(3));
    layout.apply(Action::FocusDirection(Direction::Up));
    layout.assert_focus_on(1, WindowId(3));
    background.assert_poses(layout);
    assert_eq!(layout.order(1), background.order);

    // Vertical floating-to-floating navigation: add floating window 5 directly below window 3.
    layout.add(5);
    layout.apply(Action::SetFloatingRect {
        id: WindowId(5),
        rect: Rect::new(100.0, 500.0, 400.0, 300.0),
    });
    layout.focus(3);
    layout.apply(Action::FocusDirection(Direction::Down));
    assert_eq!(layout.state.focused_window(), Some(WindowId(5)));
    assert_eq!(layout.state.active_workspace(), 1);
    // Down from bottommost floating window 5 stays on 5 without switching workspace.
    layout.apply(Action::FocusDirection(Direction::Down));
    assert_eq!(layout.state.focused_window(), Some(WindowId(5)));
    assert_eq!(layout.state.active_workspace(), 1);
    // Up returns to floating window 3.
    layout.apply(Action::FocusDirection(Direction::Up));
    assert_eq!(layout.state.focused_window(), Some(WindowId(3)));
}

fn float_column(layout: &mut Layout, id: u64) -> Rect {
    layout.apply(Action::ToggleFloating { id: WindowId(id) });
    assert!(layout.window(WindowId(id)).floating);
    let rect = layout.rect(id);
    assert_eq!(layout.window(WindowId(id)).floating_rect, Some(rect));
    rect
}
