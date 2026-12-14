//! Integration tests for the bundled Niri-parity `kylver.scroll` stateful Luau layout plugin
//! driven end-to-end through [`LayoutPluginRegistry`] and [`kylver_core::reduce_with_layout`].

use std::{collections::BTreeMap, path::Path};

use kylver_core::{
    Action, CompositorState, DecorationStyle, Direction, DragKind, Effect, GesturePhase,
    KeyModifiers, LayoutEngine, LayoutEvent, LayoutValue, MovedWindow, Rect, ResizeEdges, Size,
    TabPosition, WindowId, reduce_with_layout,
};
use kylver_luau::{
    DEFAULT_DWINDLE_LAYOUT_ID, DEFAULT_MASTER_LAYOUT_ID, DEFAULT_SCROLL_LAYOUT_ID,
    LayoutPluginRegistry, LuauLayoutPlugin,
};

fn layouts_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts")
}

fn new_scroll_harness(width: i32, height: i32) -> (CompositorState, LayoutPluginRegistry) {
    let mut reg =
        LayoutPluginRegistry::discover(vec![layouts_dir()], Some(DEFAULT_SCROLL_LAYOUT_ID));
    assert!(
        reg.is_plugin_loaded(),
        "kylver.scroll layout plugin must load cleanly"
    );
    // CompositorState::new defaults to outer_gap = 12, inner_gap = 10, top_inset = 0.
    let mut state = CompositorState::new(Size::new(width, height));
    let _ = reduce_with_layout(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec![DEFAULT_SCROLL_LAYOUT_ID.to_owned()],
            default_layout: DEFAULT_SCROLL_LAYOUT_ID.to_owned(),
        },
        Some(&mut reg),
    );
    (state, reg)
}

fn add_win(state: &mut CompositorState, reg: &mut LayoutPluginRegistry, id: u64) -> Vec<Effect> {
    reduce_with_layout(state, Action::WindowAdded { id: WindowId(id) }, Some(reg))
}

fn cmd(
    state: &mut CompositorState,
    reg: &mut LayoutPluginRegistry,
    command: &str,
    args: BTreeMap<String, LayoutValue>,
) -> Vec<Effect> {
    reduce_with_layout(
        state,
        Action::LayoutCommand {
            command: command.to_owned(),
            args,
        },
        Some(reg),
    )
}

fn cmd0(state: &mut CompositorState, reg: &mut LayoutPluginRegistry, command: &str) -> Vec<Effect> {
    cmd(state, reg, command, BTreeMap::new())
}

fn win(state: &CompositorState, id: u64) -> &kylver_core::WindowState {
    state.window(WindowId(id)).expect("window must exist")
}

fn pose(state: &CompositorState, id: u64) -> &kylver_core::WindowPose {
    &win(state, id).desired_pose
}

fn ws_order(state: &CompositorState, reg: &mut LayoutPluginRegistry, ws: u32) -> Vec<WindowId> {
    reg.overview_order(ws, &state.layout_input_for_workspace(ws))
        .expect("scroll layout must export overview_order")
}

#[test]
fn window_insertion_right_of_focused_without_shrinking_existing_columns() {
    // Output 1920x1080, outer = 12, inner = 10 => viewport_w = 1896, viewport_h = 1056.
    // Gap-aware 0.5 column width = floor((1896 + 10) * 0.5 - 10 + 1e-6) = 943.
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);

    add_win(&mut state, &mut reg, 1);
    assert_eq!(pose(&state, 1).rect.width, 943.0);
    assert_eq!(pose(&state, 1).rect.height, 1056.0);

    // Add window 2: window 1's size MUST NOT shrink.
    let fx2 = add_win(&mut state, &mut reg, 2);
    assert_eq!(pose(&state, 1).rect.width, 943.0);
    assert_eq!(pose(&state, 2).rect.width, 943.0);
    assert!(pose(&state, 2).rect.x > pose(&state, 1).rect.x);
    for fx in &fx2 {
        if let Effect::ConfigureWindow { id, size, .. } = fx
            && *id == WindowId(1)
        {
            assert_eq!(
                *size,
                Size::new(943, 1056),
                "opening window 2 must never shrink window 1"
            );
        }
    }

    // Focus window 1, then open window 3 -> MUST insert immediately to the RIGHT of window 1
    // (between window 1 and window 2), leaving window 2 completely untouched (zero ConfigureWindow).
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    let fx3 = add_win(&mut state, &mut reg, 3);
    assert_eq!(pose(&state, 1).rect.width, 943.0);
    assert_eq!(pose(&state, 3).rect.width, 943.0);
    assert_eq!(pose(&state, 2).rect.width, 943.0);
    assert!(
        pose(&state, 1).rect.x < pose(&state, 3).rect.x
            && pose(&state, 3).rect.x < pose(&state, 2).rect.x,
        "window 3 must be inserted right of focused window 1 (between 1 and 2)"
    );
    assert!(
        !fx3.iter()
            .any(|fx| matches!(fx, Effect::ConfigureWindow { id, .. } if *id == WindowId(2))),
        "unfocused existing column (window 2) must receive zero ConfigureWindow reflows"
    );
}

#[test]
fn gap_aware_proportion_math_and_always_center_single_column() {
    // 1920x1080, outer = 12, inner = 10 => viewport_w = 1896.
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);

    // Lone window stays at 50% (943px) and centered (NOT stretched to 100%).
    add_win(&mut state, &mut reg, 1);
    let p1 = pose(&state, 1).rect;
    assert_eq!(p1.width, 943.0);
    let viewport_center = 12.0 + 1896.0 * 0.5;
    let win_center = p1.x + p1.width * 0.5;
    assert!(
        (win_center - viewport_center).abs() <= 1.0,
        "single column must be centered: win_center={win_center}, viewport_center={viewport_center}"
    );

    // Two 0.5 columns + 1 inner gap == viewport_w (1896) exact.
    add_win(&mut state, &mut reg, 2);
    assert_eq!(
        pose(&state, 1).rect.width + 10.0 + pose(&state, 2).rect.width,
        1896.0
    );
    assert_eq!(pose(&state, 1).rect.x, 12.0);
    assert_eq!(pose(&state, 2).rect.x, 12.0 + 943.0 + 10.0);

    // Three 1/3 columns on viewport_w = 1898 (output 1922, outer 12, inner 10):
    // floor((1898 + 10) * (1/3) - 10 + 1e-6) = 626; 626 * 3 + 20 = 1898 exact!
    let (mut state3, mut reg3) = new_scroll_harness(1922, 1080);
    for id in 1..=3 {
        add_win(&mut state3, &mut reg3, id);
        let mut args = BTreeMap::new();
        args.insert(
            "spec".to_owned(),
            LayoutValue::String("0.3333333333".to_owned()),
        );
        cmd(&mut state3, &mut reg3, "set_column_width", args);
    }
    let total = pose(&state3, 1).rect.width
        + pose(&state3, 2).rect.width
        + pose(&state3, 3).rect.width
        + 20.0;
    assert_eq!(total, 1898.0);
}

#[test]
fn centering_modes_and_manual_center_commands() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    // viewport_w = 1896, inner = 10, col_w = 943.
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);
    add_win(&mut state, &mut reg, 3);

    // Default mode: "never". Focus 1 -> camera_x = 0 (cols 1 & 2 visible).
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1).rect.x, 12.0);
    // Focus 2 (already fully visible) -> camera stays put at 0!
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(2) },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1).rect.x, 12.0);
    assert_eq!(pose(&state, 2).rect.x, 12.0 + 943.0 + 10.0);

    // Mode "always": focusing column 1 centers column 1 in viewport.
    let mut args = BTreeMap::new();
    args.insert("mode".to_owned(), LayoutValue::String("always".to_owned()));
    cmd(&mut state, &mut reg, "set_center_focused_column", args);
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    let vp_center = 12.0 + 1896.0 * 0.5;
    let c1_center = pose(&state, 1).rect.x + pose(&state, 1).rect.width * 0.5;
    assert!((c1_center - vp_center).abs() <= 1.0);

    // Mode "on-overflow": make col 2 wider (0.66667 = 1261px) so col 1 (943) + gap (10) + col 2 (1261) = 2214 > 1896.
    let mut mode_args = BTreeMap::new();
    mode_args.insert(
        "mode".to_owned(),
        LayoutValue::String("on-overflow".to_owned()),
    );
    cmd(&mut state, &mut reg, "set_center_focused_column", mode_args);
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(2) },
        Some(&mut reg),
    );
    let mut w_args = BTreeMap::new();
    w_args.insert("spec".to_owned(), LayoutValue::String("0.66667".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", w_args);
    // Switch 1 -> 2: overflows viewport -> must center col 2!
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(2) },
        Some(&mut reg),
    );
    let c2_center = pose(&state, 2).rect.x + pose(&state, 2).rect.width * 0.5;
    assert!(
        (c2_center - vp_center).abs() <= 1.0,
        "on-overflow must center column 2 when prev+next exceed viewport"
    );

    // Manual `center_column` and `center_visible_columns` in "never" mode.
    let mut never_args = BTreeMap::new();
    never_args.insert("mode".to_owned(), LayoutValue::String("never".to_owned()));
    cmd(
        &mut state,
        &mut reg,
        "set_center_focused_column",
        never_args,
    );
    // Shrink col 1 and col 2 to 0.33333 so both fit easily with spare space.
    for id in [1, 2] {
        let _ = reduce_with_layout(
            &mut state,
            Action::FocusWindow { id: WindowId(id) },
            Some(&mut reg),
        );
        let mut s_args = BTreeMap::new();
        s_args.insert("spec".to_owned(), LayoutValue::String("0.33333".to_owned()));
        cmd(&mut state, &mut reg, "set_column_width", s_args);
    }
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    cmd0(&mut state, &mut reg, "center_column");
    let c1_after = pose(&state, 1).rect.x + pose(&state, 1).rect.width * 0.5;
    assert!((c1_after - vp_center).abs() <= 1.0);

    // Bring cols 1 & 2 into view from left, then `center_visible_columns`.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(2) },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    cmd0(&mut state, &mut reg, "center_visible_columns");
    let group_left = pose(&state, 1).rect.x;
    let group_right = pose(&state, 2).rect.x + pose(&state, 2).rect.width;
    let group_center = (group_left + group_right) * 0.5;
    assert!(
        (group_center - vp_center).abs() <= 1.0,
        "center_visible_columns must center visible group: group_center={group_center}, vp_center={vp_center}"
    );
}

#[test]
fn hover_focusable_blocks_peeking_and_offscreen_columns() {
    // viewport_w = 1896, max_scroll = 0.0.
    // Make col 1 = 0.66667 (1261px) and col 2 = 0.5 (943px) -> col 2 peeks onto screen but overflows right edge!
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    let mut w_args = BTreeMap::new();
    w_args.insert("spec".to_owned(), LayoutValue::String("0.66667".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", w_args);
    add_win(&mut state, &mut reg, 2);
    add_win(&mut state, &mut reg, 3);

    // Focus col 1 -> camera_x = 0. Col 1 is fully visible; col 2 peeks; col 3 is completely off-screen.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    assert!(pose(&state, 1).hover_focusable);
    assert!(
        !pose(&state, 2).hover_focusable,
        "peeking edge column must not be hover_focusable when max_scroll = 0.0"
    );
    assert!(
        !pose(&state, 3).hover_focusable,
        "off-screen column must not be hover_focusable"
    );
}

#[test]
fn column_width_presets_set_maximize_expand_and_edges() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    let _ = reduce_with_layout(&mut state, Action::SetTopInset(36), Some(&mut reg));
    // viewport_w = 1896, inner = 10.
    // Presets (floored): 0.33333 -> 625, 0.5 -> 943, 0.66667 -> 1260.
    add_win(&mut state, &mut reg, 1);
    assert_eq!(pose(&state, 1).rect.width, 943.0);

    // Forward preset cycle: 0.5 -> 0.66667 -> 0.33333 -> 0.5.
    cmd0(&mut state, &mut reg, "switch_preset_column_width");
    assert_eq!(pose(&state, 1).rect.width, 1260.0);
    cmd0(&mut state, &mut reg, "switch_preset_column_width");
    assert_eq!(pose(&state, 1).rect.width, 625.0);

    // Backwards preset cycle: 0.33333 -> 0.66667.
    let mut back = BTreeMap::new();
    back.insert("backwards".to_owned(), LayoutValue::Bool(true));
    cmd(&mut state, &mut reg, "switch_preset_column_width", back);
    assert_eq!(pose(&state, 1).rect.width, 1260.0);

    // `set_column_width` absolute px and relative %.
    let mut px_args = BTreeMap::new();
    px_args.insert("spec".to_owned(), LayoutValue::String("800px".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", px_args);
    assert_eq!(pose(&state, 1).rect.width, 800.0);

    let mut rel_args = BTreeMap::new();
    rel_args.insert("spec".to_owned(), LayoutValue::String("+10%".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", rel_args);
    assert!(pose(&state, 1).rect.width > 980.0);

    // `resize_focused` works even on a lone 1-column workspace!
    let before_resize_w = pose(&state, 1).rect.width;
    let _ = reduce_with_layout(
        &mut state,
        Action::ResizeFocused { dx: -40.0, dy: 0.0 },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1).rect.width, before_resize_w - 40.0);

    // `set_column_width` "auto" uses client committed width.
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowCommittedSize {
            id: WindowId(1),
            size: Size::new(720, 600),
        },
        Some(&mut reg),
    );
    let mut auto_args = BTreeMap::new();
    auto_args.insert("spec".to_owned(), LayoutValue::String("auto".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", auto_args);
    assert_eq!(pose(&state, 1).rect.width, 720.0);

    // `maximize_column` toggles full viewport width and restores saved width.
    cmd0(&mut state, &mut reg, "maximize_column");
    assert_eq!(pose(&state, 1).rect.width, 1896.0);
    cmd0(&mut state, &mut reg, "maximize_column");
    assert_eq!(pose(&state, 1).rect.width, 720.0);

    // `expand_column_to_available_width` with two visible columns (625px + 625px -> expands col 2 to 1261px).
    let mut s1 = BTreeMap::new();
    s1.insert("spec".to_owned(), LayoutValue::String("0.33333".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", s1);
    add_win(&mut state, &mut reg, 2);
    let mut s2 = BTreeMap::new();
    s2.insert("spec".to_owned(), LayoutValue::String("0.33333".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", s2);
    cmd0(&mut state, &mut reg, "expand_column_to_available_width");
    assert_eq!(pose(&state, 1).rect.width, 625.0);
    assert_eq!(pose(&state, 2).rect.width, 1261.0);
    assert_eq!(
        pose(&state, 1).rect.width + 10.0 + pose(&state, 2).rect.width,
        1896.0
    );

    // `toggle_maximize_window_to_edges`: fills (0, top_inset, 1920, 1080 - 36) with no decorations.
    cmd0(&mut state, &mut reg, "toggle_maximize_window_to_edges");
    let edge_pose = pose(&state, 2);
    assert_eq!(edge_pose.rect, Rect::new(0.0, 36.0, 1920.0, 1044.0));
    assert_eq!(edge_pose.decorations, DecorationStyle::None);
    assert_eq!(edge_pose.z_index, 40);
    cmd0(&mut state, &mut reg, "toggle_maximize_window_to_edges");
    assert_eq!(pose(&state, 2).decorations, DecorationStyle::TilingBorder);
}

#[test]
fn consume_expel_vertical_stacking_and_window_heights() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    // viewport_h = 1056, inner = 10.
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);
    assert_eq!(pose(&state, 1).rect.height, 1056.0);

    // Focus 2 (right column) and `consume_or_expel_left` -> stacks 2 below 1 inside col 1!
    cmd0(&mut state, &mut reg, "consume_or_expel_left");
    assert_eq!(pose(&state, 1).rect.x, pose(&state, 2).rect.x);
    assert!(pose(&state, 2).rect.y > pose(&state, 1).rect.y);
    assert_eq!(
        pose(&state, 1).rect.height + 10.0 + pose(&state, 2).rect.height,
        1056.0
    );

    // Focus up moves to window 1; focus down returns to window 2.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Up),
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(1)));
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Down),
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(2)));

    // `set_window_height` and `reset_window_height` on stacked window 2.
    let mut h_args = BTreeMap::new();
    h_args.insert("spec".to_owned(), LayoutValue::String("300px".to_owned()));
    cmd(&mut state, &mut reg, "set_window_height", h_args);
    assert_eq!(pose(&state, 2).rect.height, 300.0);
    assert_eq!(pose(&state, 1).rect.height, 1056.0 - 10.0 - 300.0);

    cmd0(&mut state, &mut reg, "reset_window_height");
    assert!((pose(&state, 1).rect.height - pose(&state, 2).rect.height).abs() <= 1.0);

    // `consume_or_expel_right` expels window 2 out into a new column to the right!
    cmd0(&mut state, &mut reg, "consume_or_expel_right");
    assert!(pose(&state, 2).rect.x > pose(&state, 1).rect.x);
    assert_eq!(pose(&state, 1).rect.height, 1056.0);
    assert_eq!(pose(&state, 2).rect.height, 1056.0);

    // `focus_direction("down")` at bottom edge switches workspace down (1 -> 2).
    assert_eq!(state.active_workspace(), 1);
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Down),
        Some(&mut reg),
    );
    assert_eq!(state.active_workspace(), 2);
}

#[test]
fn tabbed_columns_zero_reflow_and_overview_order() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);
    add_win(&mut state, &mut reg, 3);

    // Stack window 2 into column 1 -> columns are [[1, 2], [3]].
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(2) },
        Some(&mut reg),
    );
    cmd0(&mut state, &mut reg, "consume_or_expel_left");

    // Toggle tabbed display on column 1 (active = window 2).
    cmd0(&mut state, &mut reg, "toggle_column_tabbed_display");
    let p1 = pose(&state, 1).clone();
    let p2 = pose(&state, 2).clone();

    assert!(!p2.hidden);
    assert_eq!(p2.opacity, 1.0);
    assert_eq!(p2.decorations, DecorationStyle::TabStrip);
    let strip = p2
        .tab_strip
        .as_ref()
        .expect("active tab in multi-tab column must emit tab_strip");
    assert_eq!(strip.position, TabPosition::Left);
    assert!(!strip.place_within_column);
    assert_eq!(strip.tabs.len(), 2);
    assert_eq!(strip.tabs[0].id, WindowId(1));
    assert!(!strip.tabs[0].active);
    assert_eq!(strip.tabs[1].id, WindowId(2));
    assert!(strip.tabs[1].active);

    // Inactive tab MUST be hidden with IDENTICAL rect (zero reflow!).
    assert!(p1.hidden);
    assert_eq!(p1.opacity, 0.0);
    assert_eq!(p1.z_index, -100);
    assert_eq!(p1.rect, p2.rect);

    // Focusing inactive tab 1 switches visibility without changing either window's configured size!
    let fx_switch = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    assert!(!pose(&state, 1).hidden);
    assert!(pose(&state, 2).hidden);
    assert_eq!(pose(&state, 1).rect, p2.rect);
    assert_eq!(pose(&state, 2).rect, p2.rect);
    for fx in &fx_switch {
        if let Effect::ConfigureWindow { size, .. } = fx {
            assert_eq!(
                *size,
                Size::new(p2.rect.width as i32, p2.rect.height as i32),
                "switching tabs must never change window size"
            );
        }
    }

    // `overview_order` must walk left-to-right, including hidden background tab 2!
    let input = state.layout_input_for_workspace(1);
    let order = reg
        .overview_order(1, &input)
        .expect("scroll layout must export overview_order");
    assert_eq!(order, vec![WindowId(1), WindowId(2), WindowId(3)]);
}

#[test]
fn move_column_to_workspace_and_close_neighbor_focus() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);
    add_win(&mut state, &mut reg, 3);
    add_win(&mut state, &mut reg, 4);

    // Stack 2 into column 1 -> columns: [[1, 2], [3], [4]].
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(2) },
        Some(&mut reg),
    );
    cmd0(&mut state, &mut reg, "consume_or_expel_left");
    cmd0(&mut state, &mut reg, "toggle_column_tabbed_display");

    // Move column 1 (both windows 1 & 2!) to workspace 2.
    let mut args = BTreeMap::new();
    args.insert("target".to_owned(), LayoutValue::Int(2));
    cmd(&mut state, &mut reg, "move_column_to_workspace", args);

    assert_eq!(win(&state, 1).workspace, 2);
    assert_eq!(win(&state, 2).workspace, 2);
    assert_eq!(win(&state, 3).workspace, 1);
    assert_eq!(win(&state, 4).workspace, 1);

    // Closing column 3 focuses right neighbor (4); focus_column_first / move_column_to_first work.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(3) },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowRemoved { id: WindowId(3) },
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(4)));
}

#[test]
fn three_finger_swipe_inertia_and_mod_scroll_axis() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);
    add_win(&mut state, &mut reg, 3);

    // Focus column 1 (camera_x = 0).
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    let x1_before = pose(&state, 1).rect.x;

    // 3-finger horizontal swipe begin -> update (snaps springs 1:1) -> end (inertial projection focuses col 3!).
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutGesture {
            phase: GesturePhase::Begin,
            fingers: 3,
            dx: 0.0,
            dy: 0.0,
            vx: 0.0,
            vy: 0.0,
        },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutGesture {
            phase: GesturePhase::Update,
            fingers: 3,
            dx: 400.0,
            dy: 0.0,
            vx: 0.0,
            vy: 0.0,
        },
        Some(&mut reg),
    );
    assert!(
        state.snap_tiled_springs(),
        "live swipe update must snap springs 1:1"
    );
    assert_eq!(
        pose(&state, 1).rect.x,
        x1_before - 400.0,
        "strip must track 3-finger swipe offset 1:1"
    );

    // High positive horizontal velocity projects camera well onto column 3.
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutGesture {
            phase: GesturePhase::End,
            fingers: 3,
            dx: 0.0,
            dy: 0.0,
            vx: 8000.0,
            vy: 0.0,
        },
        Some(&mut reg),
    );
    assert!(
        !state.snap_tiled_springs(),
        "swipe end must re-enable spring smoothing"
    );
    assert_eq!(
        state.focused_window(),
        Some(WindowId(3)),
        "inertial projection must land focus on column 3"
    );

    // Mod+Scroll left steps focus back to column 2.
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutScrollAxis {
            dx: 0.0,
            dy: -1.0,
            modifiers: KeyModifiers {
                mod_key: true,
                shift: false,
                ctrl: false,
            },
        },
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(2)));
}

#[test]
fn interactive_drag_move_stack_and_resize_single_column() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);

    // Interactive resize on window 1 only resizes column 1 (leaving column 2 untouched!).
    let w1_before = pose(&state, 1).rect.width;
    let w2_before = pose(&state, 2).rect.width;
    let _ = reduce_with_layout(
        &mut state,
        Action::BeginResize {
            window: WindowId(1),
            pointer: (w1_before, 500.0),
            edges: Some(ResizeEdges::RIGHT),
        },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::UpdateGrab {
            pointer: (w1_before + 100.0, 500.0),
        },
        Some(&mut reg),
    );
    assert!(state.snap_tiled_springs());
    assert_eq!(pose(&state, 1).rect.width, w1_before + 100.0);
    assert_eq!(pose(&state, 2).rect.width, w2_before);
    let _ = reduce_with_layout(&mut state, Action::EndGrab, Some(&mut reg));
    assert!(!state.snap_tiled_springs());
    assert_eq!(pose(&state, 1).rect.width, w1_before + 100.0);

    // Interactive move drag of window 2 onto top 25% of column 1 shifts window 1 into the lower
    // stack slot live without emitting a translucent drop_preview rect or mid-drag ConfigureWindow.
    let col1_before = pose(&state, 1).rect;
    let col1_center_x = col1_before.x + col1_before.width * 0.5;
    let w2_start_x = pose(&state, 2).rect.x + 100.0;
    let begin_fx = reduce_with_layout(
        &mut state,
        Action::BeginMove {
            window: WindowId(2),
            pointer: (w2_start_x, 500.0),
        },
        Some(&mut reg),
    );
    assert!(
        !begin_fx
            .iter()
            .any(|e| matches!(e, kylver_core::Effect::ConfigureWindow { .. })),
        "BeginMove in scroll must emit zero ConfigureWindow effects"
    );
    let update_fx = reduce_with_layout(
        &mut state,
        Action::UpdateGrab {
            pointer: (col1_center_x, 80.0),
        },
        Some(&mut reg),
    );
    assert!(
        !update_fx
            .iter()
            .any(|e| matches!(e, kylver_core::Effect::ConfigureWindow { .. })),
        "UpdateGrab during move in scroll must emit zero ConfigureWindow effects"
    );
    assert_eq!(
        state.drop_preview(),
        None,
        "live layout-shift preview in scroll must suppress translucent drop_preview overlay"
    );
    assert!(
        pose(&state, 1).rect.y > col1_before.y && pose(&state, 1).rect.height < col1_before.height,
        "window 1 must preview its shifted lower stack slot mid-drag (before: {col1_before:?}, preview: {:?})",
        pose(&state, 1).rect
    );
    let end_fx = reduce_with_layout(&mut state, Action::EndGrab, Some(&mut reg));
    assert!(
        end_fx
            .iter()
            .any(|e| matches!(e, kylver_core::Effect::ConfigureWindow { .. })),
        "EndGrab in scroll must emit ConfigureWindow once on drop"
    );
    assert_eq!(pose(&state, 2).rect.x, pose(&state, 1).rect.x);
    assert!(
        pose(&state, 2).rect.y < pose(&state, 1).rect.y,
        "dropping on top 25% must stack window 2 above window 1"
    );
}

#[test]
fn hot_reload_preserves_columns_widths_tabs_and_camera_per_workspace() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);

    // Workspace 1: custom width on col 1, stacked tabbed col [2, 3], col 4, scrolled camera.
    add_win(&mut state, &mut reg, 1);
    let mut w1_args = BTreeMap::new();
    w1_args.insert("spec".to_owned(), LayoutValue::String("700px".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", w1_args);

    add_win(&mut state, &mut reg, 2);
    add_win(&mut state, &mut reg, 3);
    cmd0(&mut state, &mut reg, "consume_or_expel_left");
    cmd0(&mut state, &mut reg, "toggle_column_tabbed_display");
    add_win(&mut state, &mut reg, 4);

    // Capture poses & overview order on workspace 1 BEFORE hot-reload.
    let ws1_poses_before: BTreeMap<WindowId, kylver_core::WindowPose> = (1..=4)
        .map(|id| (WindowId(id), pose(&state, id).clone()))
        .collect();
    let ws1_order_before = reg
        .overview_order(1, &state.layout_input_for_workspace(1))
        .expect("ws1 overview order before reload");

    // Workspace 2: independent strip with custom width.
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut reg));
    add_win(&mut state, &mut reg, 10);
    let mut w10_args = BTreeMap::new();
    w10_args.insert("spec".to_owned(), LayoutValue::String("1100px".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", w10_args);
    let ws2_pose_before = pose(&state, 10).clone();

    // Perform live `.luau` hot-reload!
    reg.rescan_and_reload();
    assert!(reg.is_plugin_loaded());

    // Relayout workspace 2 and verify exact preservation.
    let _ = reduce_with_layout(&mut state, Action::Relayout, Some(&mut reg));
    assert_eq!(pose(&state, 10).rect, ws2_pose_before.rect);

    // Switch back to workspace 1 and verify exact columns, widths, hidden tabs, and camera_x!
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut reg));
    for id in 1..=4 {
        let before = &ws1_poses_before[&WindowId(id)];
        let after = pose(&state, id);
        assert_eq!(
            after.rect, before.rect,
            "window {id} rect must survive hot-reload identically"
        );
        assert_eq!(
            after.hidden, before.hidden,
            "window {id} hidden tab flag must survive hot-reload"
        );
        assert_eq!(
            after.decorations, before.decorations,
            "window {id} decoration style must survive hot-reload"
        );
    }
    let ws1_order_after = reg
        .overview_order(1, &state.layout_input_for_workspace(1))
        .expect("ws1 overview order after reload");
    assert_eq!(ws1_order_after, ws1_order_before);
}

#[test]
fn column_navigation_reordering_floating_and_edge_workspace_move() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);
    add_win(&mut state, &mut reg, 3);

    // `focus_column_first`, `focus_column_last`, `focus_column_index` (1-based).
    cmd0(&mut state, &mut reg, "focus_column_first");
    assert_eq!(state.focused_window(), Some(WindowId(1)));
    cmd0(&mut state, &mut reg, "focus_column_last");
    assert_eq!(state.focused_window(), Some(WindowId(3)));
    let mut idx_args = BTreeMap::new();
    idx_args.insert("index".to_owned(), LayoutValue::Int(2));
    cmd(&mut state, &mut reg, "focus_column_index", idx_args);
    assert_eq!(state.focused_window(), Some(WindowId(2)));

    // `move_column_to_first`, `move_column_to_last`, `move_column_to_index`.
    cmd0(&mut state, &mut reg, "move_column_to_first");
    let order1 = ws_order(&state, &mut reg, 1);
    assert_eq!(order1, vec![WindowId(2), WindowId(1), WindowId(3)]);

    cmd0(&mut state, &mut reg, "move_column_to_last");
    let order2 = ws_order(&state, &mut reg, 1);
    assert_eq!(order2, vec![WindowId(1), WindowId(3), WindowId(2)]);

    let mut mv_idx = BTreeMap::new();
    mv_idx.insert("index".to_owned(), LayoutValue::Int(2));
    cmd(&mut state, &mut reg, "move_column_to_index", mv_idx);
    let order3 = ws_order(&state, &mut reg, 1);
    assert_eq!(order3, vec![WindowId(1), WindowId(2), WindowId(3)]);

    // `Mod+Ctrl+Scroll` moves column left/right, and `MoveDirection(Left/Right)` swaps columns.
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutScrollAxis {
            dx: 0.0,
            dy: 1.0,
            modifiers: KeyModifiers {
                mod_key: true,
                shift: false,
                ctrl: true,
            },
        },
        Some(&mut reg),
    );
    let order4 = ws_order(&state, &mut reg, 1);
    assert_eq!(order4, vec![WindowId(1), WindowId(3), WindowId(2)]);

    // `consume_window_into_column` pulls right neighbor into focused column; `expel_window_from_column` expels it.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    cmd0(&mut state, &mut reg, "consume_window_into_column");
    assert_eq!(pose(&state, 1).rect.x, pose(&state, 3).rect.x);
    assert!(pose(&state, 3).rect.y > pose(&state, 1).rect.y);

    // `MoveDirection(Down)` inside stacked column swaps 1 below 3, then `switch_preset_window_height` works.
    let _ = reduce_with_layout(
        &mut state,
        Action::MoveDirection(Direction::Down),
        Some(&mut reg),
    );
    assert!(pose(&state, 1).rect.y > pose(&state, 3).rect.y);
    cmd0(&mut state, &mut reg, "switch_preset_window_height");
    assert!(pose(&state, 1).rect.height < pose(&state, 3).rect.height);

    // `MoveDirection(Down)` at bottom edge of column moves focused window 1 to workspace 2 and follows it!
    let _ = reduce_with_layout(
        &mut state,
        Action::MoveDirection(Direction::Down),
        Some(&mut reg),
    );
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(win(&state, 1).workspace, 2);
    assert_eq!(state.focused_window(), Some(WindowId(1)));

    // Floating a window removes it from the tiled strip; unfloating re-inserts it cleanly.
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut reg));
    let _ = reduce_with_layout(
        &mut state,
        Action::ToggleFloating { id: WindowId(3) },
        Some(&mut reg),
    );
    assert!(win(&state, 3).floating);
    let _ = reduce_with_layout(
        &mut state,
        Action::ToggleFloating { id: WindowId(3) },
        Some(&mut reg),
    );
    assert!(!win(&state, 3).floating);
    let order_after_unfloat = ws_order(&state, &mut reg, 1);
    assert!(order_after_unfloat.contains(&WindowId(3)));
}

#[test]
fn single_tab_hides_indicator_drag_into_tabbed_column_and_swipe_cancel() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    cmd0(&mut state, &mut reg, "toggle_column_tabbed_display");
    // With `tab_indicator_hide_when_single = true`, a 1-window tabbed column suppresses `tab_strip`.
    assert!(pose(&state, 1).tab_strip.is_none());
    assert_eq!(pose(&state, 1).decorations, DecorationStyle::TilingBorder);

    // Add window 2 and drag-drop it onto the center of tabbed column 1 -> joins as tab 2!
    add_win(&mut state, &mut reg, 2);
    let col1_cx = pose(&state, 1).rect.x + pose(&state, 1).rect.width * 0.5;
    let col1_cy = pose(&state, 1).rect.y + pose(&state, 1).rect.height * 0.5;
    let w2_sx = pose(&state, 2).rect.x + 100.0;
    let _ = reduce_with_layout(
        &mut state,
        Action::BeginMove {
            window: WindowId(2),
            pointer: (w2_sx, col1_cy),
        },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::UpdateGrab {
            pointer: (col1_cx, col1_cy),
        },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(&mut state, Action::EndGrab, Some(&mut reg));
    assert!(!pose(&state, 2).hidden);
    assert!(pose(&state, 1).hidden);
    assert_eq!(pose(&state, 2).decorations, DecorationStyle::TabStrip);
    assert_eq!(
        pose(&state, 2)
            .tab_strip
            .as_ref()
            .expect("tabbed column with 2 windows must emit tab_strip")
            .tabs
            .len(),
        2
    );

    // 3-finger swipe cancel restores exact camera position.
    let x_before = pose(&state, 2).rect.x;
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutGesture {
            phase: GesturePhase::Begin,
            fingers: 3,
            dx: 0.0,
            dy: 0.0,
            vx: 0.0,
            vy: 0.0,
        },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutGesture {
            phase: GesturePhase::Update,
            fingers: 3,
            dx: 250.0,
            dy: 0.0,
            vx: 0.0,
            vy: 0.0,
        },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 2).rect.x, x_before - 250.0);
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutGesture {
            phase: GesturePhase::Cancel,
            fingers: 3,
            dx: 0.0,
            dy: 0.0,
            vx: 0.0,
            vy: 0.0,
        },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 2).rect.x, x_before);
    assert!(!state.snap_tiled_springs());
}

#[test]
fn per_side_struts_constrain_viewport_origin_and_dimensions() {
    let tmp = tempfile::tempdir().expect("create temp plugin root");
    let plugin_dir = tmp.path().join("scroll");
    std::fs::create_dir_all(&plugin_dir).expect("create scroll override dir");
    std::fs::copy(
        layouts_dir().join("scroll/layout.luau"),
        plugin_dir.join("layout.luau"),
    )
    .expect("copy layout.luau");
    std::fs::write(
        plugin_dir.join("manifest.toml"),
        r#"
id = "kylver.scroll"
name = "Scroll"
version = "0.2.0"
kind = "layout"
entry = "layout.luau"

[defaults]
default_column_width = "0.5"
always_center_single_column = false
strut_left = 40
strut_right = 60
strut_top = 20
strut_bottom = 30
"#,
    )
    .expect("write manifest with struts");

    let mut reg = LayoutPluginRegistry::discover(
        vec![tmp.path().to_path_buf()],
        Some(DEFAULT_SCROLL_LAYOUT_ID),
    );
    assert!(reg.is_plugin_loaded());
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce_with_layout(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec![DEFAULT_SCROLL_LAYOUT_ID.to_owned()],
            default_layout: DEFAULT_SCROLL_LAYOUT_ID.to_owned(),
        },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(&mut state, Action::SetTopInset(36), Some(&mut reg));

    // outer = 12, inner = 10, top_inset = 36, struts L=40, R=60, T=20, B=30.
    // viewport_x0 = 40 + 12 = 52
    // viewport_y0 = 36 + 20 + 12 = 68
    // viewport_w  = 1920 - 40 - 60 - 24 = 1796 => 0.5 col_w = floor((1796 + 10) * 0.5 - 10 + 1e-6) = 893
    // viewport_h  = 1080 - 36 - 20 - 30 - 24 = 970
    add_win(&mut state, &mut reg, 1);
    let r = pose(&state, 1).rect;
    assert_eq!(r, Rect::new(52.0, 68.0, 893.0, 970.0));
}

#[test]
fn closing_unfocused_earlier_tab_in_three_tab_column_preserves_active_tab() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);
    cmd0(&mut state, &mut reg, "consume_or_expel_left");
    add_win(&mut state, &mut reg, 3);
    cmd0(&mut state, &mut reg, "consume_or_expel_left");

    // Column 1 is [1, 2, 3]; make it tabbed with window 3 active & focused.
    cmd0(&mut state, &mut reg, "toggle_column_tabbed_display");
    assert_eq!(state.focused_window(), Some(WindowId(3)));
    assert!(!pose(&state, 3).hidden);
    assert!(pose(&state, 1).hidden);
    assert!(pose(&state, 2).hidden);

    // Close unfocused earlier tab 1 -> active tab MUST stay window 3 (not shift to window 2!).
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowRemoved { id: WindowId(1) },
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(3)));
    assert!(!pose(&state, 3).hidden, "active tab 3 must remain visible");
    assert!(pose(&state, 2).hidden, "inactive tab 2 must remain hidden");
    let strip = pose(&state, 3)
        .tab_strip
        .as_ref()
        .expect("2-tab column must keep tab_strip");
    assert_eq!(strip.tabs.len(), 2);
    assert_eq!(strip.tabs[0].id, WindowId(2));
    assert!(!strip.tabs[0].active);
    assert_eq!(strip.tabs[1].id, WindowId(3));
    assert!(strip.tabs[1].active);
}

#[test]
fn scroll_stash_unstash_and_overview_confirm_vs_pull_column_placement() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    // Workspace 1: 3 columns [1, 2, 3] (50% each, so 1 & 2 fill viewport, 3 overflows right).
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);
    add_win(&mut state, &mut reg, 3);
    assert_eq!(
        ws_order(&state, &mut reg, 1),
        vec![WindowId(1), WindowId(2), WindowId(3)]
    );

    // Focus column 1 (so column 3 is scrolled off-screen to the right).
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    assert!(
        pose(&state, 3).rect.x >= 1900.0,
        "column 3 should be scrolled off-screen right when column 1 is focused, got x={}",
        pose(&state, 3).rect.x
    );

    // 1. Same-workspace Overview Confirm on column 3: scrolls viewport to reveal column 3 without
    // reordering columns.
    let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut reg));
    let _ = reduce_with_layout(
        &mut state,
        Action::OverviewSelectWindow(WindowId(3)),
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::CloseOverview {
            mode: kylver_core::CloseOverviewMode::Confirm,
        },
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(3)));
    assert_eq!(
        ws_order(&state, &mut reg, 1),
        vec![WindowId(1), WindowId(2), WindowId(3)]
    );
    assert!(
        pose(&state, 3).rect.x >= 0.0
            && pose(&state, 3).rect.x + pose(&state, 3).rect.width <= 1920.0,
        "Confirm on scroll column 3 must scroll viewport to reveal it: {:?}",
        pose(&state, 3).rect
    );

    // 2. Stash column 2: scroll layout receives WindowRemoved and drops column 2 cleanly.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(2) },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(&mut state, Action::StashFocused, Some(&mut reg));
    assert!(state.is_window_stashed(WindowId(2)));
    assert_eq!(
        ws_order(&state, &mut reg, 1),
        vec![WindowId(1), WindowId(3)],
        "scroll must drop stashed window 2 from columns immediately"
    );

    // 3. Focus column 1, then Confirm stashed window 2 in Overview -> unstashes and inserts as a
    // new column immediately adjacent to column 1 (`[1, 2, 3]`) and reveals it in viewport!
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut reg));
    let _ = reduce_with_layout(
        &mut state,
        Action::OverviewSelectWindow(WindowId(2)),
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::CloseOverview {
            mode: kylver_core::CloseOverviewMode::Confirm,
        },
        Some(&mut reg),
    );
    assert!(!state.is_window_stashed(WindowId(2)));
    assert_eq!(state.focused_window(), Some(WindowId(2)));
    assert_eq!(
        ws_order(&state, &mut reg, 1),
        vec![WindowId(1), WindowId(2), WindowId(3)],
        "unstashing into scroll must insert immediately right of the focused column (1)"
    );
    assert!(
        pose(&state, 2).rect.x >= 0.0
            && pose(&state, 2).rect.x + pose(&state, 2).rect.width <= 1920.0,
        "unstashed scroll column 2 must be scrolled into view: {:?}",
        pose(&state, 2).rect
    );

    // 4. Add window 4 on workspace 2, return to workspace 1 (focus column 1), open Overview,
    // preview ws 2, and PullToCurrent window 4 -> inserts adjacent to column 1 (`[1, 4, 2, 3]`)!
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut reg));
    add_win(&mut state, &mut reg, 4);
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut reg));
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut reg));
    let _ = reduce_with_layout(
        &mut state,
        Action::OverviewSwitchWorkspaceDelta(1),
        Some(&mut reg),
    );
    assert_eq!(state.overview().selected, Some(WindowId(4)));
    let _ = reduce_with_layout(
        &mut state,
        Action::CloseOverview {
            mode: kylver_core::CloseOverviewMode::PullToCurrent,
        },
        Some(&mut reg),
    );
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(WindowId(4)));
    assert_eq!(
        ws_order(&state, &mut reg, 1),
        vec![WindowId(1), WindowId(4), WindowId(2), WindowId(3)],
        "PullToCurrent into scroll must insert as a new column adjacent to focused column 1"
    );
}

#[test]
fn cancelled_resize_drag_preserves_proportion_width_and_auto_height() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);
    cmd0(&mut state, &mut reg, "consume_or_expel_left");
    add_win(&mut state, &mut reg, 3);

    // Column 1 has stacked [1, 2] with default 0.5 proportion width and auto heights.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    let input = state.layout_input_for_workspace(1);
    let start_w = pose(&state, 1).rect.width;
    let start_h = pose(&state, 1).rect.height;

    let _ = reg
        .on_event(
            1,
            &LayoutEvent::DragBegin {
                kind: DragKind::Resize,
                window: WindowId(1),
                pointer: (start_w, start_h),
                edges: Some(ResizeEdges::BOTTOM_RIGHT),
            },
            &input,
        )
        .expect("drag begin");
    let _ = reg
        .on_event(
            1,
            &LayoutEvent::DragUpdate {
                kind: DragKind::Resize,
                window: WindowId(1),
                pointer: (start_w + 180.0, start_h + 120.0),
            },
            &input,
        )
        .expect("drag update");
    let _ = reg
        .on_event(
            1,
            &LayoutEvent::DragEnd {
                kind: DragKind::Resize,
                window: WindowId(1),
                pointer: (start_w + 180.0, start_h + 120.0),
                cancelled: true,
            },
            &input,
        )
        .expect("drag cancel");

    // Resize output from 1920x1080 to 1600x900:
    // If proportion 0.5 and auto height were truly preserved (not converted to fixed px!),
    // col 1 width becomes floor((1576 + 10) * 0.5 - 10 + 1e-6) = 783 and heights split 876 evenly!
    let _ = reduce_with_layout(
        &mut state,
        Action::OutputResized(Size::new(1600, 900)),
        Some(&mut reg),
    );
    assert_eq!(
        pose(&state, 1).rect.width,
        783.0,
        "cancelled resize must restore original proportion width, not fixed px"
    );
    assert_eq!(
        pose(&state, 1).rect.height,
        pose(&state, 2).rect.height,
        "cancelled resize must restore original auto height"
    );
    assert_eq!(
        pose(&state, 1).rect.height + 10.0 + pose(&state, 2).rect.height,
        876.0
    );
}

#[test]
fn migrate_workspace_handles_json_null_stringified_keys_and_missing_fields() {
    let mut plugin =
        LuauLayoutPlugin::load_dir(&layouts_dir().join("scroll")).expect("load scroll plugin");

    // Craft a snapshot with stringified 1-based object keys (out of order), JSON nulls, and omitted optional fields.
    let saved = serde_json::json!({
        "version": 1,
        "camera_x": 0,
        "prev_focused_col": null,
        "focused_col": 1,
        "last_focused_id": 10,
        "center_focused_column_override": null,
        "columns": {
            "2": {
                "width": { "kind": "fixed", "px": 700 },
                "saved_width": null,
                "preset_width_idx": null,
                "windows": {
                    "1": { "id": 20, "height": null }
                }
            },
            "1": {
                "width": { "kind": "fixed", "px": 600 },
                "display": "tabbed",
                "active_window_idx": 2,
                "windows": {
                    "2": { "id": 11, "preset_height_idx": null },
                    "1": { "id": 10 }
                }
            }
        }
    });
    let mut snaps = BTreeMap::new();
    snaps.insert(1, saved);
    plugin.import_workspace_snapshots(snaps);

    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce_with_layout(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec![DEFAULT_SCROLL_LAYOUT_ID.to_owned()],
            default_layout: DEFAULT_SCROLL_LAYOUT_ID.to_owned(),
        },
        None,
    );
    for id in [10, 11, 20] {
        let _ = reduce_with_layout(&mut state, Action::WindowAdded { id: WindowId(id) }, None);
    }
    let _ = reduce_with_layout(&mut state, Action::FocusWindow { id: WindowId(11) }, None);

    let input = state.layout_input_for_workspace(1);
    let poses = plugin.compute_poses(&input).expect("migrate + compute");
    assert_eq!(poses[&WindowId(11)].rect.width, 600.0);
    assert!(!poses[&WindowId(11)].hidden);
    assert!(poses[&WindowId(10)].hidden);
    assert_eq!(poses[&WindowId(20)].rect.width, 700.0);
    assert!(poses[&WindowId(20)].rect.x > poses[&WindowId(11)].rect.x);

    let order = plugin
        .query_overview_order(1, &input)
        .expect("overview_order after migration")
        .expect("non-none order");
    assert_eq!(order, vec![WindowId(10), WindowId(11), WindowId(20)]);
}

#[test]
fn non_finite_inputs_invalid_specs_and_unknown_commands_are_safely_rejected() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);

    // Unknown command on an EMPTY workspace must return handled = false.
    let empty_input = state.layout_input_for_workspace(1);
    let unknown_fx = reg
        .on_command(1, "totally_unknown_cmd", &BTreeMap::new(), &empty_input)
        .expect("unknown command must not error");
    assert!(!unknown_fx.handled);

    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);
    let w2_before = pose(&state, 2).rect.width;

    // Invalid relative pixel specs "+64p" and "+64x" must be rejected without mutating width.
    for bad_spec in ["+64p", "+64x", "-10p", "NaN"] {
        let mut args = BTreeMap::new();
        args.insert("spec".to_owned(), LayoutValue::String(bad_spec.to_owned()));
        let input = state.layout_input_for_workspace(1);
        let fx = reg
            .on_command(1, "set_column_width", &args, &input)
            .expect("bad spec must not error");
        assert!(!fx.handled, "spec `{bad_spec}` must be rejected");
        assert_eq!(pose(&state, 2).rect.width, w2_before);
    }

    // Non-finite Float args (NaN / +Inf / -Inf) in index/workspace commands must be rejected safely.
    for bad_num in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let input = state.layout_input_for_workspace(1);
        let mut idx_args = BTreeMap::new();
        idx_args.insert("index".to_owned(), LayoutValue::Float(bad_num));
        assert!(
            !reg.on_command(1, "focus_column_index", &idx_args, &input)
                .expect("focus_column_index NaN/Inf")
                .handled
        );
        assert!(
            !reg.on_command(1, "move_column_to_index", &idx_args, &input)
                .expect("move_column_to_index NaN/Inf")
                .handled
        );
        let mut ws_args = BTreeMap::new();
        ws_args.insert("target".to_owned(), LayoutValue::Float(bad_num));
        assert!(
            !reg.on_command(1, "move_column_to_workspace", &ws_args, &input)
                .expect("move_column_to_workspace NaN/Inf")
                .handled
        );
    }

    // Non-finite event deltas (ResizeFocused, GestureSwipe, ScrollAxis) must never poison poses.
    let _ = reduce_with_layout(
        &mut state,
        Action::ResizeFocused {
            dx: f32::NAN,
            dy: f32::INFINITY,
        },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutGesture {
            phase: GesturePhase::Begin,
            fingers: 3,
            dx: 0.0,
            dy: 0.0,
            vx: 0.0,
            vy: 0.0,
        },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutGesture {
            phase: GesturePhase::Update,
            fingers: 3,
            dx: f32::NAN,
            dy: 0.0,
            vx: 0.0,
            vy: 0.0,
        },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutGesture {
            phase: GesturePhase::End,
            fingers: 3,
            dx: 0.0,
            dy: 0.0,
            vx: f32::INFINITY,
            vy: 0.0,
        },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutScrollAxis {
            dx: f32::NAN,
            dy: f32::NEG_INFINITY,
            modifiers: KeyModifiers {
                mod_key: true,
                shift: false,
                ctrl: false,
            },
        },
        Some(&mut reg),
    );

    for id in [1, 2] {
        let r = pose(&state, id).rect;
        assert!(
            r.x.is_finite() && r.y.is_finite() && r.width.is_finite() && r.height.is_finite(),
            "pose rect for window {id} must stay finite: {r:?}"
        );
    }
}

#[test]
fn many_columns_keep_unfocused_z_index_strictly_below_focused_and_maximized() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    for id in 1..=15 {
        add_win(&mut state, &mut reg, id);
    }

    // Focus column 1 and verify all 14 unfocused columns stay strictly below focused (10).
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1).z_index, 10);
    for id in 2..=15 {
        assert!(
            pose(&state, id).z_index < 10,
            "unfocused column {id} z_index ({}) must stay strictly below focused (10)",
            pose(&state, id).z_index
        );
    }

    // Toggle maximized-to-edges on column 1 -> z_index = 40 strictly above all tiled windows.
    cmd0(&mut state, &mut reg, "toggle_maximize_window_to_edges");
    assert_eq!(pose(&state, 1).z_index, 40);
    for id in 2..=15 {
        assert!(pose(&state, id).z_index < 40);
    }
}

#[test]
fn center_focused_column_override_does_not_bleed_across_workspaces() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    // viewport_w = 1896, inner = 10, col_w = 943, base center_focused_column = "never".
    let vp_center = 12.0 + 1896.0 * 0.5;

    // Workspace 1: 3 columns, override center_focused_column to "always".
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);
    add_win(&mut state, &mut reg, 3);

    let mut always_args = BTreeMap::new();
    always_args.insert("mode".to_owned(), LayoutValue::String("always".to_owned()));
    cmd(
        &mut state,
        &mut reg,
        "set_center_focused_column",
        always_args,
    );

    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    let ws1_c1_center = pose(&state, 1).rect.x + pose(&state, 1).rect.width * 0.5;
    assert!(
        (ws1_c1_center - vp_center).abs() <= 1.0,
        "workspace 1 with `always` override must center column 1: c1_center={ws1_c1_center}, vp_center={vp_center}"
    );

    // Workspace 2: NO override -> MUST continue using base `"never"` (cached base untouched!).
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut reg));
    add_win(&mut state, &mut reg, 10);
    add_win(&mut state, &mut reg, 11);
    add_win(&mut state, &mut reg, 12);

    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(10) },
        Some(&mut reg),
    );
    assert_eq!(
        pose(&state, 10).rect.x,
        12.0,
        "workspace 2 must stay flush left under base `never` mode (no bleed from workspace 1)"
    );
    // Focusing column 2 (already visible) keeps camera_x = 0 under `"never"`.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(11) },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 10).rect.x, 12.0);
    assert_eq!(pose(&state, 11).rect.x, 12.0 + 943.0 + 10.0);

    // Switch back to workspace 1: its `"always"` override must still be intact.
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut reg));
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(2) },
        Some(&mut reg),
    );
    let ws1_c2_center = pose(&state, 2).rect.x + pose(&state, 2).rect.width * 0.5;
    assert!(
        (ws1_c2_center - vp_center).abs() <= 1.0,
        "workspace 1 must retain its `always` override after visiting workspace 2"
    );

    // Switch back to workspace 2 once more to verify base `"never"` still holds.
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut reg));
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(10) },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 10).rect.x, 12.0);
}

#[test]
fn config_cache_invalidates_when_defaults_change() {
    // Part A: End-to-end custom manifest defaults + live reload with updated defaults.
    let tmp = tempfile::tempdir().expect("create temp plugin root");
    let plugin_dir = tmp.path().join("scroll");
    std::fs::create_dir_all(&plugin_dir).expect("create scroll override dir");
    std::fs::copy(
        layouts_dir().join("scroll/layout.luau"),
        plugin_dir.join("layout.luau"),
    )
    .expect("copy layout.luau");
    let manifest_path = plugin_dir.join("manifest.toml");
    std::fs::write(
        &manifest_path,
        r#"
id = "kylver.scroll"
name = "Scroll"
version = "0.2.0"
kind = "layout"
entry = "layout.luau"

[defaults]
default_column_width = "600px"
preset_column_widths = "500px,700px"
always_center_single_column = false
"#,
    )
    .expect("write initial manifest");

    let mut reg = LayoutPluginRegistry::discover(
        vec![tmp.path().to_path_buf()],
        Some(DEFAULT_SCROLL_LAYOUT_ID),
    );
    assert!(reg.is_plugin_loaded());
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce_with_layout(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec![DEFAULT_SCROLL_LAYOUT_ID.to_owned()],
            default_layout: DEFAULT_SCROLL_LAYOUT_ID.to_owned(),
        },
        Some(&mut reg),
    );

    add_win(&mut state, &mut reg, 1);
    assert_eq!(pose(&state, 1).rect.width, 600.0);
    cmd0(&mut state, &mut reg, "switch_preset_column_width");
    assert_eq!(pose(&state, 1).rect.width, 700.0);

    // Update manifest defaults on disk and hot-reload.
    std::fs::write(
        &manifest_path,
        r#"
id = "kylver.scroll"
name = "Scroll"
version = "0.2.0"
kind = "layout"
entry = "layout.luau"

[defaults]
default_column_width = "820px"
preset_column_widths = "450px,950px"
always_center_single_column = false
"#,
    )
    .expect("write updated manifest");
    reg.rescan_and_reload();
    assert!(reg.is_plugin_loaded());

    add_win(&mut state, &mut reg, 2);
    assert_eq!(
        pose(&state, 2).rect.width,
        820.0,
        "new column must reflect updated default_column_width after reload"
    );
    cmd0(&mut state, &mut reg, "switch_preset_column_width");
    assert_eq!(
        pose(&state, 2).rect.width,
        950.0,
        "preset cycling must reflect updated preset_column_widths after reload"
    );

    // Part B: Same loaded Luau module instance (single VM) receiving mutated, newly-allocated,
    // and frozen `ctx.defaults` tables across consecutive calls.
    let source = std::fs::read_to_string(layouts_dir().join("scroll/layout.luau"))
        .expect("read scroll layout.luau");
    let lua = mlua::Lua::new();
    lua.sandbox(true).expect("enable Luau sandbox");
    let module: mlua::Table = lua
        .load(&source)
        .set_name("@kylver.scroll/layout.luau")
        .eval()
        .expect("eval scroll layout module");
    lua.globals()
        .set("ScrollLayout", module)
        .expect("expose ScrollLayout to test driver");

    let driver = r#"
        local function make_win(id, focused)
            return {
                id = id,
                order = id,
                focused = focused,
                weight = 1.0,
                committed = { width = 0, height = 0 },
                app_id = "test",
                title = "test",
                floating = false,
                fullscreen = false,
            }
        end

        local function make_ctx(ws, wins, focused_id, defaults)
            return {
                workspace = ws,
                output = { width = 1920, height = 1080 },
                gaps = { outer = 12, inner = 10, top_inset = 0 },
                master_ratio = 0.5,
                focused_id = focused_id,
                windows = wins,
                defaults = defaults,
            }
        end

        -- 1. Initial unfrozen defaults table.
        local defaults = {
            default_column_width = "600px",
            preset_column_widths = "500px,800px",
            always_center_single_column = false,
        }
        local ctx1 = make_ctx(1, { make_win(1, true) }, 1, defaults)
        local ws1 = ScrollLayout.init_workspace(ctx1)
        local poses = ScrollLayout.compute(ctx1, ws1)
        assert(poses[1].rect.width == 600, "initial default_column_width must be 600")

        ws1 = ScrollLayout.on_command(ws1, "switch_preset_column_width", {}, ctx1)
        poses = ScrollLayout.compute(ctx1, ws1)
        assert(poses[1].rect.width == 800, "initial preset_column_widths must cycle to 800")

        -- 2. In-place mutation of the SAME unfrozen defaults table must invalidate the cache.
        defaults.default_column_width = "720px"
        defaults.preset_column_widths = "400px,1000px"
        local ctx2 = make_ctx(1, { make_win(1, false), make_win(2, true) }, 2, defaults)
        poses = ScrollLayout.compute(ctx2, ws1)
        assert(poses[2].rect.width == 720, "in-place default_column_width mutation must invalidate cache")

        ws1 = ScrollLayout.on_command(ws1, "switch_preset_column_width", {}, ctx2)
        poses = ScrollLayout.compute(ctx2, ws1)
        assert(poses[2].rect.width == 1000, "in-place preset_column_widths mutation must invalidate cache")

        -- 3. Mutate the same unfrozen table again and THEN freeze it before calling:
        -- must NOT falsely hit the frozen fast path with stale cached values!
        defaults.default_column_width = "640px"
        table.freeze(defaults)
        local ctx3 = make_ctx(1, { make_win(1, false), make_win(2, false), make_win(3, true) }, 3, defaults)
        poses = ScrollLayout.compute(ctx3, ws1)
        assert(poses[3].rect.width == 640, "mutation before table.freeze must invalidate cache")

        -- Second call with the same frozen table exercises the O(1) frozen fast path.
        local poses_fast = ScrollLayout.compute(ctx3, ws1)
        assert(poses_fast[3].rect.width == 640, "frozen fast path must return consistent width")

        -- 4. Workspace override combined with swapping to a DIFFERENT frozen defaults table
        -- (including new strut_left + new presets) must invalidate both base and override views.
        local ws_override = ScrollLayout.init_workspace(ctx3)
        ws_override = ScrollLayout.on_command(ws_override, "set_center_focused_column", { mode = "always" }, ctx3)

        local frozen_v2 = table.freeze({
            default_column_width = "900px",
            preset_column_widths = "550px,1100px",
            strut_left = 40,
            always_center_single_column = false,
        })
        local ctx4 = make_ctx(2, { make_win(10, true), make_win(11, false) }, 10, frozen_v2)
        poses = ScrollLayout.compute(ctx4, ws_override)
        assert(poses[10].rect.width == 900, "new frozen defaults must update default_column_width")
        -- With strut_left = 40, outer = 12 => vp.x0 = 52, vp.w = 1920 - 40 - 24 = 1856.
        -- Under workspace `always` override, window 10 (width 900) must be centered around 52 + 1856/2 = 980.
        local expected_center = 52 + 1856 * 0.5
        local actual_center = poses[10].rect.x + poses[10].rect.width * 0.5
        assert(
            math.abs(actual_center - expected_center) <= 1.0,
            "override config must pick up new strut_left while keeping always-centering"
        )

        ws_override = ScrollLayout.on_command(ws_override, "switch_preset_column_width", {}, ctx4)
        poses = ScrollLayout.compute(ctx4, ws_override)
        assert(poses[10].rect.width == 1100, "new frozen defaults must update preset_column_widths")
    "#;

    lua.load(driver)
        .set_name("@scroll_config_cache_test")
        .exec()
        .expect("in-VM scroll config cache invalidation checks must pass");
}

#[test]
fn floating_focus_leaves_background_tiled_strip_untouched_and_resizes_floating_window() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);
    add_win(&mut state, &mut reg, 3);

    // Float window 3; it stays focused above the tiled strip of columns [1] and [2].
    let _ = reduce_with_layout(
        &mut state,
        Action::ToggleFloating { id: WindowId(3) },
        Some(&mut reg),
    );
    assert!(win(&state, 3).floating);
    assert_eq!(state.focused_window(), Some(WindowId(3)));

    let w1_before = pose(&state, 1).clone();
    let w2_before = pose(&state, 2).clone();
    let w3_before = pose(&state, 3).clone();
    let order_before = ws_order(&state, &mut reg, 1);
    assert_eq!(w1_before.rect.width, 943.0);
    assert_eq!(w2_before.rect.width, 943.0);
    assert_ne!(w1_before.rect.x, w2_before.rect.x);
    assert_eq!(order_before, vec![WindowId(1), WindowId(2)]);

    // Focused-column and focused-window commands must return `handled = false` and must NOT
    // mutate background tiled columns or camera when a floating window is focused.
    let column_commands: Vec<(&str, BTreeMap<String, LayoutValue>)> = vec![
        ("consume_or_expel_right", BTreeMap::new()),
        ("consume_or_expel_left", BTreeMap::new()),
        ("consume_window_into_column", BTreeMap::new()),
        ("expel_window_from_column", BTreeMap::new()),
        ("maximize_column", BTreeMap::new()),
        ("expand_column_to_available_width", BTreeMap::new()),
        ("toggle_maximize_window_to_edges", BTreeMap::new()),
        ("switch_preset_column_width", BTreeMap::new()),
        (
            "set_column_width",
            BTreeMap::from([("spec".to_owned(), LayoutValue::String("1000px".to_owned()))]),
        ),
        ("switch_preset_window_height", BTreeMap::new()),
        ("reset_window_height", BTreeMap::new()),
        (
            "set_window_height",
            BTreeMap::from([("spec".to_owned(), LayoutValue::String("400px".to_owned()))]),
        ),
        ("toggle_column_tabbed_display", BTreeMap::new()),
        ("center_column", BTreeMap::new()),
        ("center_visible_columns", BTreeMap::new()),
        ("move_column_to_first", BTreeMap::new()),
        ("move_column_to_last", BTreeMap::new()),
        (
            "move_column_to_index",
            BTreeMap::from([("index".to_owned(), LayoutValue::Int(2))]),
        ),
        (
            "move_column_to_workspace",
            BTreeMap::from([("target".to_owned(), LayoutValue::Int(2))]),
        ),
    ];

    for (command, args) in column_commands {
        let input = state.layout_input_for_workspace(1);
        let fx = reg
            .on_command(1, command, &args, &input)
            .expect("on_command must not error");
        assert!(
            !fx.handled,
            "command `{command}` must return handled = false when a floating window is focused"
        );
        let _ = cmd(&mut state, &mut reg, command, args);
        assert_eq!(
            pose(&state, 1),
            &w1_before,
            "command `{command}` must not mutate tiled window 1"
        );
        assert_eq!(
            pose(&state, 2),
            &w2_before,
            "command `{command}` must not mutate tiled window 2"
        );
        assert_eq!(win(&state, 1).workspace, 1);
        assert_eq!(win(&state, 2).workspace, 1);
        assert_eq!(state.active_workspace(), 1);
        assert_eq!(state.focused_window(), Some(WindowId(3)));
        assert_eq!(ws_order(&state, &mut reg, 1), order_before);
    }

    // `MoveDirection` and `Mod+Ctrl+Scroll` must not swap or move background tiled columns.
    for dir in [
        Direction::Left,
        Direction::Right,
        Direction::Up,
        Direction::Down,
    ] {
        let _ = reduce_with_layout(&mut state, Action::MoveDirection(dir), Some(&mut reg));
        assert_eq!(pose(&state, 1), &w1_before);
        assert_eq!(pose(&state, 2), &w2_before);
        assert_eq!(win(&state, 1).workspace, 1);
        assert_eq!(win(&state, 2).workspace, 1);
        assert_eq!(state.active_workspace(), 1);
        assert_eq!(state.focused_window(), Some(WindowId(3)));
        assert_eq!(ws_order(&state, &mut reg, 1), order_before);
    }
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutScrollAxis {
            dx: 0.0,
            dy: 1.0,
            modifiers: KeyModifiers {
                mod_key: true,
                shift: false,
                ctrl: true,
            },
        },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1), &w1_before);
    assert_eq!(pose(&state, 2), &w2_before);
    assert_eq!(ws_order(&state, &mut reg, 1), order_before);

    // `ResizeFocused` must return `handled = false` from scroll layout so `kylver-core`'s
    // floating fallback resizes window 3 while keeping tiled windows 1 and 2 untouched.
    let resize_effects = reduce_with_layout(
        &mut state,
        Action::ResizeFocused {
            dx: 100.0,
            dy: 50.0,
        },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1), &w1_before);
    assert_eq!(pose(&state, 2), &w2_before);
    assert!(
        (pose(&state, 3).rect.width - (w3_before.rect.width + 100.0)).abs() <= 1.0,
        "floating window 3 width must grow by +100: before={}, after={}",
        w3_before.rect.width,
        pose(&state, 3).rect.width
    );
    assert!(
        (pose(&state, 3).rect.height - (w3_before.rect.height + 50.0)).abs() <= 1.0,
        "floating window 3 height must grow by +50: before={}, after={}",
        w3_before.rect.height,
        pose(&state, 3).rect.height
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
    let w3_resized = pose(&state, 3).rect;
    let _ = reduce_with_layout(
        &mut state,
        Action::ResizeFocused {
            dx: f32::NAN,
            dy: f32::INFINITY,
        },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 3).rect, w3_resized);

    // Workspace-level and explicit strip-focus commands still work while a floating window
    // is focused.
    let center_args =
        BTreeMap::from([("mode".to_owned(), LayoutValue::String("always".to_owned()))]);
    let center_fx = reg
        .on_command(
            1,
            "set_center_focused_column",
            &center_args,
            &state.layout_input_for_workspace(1),
        )
        .expect("set_center_focused_column must not error");
    assert!(center_fx.handled);

    cmd0(&mut state, &mut reg, "focus_column_first");
    assert_eq!(state.focused_window(), Some(WindowId(1)));
    assert_eq!(pose(&state, 1).rect.width, 943.0);

    // Once focus is back on tiled window 1, scroll column commands and resize work as normal.
    cmd0(&mut state, &mut reg, "maximize_column");
    assert_eq!(pose(&state, 1).rect.width, 1896.0);
    let _ = reduce_with_layout(
        &mut state,
        Action::ResizeFocused {
            dx: -100.0,
            dy: 0.0,
        },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1).rect.width, 1796.0);
}

#[test]
fn only_floating_window_on_workspace_rejects_column_commands_and_allows_resize() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    let _ = reduce_with_layout(
        &mut state,
        Action::ToggleFloating { id: WindowId(1) },
        Some(&mut reg),
    );
    assert!(win(&state, 1).floating);
    assert_eq!(state.focused_window(), Some(WindowId(1)));
    assert!(ws_order(&state, &mut reg, 1).is_empty());

    let before = pose(&state, 1).rect;
    for command in [
        "maximize_column",
        "consume_or_expel_right",
        "switch_preset_column_width",
        "center_column",
    ] {
        let fx = reg
            .on_command(
                1,
                command,
                &BTreeMap::new(),
                &state.layout_input_for_workspace(1),
            )
            .expect("on_command must not error");
        assert!(
            !fx.handled,
            "`{command}` must return handled = false when only a floating window exists"
        );
    }

    let _ = reduce_with_layout(
        &mut state,
        Action::ResizeFocused {
            dx: 80.0,
            dy: -40.0,
        },
        Some(&mut reg),
    );
    assert!((pose(&state, 1).rect.width - (before.width + 80.0)).abs() <= 1.0);
    assert!((pose(&state, 1).rect.height - (before.height - 40.0)).abs() <= 1.0);
}

#[test]
fn floating_focus_direction_navigates_floating_windows_without_touching_tiled_strip_or_switching_workspace()
 {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);
    add_win(&mut state, &mut reg, 3);
    add_win(&mut state, &mut reg, 4);

    // Float windows 3 (left) and 4 (right) above tiled columns [1] and [2], with window 3 focused.
    let _ = reduce_with_layout(
        &mut state,
        Action::SetFloatingRect {
            id: WindowId(3),
            rect: Rect::new(100.0, 100.0, 400.0, 300.0),
        },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::SetFloatingRect {
            id: WindowId(4),
            rect: Rect::new(700.0, 100.0, 400.0, 300.0),
        },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(3) },
        Some(&mut reg),
    );

    assert!(!win(&state, 1).floating);
    assert!(!win(&state, 2).floating);
    assert!(win(&state, 3).floating);
    assert!(win(&state, 4).floating);
    assert_eq!(state.focused_window(), Some(WindowId(3)));
    assert_eq!(state.active_workspace(), 1);

    let w1_before = pose(&state, 1).clone();
    let w2_before = pose(&state, 2).clone();
    let order_before = ws_order(&state, &mut reg, 1);
    assert_eq!(order_before, vec![WindowId(1), WindowId(2)]);

    // Scroll layout must decline `FocusDirection` (`handled = false`) in all four directions
    // whenever a floating window is focused so `kylver-core`'s directional fallback runs.
    for dir in [
        Direction::Left,
        Direction::Right,
        Direction::Up,
        Direction::Down,
    ] {
        let fx = reg
            .on_event(
                1,
                &LayoutEvent::FocusDirection { dir },
                &state.layout_input_for_workspace(1),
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
    let scroll_fx = reg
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
            &state.layout_input_for_workspace(1),
        )
        .expect("scroll_axis must not error");
    assert!(!scroll_fx.handled);
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutScrollAxis {
            dx: 0.0,
            dy: -1.0,
            modifiers: KeyModifiers {
                mod_key: true,
                shift: false,
                ctrl: false,
            },
        },
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(3)));
    assert_eq!(pose(&state, 1), &w1_before);
    assert_eq!(pose(&state, 2), &w2_before);

    // Repro bullet 1: Right from floating window 3 (x=100) focuses floating window 4 (x=700).
    let right_fx = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Right),
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(4)));
    assert_eq!(state.active_workspace(), 1);
    assert!(
        pose(&state, 4).z_index > pose(&state, 3).z_index,
        "newly focused floating window 4 must be raised above floating window 3"
    );
    assert!(right_fx.contains(&Effect::SetKeyboardFocus {
        id: Some(WindowId(4))
    }));
    assert_eq!(pose(&state, 1), &w1_before);
    assert_eq!(pose(&state, 2), &w2_before);

    // Right again from rightmost floating window 4 stays on 4 (never jumps into tiled strip).
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Right),
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(4)));
    assert_eq!(state.active_workspace(), 1);

    // Left from floating window 4 returns focus to floating window 3.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Left),
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(3)));
    assert_eq!(state.active_workspace(), 1);

    // Repro bullet 2: Left from leftmost floating window 3 must NOT jump to tiled window 1 or 2.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Left),
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(3)));
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(pose(&state, 1), &w1_before);
    assert_eq!(pose(&state, 2), &w2_before);

    // Repro bullet 3: Down / Up from floating window 3 must NOT switch workspaces or clear focus.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Down),
        Some(&mut reg),
    );
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(WindowId(3)));
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Up),
        Some(&mut reg),
    );
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(WindowId(3)));
    assert_eq!(pose(&state, 1), &w1_before);
    assert_eq!(pose(&state, 2), &w2_before);
    assert_eq!(ws_order(&state, &mut reg, 1), order_before);

    // Vertical floating-to-floating navigation: add floating window 5 directly below window 3.
    add_win(&mut state, &mut reg, 5);
    let _ = reduce_with_layout(
        &mut state,
        Action::SetFloatingRect {
            id: WindowId(5),
            rect: Rect::new(100.0, 500.0, 400.0, 300.0),
        },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(3) },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Down),
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(5)));
    assert_eq!(state.active_workspace(), 1);
    // Down from bottommost floating window 5 stays on 5 without switching workspace.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Down),
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(5)));
    assert_eq!(state.active_workspace(), 1);
    // Up returns to floating window 3.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Up),
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(3)));

    // Once focus returns to the tiled strip, normal scroll directional focus and workspace-edge
    // switching still work as before.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(2) },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Left),
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(1)));
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Right),
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(2)));
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Down),
        Some(&mut reg),
    );
    assert_eq!(state.active_workspace(), 2);
}

#[test]
fn only_floating_windows_on_workspace_focus_direction_navigates_between_them() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);

    let _ = reduce_with_layout(
        &mut state,
        Action::SetFloatingRect {
            id: WindowId(1),
            rect: Rect::new(100.0, 100.0, 400.0, 300.0),
        },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::SetFloatingRect {
            id: WindowId(2),
            rect: Rect::new(700.0, 100.0, 400.0, 300.0),
        },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );

    assert!(win(&state, 1).floating);
    assert!(win(&state, 2).floating);
    assert!(ws_order(&state, &mut reg, 1).is_empty());
    assert_eq!(state.focused_window(), Some(WindowId(1)));

    // Scroll layout declines FocusDirection even when `#state.columns == 0` because a floating
    // window is focused.
    for dir in [
        Direction::Left,
        Direction::Right,
        Direction::Up,
        Direction::Down,
    ] {
        let fx = reg
            .on_event(
                1,
                &LayoutEvent::FocusDirection { dir },
                &state.layout_input_for_workspace(1),
            )
            .expect("focus_direction must not error");
        assert!(
            !fx.handled,
            "scroll layout must return handled = false for FocusDirection({dir:?}) on floating-only workspace"
        );
        assert_eq!(fx.switch_workspace, None);
    }

    // Repro bullet 4: Right moves focus from floating window 1 to floating window 2.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Right),
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(2)));
    assert_eq!(state.active_workspace(), 1);

    // Left moves focus back from floating window 2 to floating window 1.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Left),
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(1)));
    assert_eq!(state.active_workspace(), 1);

    // Down / Up do not switch workspaces while floating windows are focused.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Down),
        Some(&mut reg),
    );
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(WindowId(1)));
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Up),
        Some(&mut reg),
    );
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(WindowId(1)));

    // On a genuinely empty workspace (no tiled or floating windows), Down still switches workspace.
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut reg));
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), None);
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Down),
        Some(&mut reg),
    );
    assert_eq!(state.active_workspace(), 3);
}

#[test]
fn odd_viewport_two_half_columns_stay_visible_without_camera_shift() {
    let outer = 12.0_f32;
    let inner = 10.0_f32;

    let (mut state, mut reg) = new_scroll_harness(1517, 853);
    let mut next_ws = 1_u32;
    let mut next_id = 1_u64;

    for (out_w, out_h, expected_col_w) in [
        (1517, 853, 741.0_f32),
        (1707, 960, 836.0_f32),
        (1536, 864, 751.0_f32),
        (1600, 900, 783.0_f32),
    ] {
        let _ = reduce_with_layout(
            &mut state,
            Action::OutputResized(Size::new(out_w, out_h)),
            Some(&mut reg),
        );
        let vp_left = outer;
        let vp_w = out_w as f32 - outer * 2.0;
        let vp_right = vp_left + vp_w;

        for mode in ["on-overflow", "never"] {
            let ws = next_ws;
            next_ws += 1;
            let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(ws), Some(&mut reg));

            let mut mode_args = BTreeMap::new();
            mode_args.insert("mode".to_owned(), LayoutValue::String(mode.to_owned()));
            cmd(&mut state, &mut reg, "set_center_focused_column", mode_args);

            let id1 = next_id;
            let id2 = next_id + 1;
            next_id += 2;
            add_win(&mut state, &mut reg, id1);
            add_win(&mut state, &mut reg, id2);

            let r1_f2 = pose(&state, id1).rect;
            let r2_f2 = pose(&state, id2).rect;
            assert_eq!(
                r1_f2.width, expected_col_w,
                "{out_w}x{out_h} ({mode}): col 1 width"
            );
            assert_eq!(
                r2_f2.width, expected_col_w,
                "{out_w}x{out_h} ({mode}): col 2 width"
            );
            assert!(
                r1_f2.width + inner + r2_f2.width <= vp_w,
                "{out_w}x{out_h} ({mode}): two 0.5 columns must not overflow viewport {vp_w}"
            );
            assert!(
                r1_f2.x >= vp_left && r1_f2.x + r1_f2.width <= vp_right,
                "{out_w}x{out_h} ({mode}, focus=2): col 1 must be fully visible: {r1_f2:?} in [{vp_left}, {vp_right}]"
            );
            assert!(
                r2_f2.x >= vp_left && r2_f2.x + r2_f2.width <= vp_right,
                "{out_w}x{out_h} ({mode}, focus=2): col 2 must be fully visible: {r2_f2:?} in [{vp_left}, {vp_right}]"
            );
            assert!(pose(&state, id1).hover_focusable);
            assert!(pose(&state, id2).hover_focusable);

            // Switching focus back to column 1 must keep both columns visible with zero camera shift.
            let _ = reduce_with_layout(
                &mut state,
                Action::FocusWindow { id: WindowId(id1) },
                Some(&mut reg),
            );
            let r1_f1 = pose(&state, id1).rect;
            let r2_f1 = pose(&state, id2).rect;
            assert_eq!(
                r1_f1, r1_f2,
                "{out_w}x{out_h} ({mode}): focusing col 1 must not shift camera"
            );
            assert_eq!(
                r2_f1, r2_f2,
                "{out_w}x{out_h} ({mode}): focusing col 1 must not shift col 2"
            );

            // Switching focus back to column 2 must also keep camera completely stationary.
            let _ = reduce_with_layout(
                &mut state,
                Action::FocusWindow { id: WindowId(id2) },
                Some(&mut reg),
            );
            assert_eq!(pose(&state, id1).rect, r1_f2);
            assert_eq!(pose(&state, id2).rect, r2_f2);
        }
    }

    // Verify the `"auto"` width fallback (uncommitted client -> 0.5 proportion) at 1517x853.
    let _ = reduce_with_layout(
        &mut state,
        Action::OutputResized(Size::new(1517, 853)),
        Some(&mut reg),
    );
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(next_ws), Some(&mut reg));
    let mut mode_args = BTreeMap::new();
    mode_args.insert(
        "mode".to_owned(),
        LayoutValue::String("on-overflow".to_owned()),
    );
    cmd(&mut state, &mut reg, "set_center_focused_column", mode_args);
    let auto1 = next_id;
    let auto2 = next_id + 1;
    for id in [auto1, auto2] {
        add_win(&mut state, &mut reg, id);
        let mut auto_args = BTreeMap::new();
        auto_args.insert("spec".to_owned(), LayoutValue::String("auto".to_owned()));
        cmd(&mut state, &mut reg, "set_column_width", auto_args);
    }
    let r1 = pose(&state, auto1).rect;
    let r2 = pose(&state, auto2).rect;
    assert_eq!(r1.width, 741.0);
    assert_eq!(r2.width, 741.0);
    assert!(r1.x >= outer && r2.x + r2.width <= 1517.0 - outer);

    // Verify odd working-area width caused by an odd strut on an even output (1920 -> vp.w = 1895).
    let tmp = tempfile::tempdir().expect("create temp plugin root");
    let plugin_dir = tmp.path().join("scroll");
    std::fs::create_dir_all(&plugin_dir).expect("create scroll override dir");
    std::fs::copy(
        layouts_dir().join("scroll/layout.luau"),
        plugin_dir.join("layout.luau"),
    )
    .expect("copy layout.luau");
    std::fs::write(
        plugin_dir.join("manifest.toml"),
        r#"
id = "kylver.scroll"
name = "Scroll"
version = "0.2.0"
kind = "layout"
entry = "layout.luau"

[defaults]
default_column_width = "0.5"
center_focused_column = "on-overflow"
strut_left = 1
"#,
    )
    .expect("write manifest with odd strut");
    let mut strut_reg = LayoutPluginRegistry::discover(
        vec![tmp.path().to_path_buf()],
        Some(DEFAULT_SCROLL_LAYOUT_ID),
    );
    assert!(strut_reg.is_plugin_loaded());
    let mut strut_state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce_with_layout(
        &mut strut_state,
        Action::SetAvailableLayouts {
            layouts: vec![DEFAULT_SCROLL_LAYOUT_ID.to_owned()],
            default_layout: DEFAULT_SCROLL_LAYOUT_ID.to_owned(),
        },
        Some(&mut strut_reg),
    );
    add_win(&mut strut_state, &mut strut_reg, 1);
    add_win(&mut strut_state, &mut strut_reg, 2);
    // vp.x0 = 13, vp.w = 1920 - 1 - 24 = 1895 => floor((1895 + 10) * 0.5 - 10 + 1e-6) = 942.
    let sr1 = pose(&strut_state, 1).rect;
    let sr2 = pose(&strut_state, 2).rect;
    assert_eq!(sr1.width, 942.0);
    assert_eq!(sr2.width, 942.0);
    assert!(sr1.x >= 13.0 && sr2.x + sr2.width <= 13.0 + 1895.0);
    let _ = reduce_with_layout(
        &mut strut_state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut strut_reg),
    );
    assert_eq!(pose(&strut_state, 1).rect, sr1);
    assert_eq!(pose(&strut_state, 2).rect, sr2);
}

#[test]
fn proportional_thirds_and_full_width_never_overflow_across_viewport_widths() {
    let outer = 12.0_f32;
    let inner = 10.0_f32;

    let (mut state, mut reg) = new_scroll_harness(1517, 900);
    let mut next_ws = 1_u32;
    let mut next_id = 1_u64;

    // Cover all three mod-3 remainders of (vp_w + inner) around odd/fractional-scale widths.
    for out_w in [1517, 1518, 1519, 1707, 1708, 1709, 1920, 1921, 1922] {
        let _ = reduce_with_layout(
            &mut state,
            Action::OutputResized(Size::new(out_w, 900)),
            Some(&mut reg),
        );
        let vp_left = outer;
        let vp_w = out_w as f32 - outer * 2.0;
        let vp_right = vp_left + vp_w;

        for spec in ["0.3333333333", "0.33333"] {
            let ws = next_ws;
            next_ws += 1;
            let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(ws), Some(&mut reg));

            let mut mode_args = BTreeMap::new();
            mode_args.insert(
                "mode".to_owned(),
                LayoutValue::String("on-overflow".to_owned()),
            );
            cmd(&mut state, &mut reg, "set_center_focused_column", mode_args);

            let ids = [next_id, next_id + 1, next_id + 2];
            next_id += 3;
            for id in ids {
                add_win(&mut state, &mut reg, id);
                let mut w_args = BTreeMap::new();
                w_args.insert("spec".to_owned(), LayoutValue::String(spec.to_owned()));
                cmd(&mut state, &mut reg, "set_column_width", w_args);
            }

            let total = pose(&state, ids[0]).rect.width
                + pose(&state, ids[1]).rect.width
                + pose(&state, ids[2]).rect.width
                + inner * 2.0;
            assert!(
                total <= vp_w,
                "out_w={out_w} spec={spec}: three 1/3 columns overflowed viewport ({total} > {vp_w})"
            );
            if spec == "0.3333333333" && ((out_w - 24 + 10) % 3 == 0) {
                assert_eq!(
                    total, vp_w,
                    "out_w={out_w}: exact 1/3 columns should fill divisible viewport width"
                );
            }

            let snap: [Rect; 3] = [
                pose(&state, ids[0]).rect,
                pose(&state, ids[1]).rect,
                pose(&state, ids[2]).rect,
            ];
            for r in snap {
                assert!(
                    r.x >= vp_left && r.x + r.width <= vp_right,
                    "out_w={out_w} spec={spec}: column must fit in [{vp_left}, {vp_right}]: {r:?}"
                );
            }

            // Cycling focus across all three columns must not shift camera.
            for id in [ids[0], ids[1], ids[2], ids[0]] {
                let _ = reduce_with_layout(
                    &mut state,
                    Action::FocusWindow { id: WindowId(id) },
                    Some(&mut reg),
                );
                assert_eq!(
                    [
                        pose(&state, ids[0]).rect,
                        pose(&state, ids[1]).rect,
                        pose(&state, ids[2]).rect,
                    ],
                    snap,
                    "out_w={out_w} spec={spec}: focusing col {id} must not shift camera"
                );
            }
        }
    }

    // Single 1.0 (100%) column must still fill the full working area width across odd & even widths.
    for out_w in [1517, 1707, 1920] {
        let _ = reduce_with_layout(
            &mut state,
            Action::OutputResized(Size::new(out_w, 900)),
            Some(&mut reg),
        );
        let vp_w = out_w as f32 - outer * 2.0;
        for spec in ["1.0", "100%"] {
            let ws = next_ws;
            next_ws += 1;
            let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(ws), Some(&mut reg));
            let id = next_id;
            next_id += 1;
            add_win(&mut state, &mut reg, id);
            let mut w_args = BTreeMap::new();
            w_args.insert("spec".to_owned(), LayoutValue::String(spec.to_owned()));
            cmd(&mut state, &mut reg, "set_column_width", w_args);
            let r = pose(&state, id).rect;
            assert_eq!(
                r.width, vp_w,
                "out_w={out_w} spec={spec}: 1.0 column must fill full viewport width"
            );
            assert_eq!(r.x, outer);
        }
    }
}

#[test]
fn keyboard_column_resize_clamps_to_viewport_width_without_accumulation() {
    // Output 1920x1080, outer = 12, inner = 10 => viewport_w = 1896.
    // Issue #23 repro: 30 presses of +100px previously left the column at 3943px.
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    assert_eq!(pose(&state, 1).rect.width, 943.0);

    for _ in 0..30 {
        let _ = reduce_with_layout(
            &mut state,
            Action::ResizeFocused { dx: 100.0, dy: 0.0 },
            Some(&mut reg),
        );
    }
    let at_max = pose(&state, 1);
    assert_eq!(
        at_max.rect.width, 1896.0,
        "repeated +100px keyboard resize must clamp at working area width (vp.w)"
    );
    assert_eq!(at_max.rect.x, 12.0);
    assert!(at_max.hover_focusable);

    // One -100px press must shrink immediately from vp.w (no hidden accumulation past vp.w).
    let _ = reduce_with_layout(
        &mut state,
        Action::ResizeFocused {
            dx: -100.0,
            dy: 0.0,
        },
        Some(&mut reg),
    );
    assert_eq!(
        pose(&state, 1).rect.width,
        1796.0,
        "single -100px after upper clamp must shrink immediately from vp.w"
    );

    // Repeated -100px presses clamp at MIN_COL_WIDTH_PX (160) with no hidden underflow.
    for _ in 0..30 {
        let _ = reduce_with_layout(
            &mut state,
            Action::ResizeFocused {
                dx: -100.0,
                dy: 0.0,
            },
            Some(&mut reg),
        );
    }
    assert_eq!(pose(&state, 1).rect.width, 160.0);
    let _ = reduce_with_layout(
        &mut state,
        Action::ResizeFocused { dx: 100.0, dy: 0.0 },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1).rect.width, 260.0);

    // Multi-column workspace: growing col 1 clamps at vp.w without disturbing col 2.
    add_win(&mut state, &mut reg, 2);
    assert_eq!(pose(&state, 2).rect.width, 943.0);
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    for _ in 0..30 {
        let _ = reduce_with_layout(
            &mut state,
            Action::ResizeFocused { dx: 100.0, dy: 0.0 },
            Some(&mut reg),
        );
    }
    assert_eq!(pose(&state, 1).rect.width, 1896.0);
    assert_eq!(pose(&state, 2).rect.width, 943.0);
    let _ = reduce_with_layout(
        &mut state,
        Action::ResizeFocused {
            dx: -100.0,
            dy: 0.0,
        },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1).rect.width, 1796.0);

    // Respects configured struts: working area width = 1920 - 40 - 60 - 24 = 1796.
    let tmp = tempfile::tempdir().expect("create temp plugin root");
    let plugin_dir = tmp.path().join("scroll");
    std::fs::create_dir_all(&plugin_dir).expect("create scroll override dir");
    std::fs::copy(
        layouts_dir().join("scroll/layout.luau"),
        plugin_dir.join("layout.luau"),
    )
    .expect("copy layout.luau");
    std::fs::write(
        plugin_dir.join("manifest.toml"),
        r#"
id = "kylver.scroll"
name = "Scroll"
version = "0.2.0"
kind = "layout"
entry = "layout.luau"

[defaults]
default_column_width = "0.5"
strut_left = 40
strut_right = 60
"#,
    )
    .expect("write manifest with struts");
    let mut strut_reg = LayoutPluginRegistry::discover(
        vec![tmp.path().to_path_buf()],
        Some(DEFAULT_SCROLL_LAYOUT_ID),
    );
    assert!(strut_reg.is_plugin_loaded());
    let mut strut_state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce_with_layout(
        &mut strut_state,
        Action::SetAvailableLayouts {
            layouts: vec![DEFAULT_SCROLL_LAYOUT_ID.to_owned()],
            default_layout: DEFAULT_SCROLL_LAYOUT_ID.to_owned(),
        },
        Some(&mut strut_reg),
    );
    add_win(&mut strut_state, &mut strut_reg, 1);
    for _ in 0..30 {
        let _ = reduce_with_layout(
            &mut strut_state,
            Action::ResizeFocused { dx: 100.0, dy: 0.0 },
            Some(&mut strut_reg),
        );
    }
    assert_eq!(pose(&strut_state, 1).rect.width, 1796.0);
    let _ = reduce_with_layout(
        &mut strut_state,
        Action::ResizeFocused {
            dx: -100.0,
            dy: 0.0,
        },
        Some(&mut strut_reg),
    );
    assert_eq!(pose(&strut_state, 1).rect.width, 1696.0);
}

#[test]
fn set_column_width_interactive_resize_and_fixed_widths_clamp_to_viewport() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    // viewport_w = 1896.
    add_win(&mut state, &mut reg, 1);

    // 1. Relative pixel `set_column_width` (+100px / -100px and bare +100 / -100).
    for _ in 0..30 {
        let mut args = BTreeMap::new();
        args.insert("spec".to_owned(), LayoutValue::String("+100px".to_owned()));
        cmd(&mut state, &mut reg, "set_column_width", args);
    }
    assert_eq!(pose(&state, 1).rect.width, 1896.0);
    let mut shrink_px = BTreeMap::new();
    shrink_px.insert("spec".to_owned(), LayoutValue::String("-100px".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", shrink_px);
    assert_eq!(pose(&state, 1).rect.width, 1796.0);

    for _ in 0..10 {
        let mut args = BTreeMap::new();
        args.insert("spec".to_owned(), LayoutValue::String("+100".to_owned()));
        cmd(&mut state, &mut reg, "set_column_width", args);
    }
    assert_eq!(pose(&state, 1).rect.width, 1896.0);

    // 2. Relative percentage `set_column_width` (+10% / -10%).
    for _ in 0..20 {
        let mut args = BTreeMap::new();
        args.insert("spec".to_owned(), LayoutValue::String("+10%".to_owned()));
        cmd(&mut state, &mut reg, "set_column_width", args);
    }
    assert_eq!(pose(&state, 1).rect.width, 1896.0);
    let mut shrink_pct = BTreeMap::new();
    shrink_pct.insert("spec".to_owned(), LayoutValue::String("-10%".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", shrink_pct);
    assert!(pose(&state, 1).rect.width < 1896.0);

    // 3. Oversized absolute pixel `set_column_width` clamps stored fixed px to vp.w.
    let mut huge_px = BTreeMap::new();
    huge_px.insert("spec".to_owned(), LayoutValue::String("5000px".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", huge_px);
    assert_eq!(pose(&state, 1).rect.width, 1896.0);
    // Growing the output afterwards must stay at 1896 (not jump to 2536 from an unclamped 5000px).
    let _ = reduce_with_layout(
        &mut state,
        Action::OutputResized(Size::new(2560, 1080)),
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1).rect.width, 1896.0);
    let _ = reduce_with_layout(
        &mut state,
        Action::OutputResized(Size::new(1920, 1080)),
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::ResizeFocused {
            dx: -100.0,
            dy: 0.0,
        },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1).rect.width, 1796.0);

    // 4. Interactive resize drag far past right edge clamps at vp.w with no accumulation.
    let start_w = pose(&state, 1).rect.width;
    let _ = reduce_with_layout(
        &mut state,
        Action::BeginResize {
            window: WindowId(1),
            pointer: (start_w, 500.0),
            edges: Some(ResizeEdges::RIGHT),
        },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::UpdateGrab {
            pointer: (start_w + 3000.0, 500.0),
        },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1).rect.width, 1896.0);
    let _ = reduce_with_layout(&mut state, Action::EndGrab, Some(&mut reg));
    assert_eq!(pose(&state, 1).rect.width, 1896.0);
    let _ = reduce_with_layout(
        &mut state,
        Action::ResizeFocused {
            dx: -100.0,
            dy: 0.0,
        },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1).rect.width, 1796.0);

    // 5. Existing fixed width clamps dynamically when output shrinks, restores on re-expand,
    //    and shrinks immediately from the clamped width if resized while small.
    let mut fixed_1400 = BTreeMap::new();
    fixed_1400.insert("spec".to_owned(), LayoutValue::String("1400px".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", fixed_1400);
    assert_eq!(pose(&state, 1).rect.width, 1400.0);

    let _ = reduce_with_layout(
        &mut state,
        Action::OutputResized(Size::new(1200, 800)),
        Some(&mut reg),
    );
    // vp.w = 1200 - 24 = 1176.
    assert_eq!(pose(&state, 1).rect.width, 1176.0);

    // Restoring the output restores the saved 1400px fixed width.
    let _ = reduce_with_layout(
        &mut state,
        Action::OutputResized(Size::new(1920, 1080)),
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1).rect.width, 1400.0);

    // Shrinking while output is 1200x800 starts from the visible 1176px (zero dead zone).
    let _ = reduce_with_layout(
        &mut state,
        Action::OutputResized(Size::new(1200, 800)),
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::ResizeFocused {
            dx: -100.0,
            dy: 0.0,
        },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1).rect.width, 1076.0);

    // 6. Very narrow output (vp.w < MIN_COL_WIDTH_PX) must clamp cleanly without inverting bounds.
    let _ = reduce_with_layout(
        &mut state,
        Action::OutputResized(Size::new(120, 800)),
        Some(&mut reg),
    );
    // vp.w = 120 - 24 = 96.
    assert_eq!(pose(&state, 1).rect.width, 96.0);
    let _ = reduce_with_layout(
        &mut state,
        Action::ResizeFocused { dx: 100.0, dy: 0.0 },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1).rect.width, 96.0);
    let _ = reduce_with_layout(
        &mut state,
        Action::ResizeFocused {
            dx: -100.0,
            dy: 0.0,
        },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1).rect.width, 96.0);
}

#[test]
fn stacked_window_height_resize_clamps_without_accumulation() {
    // Output 1920x1080, outer = 12, inner = 10 => vp.h = 1056.
    // With 2 stacked windows: avail_h = 1046, min_h = 100, max_h = 946.
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);
    cmd0(&mut state, &mut reg, "consume_or_expel_left");

    // Focus top window 1 and grow height repeatedly via keyboard.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    for _ in 0..20 {
        let _ = reduce_with_layout(
            &mut state,
            Action::ResizeFocused { dx: 0.0, dy: 100.0 },
            Some(&mut reg),
        );
    }
    assert_eq!(pose(&state, 1).rect.height, 946.0);
    assert_eq!(pose(&state, 2).rect.height, 100.0);

    // One -100px step shrinks immediately from 946 to 846.
    let _ = reduce_with_layout(
        &mut state,
        Action::ResizeFocused {
            dx: 0.0,
            dy: -100.0,
        },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1).rect.height, 846.0);
    assert_eq!(pose(&state, 2).rect.height, 200.0);

    // `set_window_height` oversized pixel spec clamps to max_h (946) with immediate -100px shrink.
    let mut huge_h = BTreeMap::new();
    huge_h.insert("spec".to_owned(), LayoutValue::String("5000px".to_owned()));
    cmd(&mut state, &mut reg, "set_window_height", huge_h);
    assert_eq!(pose(&state, 1).rect.height, 946.0);
    assert_eq!(pose(&state, 2).rect.height, 100.0);

    let mut shrink_h = BTreeMap::new();
    shrink_h.insert("spec".to_owned(), LayoutValue::String("-100px".to_owned()));
    cmd(&mut state, &mut reg, "set_window_height", shrink_h);
    assert_eq!(pose(&state, 1).rect.height, 846.0);
    assert_eq!(pose(&state, 2).rect.height, 200.0);

    // Interactive vertical resize drag also clamps cleanly at max_h without accumulation.
    let start_h = pose(&state, 1).rect.height;
    let _ = reduce_with_layout(
        &mut state,
        Action::BeginResize {
            window: WindowId(1),
            pointer: (500.0, start_h),
            edges: Some(ResizeEdges::BOTTOM),
        },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::UpdateGrab {
            pointer: (500.0, start_h + 2000.0),
        },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1).rect.height, 946.0);
    assert_eq!(pose(&state, 2).rect.height, 100.0);
    let _ = reduce_with_layout(&mut state, Action::EndGrab, Some(&mut reg));
    let _ = reduce_with_layout(
        &mut state,
        Action::ResizeFocused {
            dx: 0.0,
            dy: -100.0,
        },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 1).rect.height, 846.0);
}

#[test]
fn move_column_to_workspace_preserves_preset_fixed_and_maximized_widths() {
    // Output 1920x1080, outer = 12, inner = 10 => vp.w = 1896.
    // Presets: 0.33333 => 625, 0.5 => 943, 0.66667 => 1260.
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);

    // Issue #12 repro: cycle window 2 to 0.66667 preset (1260px), move to workspace 2 (never
    // previously initialized), then switch to workspace 2.
    cmd0(&mut state, &mut reg, "switch_preset_column_width");
    assert_eq!(pose(&state, 2).rect.width, 1260.0);

    let mut args = BTreeMap::new();
    args.insert("target".to_owned(), LayoutValue::Int(2));
    cmd(&mut state, &mut reg, "move_column_to_workspace", args);

    assert_eq!(win(&state, 2).workspace, 2);
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(WindowId(1)));

    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut reg));
    assert_eq!(state.focused_window(), Some(WindowId(2)));
    assert_eq!(
        pose(&state, 2).rect.width,
        1260.0,
        "column preset width must survive move_column_to_workspace"
    );

    // Preset index must also survive: next preset cycles from 0.66667 (idx 3) to 0.33333 (idx 1).
    cmd0(&mut state, &mut reg, "switch_preset_column_width");
    assert_eq!(pose(&state, 2).rect.width, 625.0);

    // Manual fixed width survives relative `target = "down"` and `target = "up"` moves.
    let mut fixed = BTreeMap::new();
    fixed.insert("spec".to_owned(), LayoutValue::String("777px".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", fixed);
    assert_eq!(pose(&state, 2).rect.width, 777.0);

    let mut down = BTreeMap::new();
    down.insert("target".to_owned(), LayoutValue::String("down".to_owned()));
    cmd(&mut state, &mut reg, "move_column_to_workspace", down);
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(3), Some(&mut reg));
    assert_eq!(pose(&state, 2).rect.width, 777.0);

    let mut up = BTreeMap::new();
    up.insert("target".to_owned(), LayoutValue::String("up".to_owned()));
    cmd(&mut state, &mut reg, "move_column_to_workspace", up);
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut reg));
    assert_eq!(pose(&state, 2).rect.width, 777.0);

    // Maximized column state and saved pre-maximize width survive move_column_to_workspace.
    cmd0(&mut state, &mut reg, "maximize_column");
    assert_eq!(pose(&state, 2).rect.width, 1896.0);

    let mut to_ws4 = BTreeMap::new();
    to_ws4.insert("target".to_owned(), LayoutValue::Int(4));
    cmd(&mut state, &mut reg, "move_column_to_workspace", to_ws4);
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(4), Some(&mut reg));
    assert_eq!(pose(&state, 2).rect.width, 1896.0);

    cmd0(&mut state, &mut reg, "maximize_column");
    assert_eq!(
        pose(&state, 2).rect.width,
        777.0,
        "unmaximizing on target workspace must restore pre-maximize saved_width"
    );
}

#[test]
fn move_column_to_workspace_preserves_stacked_column_order_and_heights() {
    // Output 1920x1080, outer = 12, inner = 10 => vp.w = 1896, vp.h = 1056.
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);
    add_win(&mut state, &mut reg, 3);

    // Stack window 2 into column 1 -> columns [[1, 2], [3]].
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(2) },
        Some(&mut reg),
    );
    cmd0(&mut state, &mut reg, "consume_or_expel_left");

    // Focus top window 1, set column width to 1260px preset and window 1 height to 300px.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    cmd0(&mut state, &mut reg, "switch_preset_column_width");
    let mut h_args = BTreeMap::new();
    h_args.insert("spec".to_owned(), LayoutValue::String("300px".to_owned()));
    cmd(&mut state, &mut reg, "set_window_height", h_args);

    assert_eq!(pose(&state, 1).rect.width, 1260.0);
    assert_eq!(pose(&state, 2).rect.width, 1260.0);
    assert_eq!(pose(&state, 1).rect.x, pose(&state, 2).rect.x);
    assert_eq!(pose(&state, 1).rect.height, 300.0);
    assert_eq!(pose(&state, 2).rect.height, 746.0);
    assert!(pose(&state, 1).rect.y < pose(&state, 2).rect.y);

    // Move the stacked column to workspace 2 while focused on top window 1.
    let mut args = BTreeMap::new();
    args.insert("target".to_owned(), LayoutValue::Int(2));
    cmd(&mut state, &mut reg, "move_column_to_workspace", args);

    assert_eq!(win(&state, 1).workspace, 2);
    assert_eq!(win(&state, 2).workspace, 2);
    assert_eq!(win(&state, 3).workspace, 1);
    assert_eq!(state.focused_window(), Some(WindowId(3)));

    // Switch to workspace 2: stack must remain ONE column with identical width, order, heights,
    // and focus on window 1.
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut reg));
    assert_eq!(state.focused_window(), Some(WindowId(1)));
    assert_eq!(
        ws_order(&state, &mut reg, 2),
        vec![WindowId(1), WindowId(2)]
    );
    assert_eq!(
        pose(&state, 1).rect.x,
        pose(&state, 2).rect.x,
        "stacked windows must arrive in a single column, not split into two columns"
    );
    assert_eq!(pose(&state, 1).rect.width, 1260.0);
    assert_eq!(pose(&state, 2).rect.width, 1260.0);
    assert_eq!(pose(&state, 1).rect.height, 300.0);
    assert_eq!(pose(&state, 2).rect.height, 746.0);
    assert!(pose(&state, 1).rect.y < pose(&state, 2).rect.y);
}

#[test]
fn move_column_to_workspace_preserves_tabbed_display_and_active_tab() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);
    add_win(&mut state, &mut reg, 3);

    // Build a 3-window tabbed column [1, 2, 3], width 1100px, with middle tab 2 active.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(2) },
        Some(&mut reg),
    );
    cmd0(&mut state, &mut reg, "consume_or_expel_left");
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(3) },
        Some(&mut reg),
    );
    cmd0(&mut state, &mut reg, "consume_or_expel_left");

    let mut w_args = BTreeMap::new();
    w_args.insert("spec".to_owned(), LayoutValue::String("1100px".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", w_args);
    cmd0(&mut state, &mut reg, "toggle_column_tabbed_display");
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(2) },
        Some(&mut reg),
    );

    let mut mv = BTreeMap::new();
    mv.insert("target".to_owned(), LayoutValue::Int(2));
    cmd(&mut state, &mut reg, "move_column_to_workspace", mv);

    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut reg));
    assert_eq!(state.focused_window(), Some(WindowId(2)));
    assert_eq!(
        ws_order(&state, &mut reg, 2),
        vec![WindowId(1), WindowId(2), WindowId(3)]
    );
    assert_eq!(pose(&state, 2).rect.width, 1100.0);
    assert!(!pose(&state, 2).hidden);
    assert!(pose(&state, 1).hidden);
    assert!(pose(&state, 3).hidden);
    assert_eq!(pose(&state, 2).decorations, DecorationStyle::TabStrip);
    let strip = pose(&state, 2)
        .tab_strip
        .as_ref()
        .expect("tabbed column must preserve tab_strip metadata");
    assert_eq!(strip.tabs.len(), 3);
    assert_eq!(strip.tabs[0].id, WindowId(1));
    assert!(!strip.tabs[0].active);
    assert_eq!(strip.tabs[1].id, WindowId(2));
    assert!(strip.tabs[1].active);
    assert_eq!(strip.tabs[2].id, WindowId(3));
    assert!(!strip.tabs[2].active);
}

#[test]
fn move_column_to_workspace_inserts_next_to_target_focused_column() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);

    // Seed workspace 2 with columns [[10], [20], [30]] and focus column 1 (`10`).
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut reg));
    add_win(&mut state, &mut reg, 10);
    add_win(&mut state, &mut reg, 20);
    add_win(&mut state, &mut reg, 30);
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(10) },
        Some(&mut reg),
    );

    // Build stacked column [1, 2] of width 700px on workspace 1 and move it to workspace 2.
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut reg));
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);
    cmd0(&mut state, &mut reg, "consume_or_expel_left");
    let mut w_args = BTreeMap::new();
    w_args.insert("spec".to_owned(), LayoutValue::String("700px".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", w_args);

    let mut mv = BTreeMap::new();
    mv.insert("target".to_owned(), LayoutValue::Int(2));
    cmd(&mut state, &mut reg, "move_column_to_workspace", mv);

    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut reg));
    assert_eq!(
        ws_order(&state, &mut reg, 2),
        vec![
            WindowId(10),
            WindowId(1),
            WindowId(2),
            WindowId(20),
            WindowId(30)
        ]
    );
    assert_eq!(pose(&state, 1).rect.x, pose(&state, 2).rect.x);
    assert!(pose(&state, 10).rect.x < pose(&state, 1).rect.x);
    assert!(pose(&state, 1).rect.x < pose(&state, 20).rect.x);
    assert!(pose(&state, 20).rect.x < pose(&state, 30).rect.x);
    assert_eq!(pose(&state, 1).rect.width, 700.0);
    assert_eq!(pose(&state, 2).rect.width, 700.0);
    assert_eq!(pose(&state, 10).rect.width, 943.0);
    assert_eq!(pose(&state, 20).rect.width, 943.0);
    assert_eq!(pose(&state, 30).rect.width, 943.0);
}

#[test]
fn move_direction_edge_workspace_crossing_preserves_column_width() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);

    // Resize single-window column 2 to 1260px preset, then edge-move Down -> ws 2 and Up -> ws 1.
    cmd0(&mut state, &mut reg, "switch_preset_column_width");
    assert_eq!(pose(&state, 2).rect.width, 1260.0);

    let _ = reduce_with_layout(
        &mut state,
        Action::MoveDirection(Direction::Down),
        Some(&mut reg),
    );
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), Some(WindowId(2)));
    assert_eq!(pose(&state, 2).rect.width, 1260.0);

    let _ = reduce_with_layout(
        &mut state,
        Action::MoveDirection(Direction::Up),
        Some(&mut reg),
    );
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(WindowId(2)));
    assert_eq!(pose(&state, 2).rect.width, 1260.0);

    // Edge-move Up on workspace 1 is a same-workspace no-op and preserves width.
    let _ = reduce_with_layout(
        &mut state,
        Action::MoveDirection(Direction::Up),
        Some(&mut reg),
    );
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(WindowId(2)));
    assert_eq!(pose(&state, 2).rect.width, 1260.0);

    // Edge-move Down from bottom of a stacked column [3, 4] of width 800px carries 800px width
    // to workspace 2 with full viewport height while leaving 3 at 800px on workspace 1.
    add_win(&mut state, &mut reg, 3);
    add_win(&mut state, &mut reg, 4);
    cmd0(&mut state, &mut reg, "consume_or_expel_left");
    let mut w_args = BTreeMap::new();
    w_args.insert("spec".to_owned(), LayoutValue::String("800px".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", w_args);
    assert_eq!(state.focused_window(), Some(WindowId(4)));

    let _ = reduce_with_layout(
        &mut state,
        Action::MoveDirection(Direction::Down),
        Some(&mut reg),
    );
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), Some(WindowId(4)));
    assert_eq!(pose(&state, 4).rect.width, 800.0);
    assert_eq!(pose(&state, 4).rect.height, 1056.0);

    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut reg));
    assert_eq!(win(&state, 3).workspace, 1);
    assert_eq!(pose(&state, 3).rect.width, 800.0);
}

#[test]
fn move_column_to_workspace_edge_cases_same_ws_non_scroll_and_partial_close() {
    let mut reg =
        LayoutPluginRegistry::discover(vec![layouts_dir()], Some(DEFAULT_SCROLL_LAYOUT_ID));
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce_with_layout(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec![
                DEFAULT_SCROLL_LAYOUT_ID.to_owned(),
                DEFAULT_MASTER_LAYOUT_ID.to_owned(),
                DEFAULT_DWINDLE_LAYOUT_ID.to_owned(),
            ],
            default_layout: DEFAULT_SCROLL_LAYOUT_ID.to_owned(),
        },
        Some(&mut reg),
    );

    // Configure ws 2 as `kylver.master` and ws 3 as `kylver.dwindle`.
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut reg));
    let _ = reduce_with_layout(
        &mut state,
        Action::SetWorkspaceLayout(DEFAULT_MASTER_LAYOUT_ID.to_owned()),
        Some(&mut reg),
    );
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(3), Some(&mut reg));
    let _ = reduce_with_layout(
        &mut state,
        Action::SetWorkspaceLayout(DEFAULT_DWINDLE_LAYOUT_ID.to_owned()),
        Some(&mut reg),
    );
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut reg));

    // 1. Moving to the same workspace is a complete no-op.
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);
    cmd0(&mut state, &mut reg, "consume_or_expel_left");
    cmd0(&mut state, &mut reg, "switch_preset_column_width");
    cmd0(&mut state, &mut reg, "toggle_column_tabbed_display");
    let before_1 = pose(&state, 1).clone();
    let before_2 = pose(&state, 2).clone();

    let mut same_ws = BTreeMap::new();
    same_ws.insert("target".to_owned(), LayoutValue::Int(1));
    cmd(&mut state, &mut reg, "move_column_to_workspace", same_ws);
    assert_eq!(win(&state, 1).workspace, 1);
    assert_eq!(win(&state, 2).workspace, 1);
    assert_eq!(pose(&state, 1), &before_1);
    assert_eq!(pose(&state, 2), &before_2);

    // 2. Moving a scroll column to `kylver.master` (ws 2) degrades gracefully without errors.
    let mut to_master = BTreeMap::new();
    to_master.insert("target".to_owned(), LayoutValue::Int(2));
    cmd(&mut state, &mut reg, "move_column_to_workspace", to_master);
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut reg));
    assert_eq!(win(&state, 1).workspace, 2);
    assert_eq!(win(&state, 2).workspace, 2);
    assert!(!pose(&state, 1).hidden);
    assert!(!pose(&state, 2).hidden);
    assert!(
        pose(&state, 1).rect.x < pose(&state, 2).rect.x,
        "master layout must place windows 1 and 2 in master + stack columns"
    );

    // 3. Moving a scroll column to `kylver.dwindle` (ws 3) also degrades gracefully.
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut reg));
    add_win(&mut state, &mut reg, 3);
    add_win(&mut state, &mut reg, 4);
    cmd0(&mut state, &mut reg, "consume_or_expel_left");
    let mut to_dwindle = BTreeMap::new();
    to_dwindle.insert("target".to_owned(), LayoutValue::Int(3));
    cmd(&mut state, &mut reg, "move_column_to_workspace", to_dwindle);
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(3), Some(&mut reg));
    assert_eq!(win(&state, 3).workspace, 3);
    assert_eq!(win(&state, 4).workspace, 3);
    assert!(pose(&state, 3).rect.width > 0.0 && pose(&state, 4).rect.width > 0.0);

    // 4. Partial close before arrival: metadata references [10, 20, 30] with active_window_idx=2
    //    (window 20), but window 10 closed before arrival so only [20, 30] arrive on ws 5.
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(5), Some(&mut reg));
    let mut meta_wins = Vec::new();
    for wid in [10_i64, 20, 30] {
        let mut w_tbl = BTreeMap::new();
        w_tbl.insert("id".to_owned(), LayoutValue::Int(wid));
        let mut h_tbl = BTreeMap::new();
        h_tbl.insert("kind".to_owned(), LayoutValue::String("auto".to_owned()));
        h_tbl.insert("weight".to_owned(), LayoutValue::Float(1.0));
        w_tbl.insert("height".to_owned(), LayoutValue::Map(h_tbl));
        w_tbl.insert("maximized_to_edges".to_owned(), LayoutValue::Bool(false));
        meta_wins.push(LayoutValue::Map(w_tbl));
    }
    let mut width_tbl = BTreeMap::new();
    width_tbl.insert("kind".to_owned(), LayoutValue::String("fixed".to_owned()));
    width_tbl.insert("px".to_owned(), LayoutValue::Int(1200));
    let mut meta_tbl = BTreeMap::new();
    meta_tbl.insert(
        "kind".to_owned(),
        LayoutValue::String("scroll_column".to_owned()),
    );
    meta_tbl.insert("version".to_owned(), LayoutValue::Int(1));
    meta_tbl.insert("windows".to_owned(), LayoutValue::List(meta_wins));
    meta_tbl.insert("width".to_owned(), LayoutValue::Map(width_tbl));
    meta_tbl.insert("maximized".to_owned(), LayoutValue::Bool(false));
    meta_tbl.insert(
        "display".to_owned(),
        LayoutValue::String("tabbed".to_owned()),
    );
    meta_tbl.insert("active_window_idx".to_owned(), LayoutValue::Int(2));

    // Put windows 20 and 30 on ws 5 without running scroll's WindowAdded, then dispatch WindowsMovedIn.
    let _ = reduce_with_layout(&mut state, Action::WindowAdded { id: WindowId(20) }, None);
    let _ = reduce_with_layout(&mut state, Action::WindowAdded { id: WindowId(30) }, None);
    let input_ws5 = state.layout_input_for_workspace(5);
    let fx = reg
        .on_event(
            5,
            &LayoutEvent::WindowsMovedIn {
                windows: vec![
                    MovedWindow {
                        id: WindowId(20),
                        app_id: String::new(),
                        title: String::new(),
                    },
                    MovedWindow {
                        id: WindowId(30),
                        app_id: String::new(),
                        title: String::new(),
                    },
                ],
                metadata: Some(LayoutValue::Map(meta_tbl)),
            },
            &input_ws5,
        )
        .expect("WindowsMovedIn must succeed when a window closed before arrival");
    assert!(fx.handled);
    assert_eq!(fx.focus, Some(WindowId(20)));
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(20) },
        Some(&mut reg),
    );
    assert_eq!(
        ws_order(&state, &mut reg, 5),
        vec![WindowId(20), WindowId(30)]
    );
    assert_eq!(pose(&state, 20).rect.width, 1200.0);
    assert!(!pose(&state, 20).hidden);
    assert!(pose(&state, 30).hidden);
    let strip = pose(&state, 20)
        .tab_strip
        .as_ref()
        .expect("tab_strip must still be preserved for surviving windows");
    assert_eq!(strip.tabs.len(), 2);
    assert_eq!(strip.tabs[0].id, WindowId(20));
    assert!(strip.tabs[0].active);
    assert_eq!(strip.tabs[1].id, WindowId(30));
    assert!(!strip.tabs[1].active);
}

#[test]
fn toggle_floating_on_scrolled_off_column_clamps_into_owning_output() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    let _ = reduce_with_layout(&mut state, Action::SetTopInset(36), Some(&mut reg));
    for id in 1..=4 {
        add_win(&mut state, &mut reg, id);
    }

    // With 4 half-width columns focused on column 4, column 1 is scrolled completely off-screen left.
    let col1_before = pose(&state, 1).rect;
    assert!(
        col1_before.x + col1_before.width <= 0.0,
        "expected column 1 to be scrolled off-screen before ToggleFloating, got {col1_before:?}"
    );

    let _ = reduce_with_layout(
        &mut state,
        Action::ToggleFloating { id: WindowId(1) },
        Some(&mut reg),
    );
    assert!(win(&state, 1).floating);
    let floated1 = pose(&state, 1).rect;
    assert_eq!(win(&state, 1).floating_rect, Some(floated1));
    assert!(
        floated1.x >= 0.0
            && floated1.x + floated1.width <= 1920.0
            && floated1.y >= 36.0
            && floated1.y + floated1.height <= 1080.0,
        "floating a scrolled-off column must land inside primary usable area [0..1920]x[36..1080], got {floated1:?}"
    );

    // Repeat on a non-origin secondary output at (1920, 0, 1920, 1080) with top inset=36.
    let out2 = kylver_core::OutputCoreState {
        id: kylver_core::OutputId(2),
        name: "DP-2".to_owned(),
        logical_rect: Rect::new(1920.0, 0.0, 1920.0, 1080.0),
        scale_120: 120,
        transform: 0,
        insets: kylver_core::OutputInsets::new(36, 0, 0, 0),
        active_workspace: 2,
        prev_workspace: 2,
        mirror_of: None,
        enabled: true,
    };
    let _ = reduce_with_layout(&mut state, Action::OutputAdded(out2), Some(&mut reg));
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusOutput {
            id: kylver_core::OutputId(2),
        },
        Some(&mut reg),
    );
    for id in 11..=14 {
        add_win(&mut state, &mut reg, id);
    }

    let col11_before = pose(&state, 11).rect;
    assert!(
        col11_before.x + col11_before.width <= 1920.0,
        "expected output 2 column 11 to be scrolled left of output 2, got {col11_before:?}"
    );

    let _ = reduce_with_layout(
        &mut state,
        Action::ToggleFloating { id: WindowId(11) },
        Some(&mut reg),
    );
    assert!(win(&state, 11).floating);
    let floated11 = pose(&state, 11).rect;
    assert_eq!(win(&state, 11).floating_rect, Some(floated11));
    assert!(
        floated11.x >= 1920.0
            && floated11.x + floated11.width <= 3840.0
            && floated11.y >= 36.0
            && floated11.y + floated11.height <= 1080.0,
        "floating a scrolled-off column on output 2 must land inside output 2 [1920..3840]x[36..1080], got {floated11:?}"
    );
}

#[test]
fn focus_cycle_follows_reordered_column_order_and_ignores_swap_master() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    for id in 1..=4 {
        add_win(&mut state, &mut reg, id);
    }
    assert_eq!(
        ws_order(&state, &mut reg, 1),
        vec![WindowId(1), WindowId(2), WindowId(3), WindowId(4)]
    );

    // Initial order: FocusNext from w4 cycles 1 -> 2 -> 3 -> 4.
    let mut seq = Vec::new();
    for _ in 0..4 {
        let _ = reduce_with_layout(&mut state, Action::FocusNext, Some(&mut reg));
        seq.push(state.focused_window().expect("focused"));
    }
    assert_eq!(
        seq,
        vec![WindowId(1), WindowId(2), WindowId(3), WindowId(4)]
    );

    // Focus w1 and move it right twice: columns become [w2, w3, w1, w4].
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::MoveDirection(Direction::Right),
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::MoveDirection(Direction::Right),
        Some(&mut reg),
    );
    assert_eq!(
        ws_order(&state, &mut reg, 1),
        vec![WindowId(2), WindowId(3), WindowId(1), WindowId(4)]
    );
    assert_eq!(state.focused_window(), Some(WindowId(1)));

    // FocusNext from w1 must follow column order: w4 -> w2 -> w3 -> w1.
    let mut next_seq = Vec::new();
    for _ in 0..4 {
        let _ = reduce_with_layout(&mut state, Action::FocusNext, Some(&mut reg));
        next_seq.push(state.focused_window().expect("focused"));
    }
    assert_eq!(
        next_seq,
        vec![WindowId(4), WindowId(2), WindowId(3), WindowId(1)],
        "FocusNext must follow on-screen column order after MoveDirection reordering"
    );

    // FocusPrev from w1 must mirror column order: w3 -> w2 -> w4 -> w1.
    let mut prev_seq = Vec::new();
    for _ in 0..4 {
        let _ = reduce_with_layout(&mut state, Action::FocusPrev, Some(&mut reg));
        prev_seq.push(state.focused_window().expect("focused"));
    }
    assert_eq!(
        prev_seq,
        vec![WindowId(3), WindowId(2), WindowId(4), WindowId(1)],
        "FocusPrev must mirror on-screen column order after MoveDirection reordering"
    );

    // SwapMaster in scroll moves no columns and must not desync FocusNext/FocusPrev or state.order.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(3) },
        Some(&mut reg),
    );
    let order_before_swap = state.active_workspace_window_order();
    let _ = reduce_with_layout(&mut state, Action::SwapMaster, Some(&mut reg));
    assert_eq!(
        state.active_workspace_window_order(),
        order_before_swap,
        "SwapMaster must be a no-op on scroll layout"
    );
    assert_eq!(
        ws_order(&state, &mut reg, 1),
        vec![WindowId(2), WindowId(3), WindowId(1), WindowId(4)]
    );

    let mut after_swap_next = Vec::new();
    for _ in 0..4 {
        let _ = reduce_with_layout(&mut state, Action::FocusNext, Some(&mut reg));
        after_swap_next.push(state.focused_window().expect("focused"));
    }
    assert_eq!(
        after_swap_next,
        vec![WindowId(1), WindowId(4), WindowId(2), WindowId(3)],
        "SwapMaster in scroll must not alter FocusNext cycle"
    );

    // Adding w5 while w2 is focused inserts w5 right of w2: [w2, w5, w3, w1, w4].
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(2) },
        Some(&mut reg),
    );
    add_win(&mut state, &mut reg, 5);
    assert_eq!(state.focused_window(), Some(WindowId(5)));
    assert_eq!(
        ws_order(&state, &mut reg, 1),
        vec![
            WindowId(2),
            WindowId(5),
            WindowId(3),
            WindowId(1),
            WindowId(4)
        ]
    );
    let _ = reduce_with_layout(&mut state, Action::FocusNext, Some(&mut reg));
    assert_eq!(state.focused_window(), Some(WindowId(3)));
    let _ = reduce_with_layout(&mut state, Action::FocusPrev, Some(&mut reg));
    assert_eq!(state.focused_window(), Some(WindowId(5)));
    let _ = reduce_with_layout(&mut state, Action::FocusPrev, Some(&mut reg));
    assert_eq!(state.focused_window(), Some(WindowId(2)));
}

#[test]
fn focus_cycle_walks_stacked_and_tabbed_columns_top_to_bottom() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    for id in 1..=4 {
        add_win(&mut state, &mut reg, id);
    }

    // Focus w2, consume w3 into w2's column -> [[w1], [w2, w3], [w4]].
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(2) },
        Some(&mut reg),
    );
    cmd0(&mut state, &mut reg, "consume_window_into_column");
    assert_eq!(
        ws_order(&state, &mut reg, 1),
        vec![WindowId(1), WindowId(2), WindowId(3), WindowId(4)]
    );

    // Move stacked column right -> [[w1], [w4], [w2, w3]].
    let _ = reduce_with_layout(
        &mut state,
        Action::MoveDirection(Direction::Right),
        Some(&mut reg),
    );
    // Focus w3 and move it up within the stack -> [[w1], [w4], [w3, w2]].
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(3) },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::MoveDirection(Direction::Up),
        Some(&mut reg),
    );
    assert_eq!(
        ws_order(&state, &mut reg, 1),
        vec![WindowId(1), WindowId(4), WindowId(3), WindowId(2)]
    );

    // Stacked column: FocusNext from w1 walks columns left-to-right, top-to-bottom within column.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    let mut stacked_next = Vec::new();
    for _ in 0..4 {
        let _ = reduce_with_layout(&mut state, Action::FocusNext, Some(&mut reg));
        stacked_next.push(state.focused_window().expect("focused"));
    }
    assert_eq!(
        stacked_next,
        vec![WindowId(4), WindowId(3), WindowId(2), WindowId(1)],
        "FocusNext must walk columns left-to-right and stacked windows top-to-bottom"
    );

    let mut stacked_prev = Vec::new();
    for _ in 0..4 {
        let _ = reduce_with_layout(&mut state, Action::FocusPrev, Some(&mut reg));
        stacked_prev.push(state.focused_window().expect("focused"));
    }
    assert_eq!(
        stacked_prev,
        vec![WindowId(2), WindowId(3), WindowId(4), WindowId(1)],
        "FocusPrev must reverse column and stack order"
    );

    // Convert column 3 ([w3, w2]) to tabbed display with w3 active and w2 hidden.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(3) },
        Some(&mut reg),
    );
    cmd0(&mut state, &mut reg, "toggle_column_tabbed_display");
    assert!(!pose(&state, 3).hidden);
    assert!(pose(&state, 2).hidden);

    // Cycle forward across tabbed column: w4 -> w3 (visible) -> w2 (unhidden!) -> w1.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(4) },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(&mut state, Action::FocusNext, Some(&mut reg));
    assert_eq!(state.focused_window(), Some(WindowId(3)));
    assert!(!pose(&state, 3).hidden);
    assert!(pose(&state, 2).hidden);

    let _ = reduce_with_layout(&mut state, Action::FocusNext, Some(&mut reg));
    assert_eq!(state.focused_window(), Some(WindowId(2)));
    assert!(
        !pose(&state, 2).hidden && pose(&state, 3).hidden,
        "FocusNext onto a background tab must activate and unhide it"
    );

    let _ = reduce_with_layout(&mut state, Action::FocusNext, Some(&mut reg));
    assert_eq!(state.focused_window(), Some(WindowId(1)));

    // Cycle backward across tabbed column: w1 -> w2 (visible) -> w3 (unhidden!) -> w4.
    let _ = reduce_with_layout(&mut state, Action::FocusPrev, Some(&mut reg));
    assert_eq!(state.focused_window(), Some(WindowId(2)));
    assert!(!pose(&state, 2).hidden && pose(&state, 3).hidden);

    let _ = reduce_with_layout(&mut state, Action::FocusPrev, Some(&mut reg));
    assert_eq!(state.focused_window(), Some(WindowId(3)));
    assert!(
        !pose(&state, 3).hidden && pose(&state, 2).hidden,
        "FocusPrev onto an earlier tab must activate and unhide it"
    );

    let _ = reduce_with_layout(&mut state, Action::FocusPrev, Some(&mut reg));
    assert_eq!(state.focused_window(), Some(WindowId(4)));
}

#[test]
fn focus_cycle_with_mixed_tiled_floating_and_fullscreen_in_scroll() {
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    for id in 1..=5 {
        add_win(&mut state, &mut reg, id);
    }

    // Float w4 and w5; reorder tiled columns [w1, w2, w3] -> [w2, w3, w1].
    let _ = reduce_with_layout(
        &mut state,
        Action::ToggleFloating { id: WindowId(4) },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::ToggleFloating { id: WindowId(5) },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::MoveDirection(Direction::Right),
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::MoveDirection(Direction::Right),
        Some(&mut reg),
    );
    assert_eq!(
        ws_order(&state, &mut reg, 1),
        vec![WindowId(2), WindowId(3), WindowId(1)]
    );

    // Canonical cycle order is tiled columns [w2, w3, w1] followed by floating [w4, w5].
    let mut next_seq = Vec::new();
    for _ in 0..5 {
        let _ = reduce_with_layout(&mut state, Action::FocusNext, Some(&mut reg));
        next_seq.push(state.focused_window().expect("focused"));
    }
    assert_eq!(
        next_seq,
        vec![
            WindowId(4),
            WindowId(5),
            WindowId(2),
            WindowId(3),
            WindowId(1)
        ],
        "FocusNext must cycle tiled columns in order then floating windows"
    );

    // FocusPrev from w2 wraps to last floating window (w5), then w4, then last column (w1).
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(2) },
        Some(&mut reg),
    );
    let mut prev_seq = Vec::new();
    for _ in 0..5 {
        let _ = reduce_with_layout(&mut state, Action::FocusPrev, Some(&mut reg));
        prev_seq.push(state.focused_window().expect("focused"));
    }
    assert_eq!(
        prev_seq,
        vec![
            WindowId(5),
            WindowId(4),
            WindowId(1),
            WindowId(3),
            WindowId(2)
        ],
        "FocusPrev must reverse tiled + floating canonical order"
    );

    // Fullscreen on reordered w1: FocusNext moves to floating w4 (next in order) and exits fullscreen.
    let _ = reduce_with_layout(
        &mut state,
        Action::SetFullscreen {
            id: WindowId(1),
            fullscreen: true,
        },
        Some(&mut reg),
    );
    assert!(win(&state, 1).fullscreen);
    let fs_next_fx = reduce_with_layout(&mut state, Action::FocusNext, Some(&mut reg));
    assert_eq!(state.focused_window(), Some(WindowId(4)));
    assert!(
        !win(&state, 1).fullscreen,
        "FocusNext from fullscreen w1 to non-fullscreen w4 must exit fullscreen on w1"
    );
    assert!(
        fs_next_fx.iter().any(|fx| matches!(
            fx,
            Effect::ConfigureWindow {
                id,
                fullscreen: false,
                ..
            } if *id == WindowId(1)
        )),
        "exiting fullscreen on FocusNext must emit ConfigureWindow(fullscreen=false)"
    );

    // Tiled-only reordered columns [w2, w3, w1, w4] with fullscreen: FocusNext/FocusPrev follow
    // column order and exit fullscreen cleanly.
    let (mut fs_state, mut fs_reg) = new_scroll_harness(1920, 1080);
    for id in 1..=4 {
        add_win(&mut fs_state, &mut fs_reg, id);
    }
    let _ = reduce_with_layout(
        &mut fs_state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut fs_reg),
    );
    let _ = reduce_with_layout(
        &mut fs_state,
        Action::MoveDirection(Direction::Right),
        Some(&mut fs_reg),
    );
    let _ = reduce_with_layout(
        &mut fs_state,
        Action::MoveDirection(Direction::Right),
        Some(&mut fs_reg),
    );
    assert_eq!(
        ws_order(&fs_state, &mut fs_reg, 1),
        vec![WindowId(2), WindowId(3), WindowId(1), WindowId(4)]
    );

    let _ = reduce_with_layout(
        &mut fs_state,
        Action::SetFullscreen {
            id: WindowId(1),
            fullscreen: true,
        },
        Some(&mut fs_reg),
    );
    let _ = reduce_with_layout(&mut fs_state, Action::FocusNext, Some(&mut fs_reg));
    assert_eq!(fs_state.focused_window(), Some(WindowId(4)));
    assert!(!win(&fs_state, 1).fullscreen);

    let _ = reduce_with_layout(
        &mut fs_state,
        Action::SetFullscreen {
            id: WindowId(1),
            fullscreen: true,
        },
        Some(&mut fs_reg),
    );
    let _ = reduce_with_layout(&mut fs_state, Action::FocusPrev, Some(&mut fs_reg));
    assert_eq!(fs_state.focused_window(), Some(WindowId(3)));
    assert!(!win(&fs_state, 1).fullscreen);

    // Two fullscreen windows in reordered columns [w2, w1]: cycling keeps both fullscreen and
    // raises the newly focused fullscreen window above the other.
    let (mut two_fs, mut two_reg) = new_scroll_harness(1920, 1080);
    add_win(&mut two_fs, &mut two_reg, 1);
    add_win(&mut two_fs, &mut two_reg, 2);
    let _ = reduce_with_layout(
        &mut two_fs,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut two_reg),
    );
    let _ = reduce_with_layout(
        &mut two_fs,
        Action::MoveDirection(Direction::Right),
        Some(&mut two_reg),
    );
    assert_eq!(
        ws_order(&two_fs, &mut two_reg, 1),
        vec![WindowId(2), WindowId(1)]
    );
    let _ = reduce_with_layout(
        &mut two_fs,
        Action::SetFullscreen {
            id: WindowId(2),
            fullscreen: true,
        },
        Some(&mut two_reg),
    );
    let _ = reduce_with_layout(
        &mut two_fs,
        Action::SetFullscreen {
            id: WindowId(1),
            fullscreen: true,
        },
        Some(&mut two_reg),
    );
    assert_eq!(two_fs.focused_window(), Some(WindowId(1)));
    let _ = reduce_with_layout(&mut two_fs, Action::FocusNext, Some(&mut two_reg));
    assert_eq!(two_fs.focused_window(), Some(WindowId(2)));
    assert!(win(&two_fs, 1).fullscreen && win(&two_fs, 2).fullscreen);
    assert!(pose(&two_fs, 2).z_index > pose(&two_fs, 1).z_index);
    let _ = reduce_with_layout(&mut two_fs, Action::FocusPrev, Some(&mut two_reg));
    assert_eq!(two_fs.focused_window(), Some(WindowId(1)));
    assert!(win(&two_fs, 1).fullscreen && win(&two_fs, 2).fullscreen);
    assert!(pose(&two_fs, 1).z_index > pose(&two_fs, 2).z_index);
}

#[test]
fn scroll_resize_respects_window_min_and_max_size_hints() {
    use kylver_core::{ResizeEdges, WindowSizeHints};

    let (mut state, mut reg) = new_scroll_harness(1600, 900);
    add_win(&mut state, &mut reg, 1);
    add_win(&mut state, &mut reg, 2);

    // Give W2 outer min_width = 704 and max_width = 904.
    let _ = reduce_with_layout(
        &mut state,
        Action::SetWindowSizeHints {
            id: WindowId(2),
            hints: WindowSizeHints {
                min_width: 704,
                min_height: 604,
                max_width: 904,
                max_height: 0,
            },
        },
        Some(&mut reg),
    );
    assert_eq!(state.focused_window(), Some(WindowId(2)));

    // Repeated ResizeFocused { dx: -64 } stops cleanly at 704 without accumulation.
    for _ in 0..10 {
        let _ = reduce_with_layout(
            &mut state,
            Action::ResizeFocused { dx: -64.0, dy: 0.0 },
            Some(&mut reg),
        );
        assert!(
            pose(&state, 2).rect.width >= 704.0,
            "scroll column must not shrink below min_width 704 (got {})",
            pose(&state, 2).rect.width
        );
    }
    assert_eq!(pose(&state, 2).rect.width, 704.0);

    // Reversing immediately widens on the first step (no dead-zone accumulation).
    let _ = reduce_with_layout(
        &mut state,
        Action::ResizeFocused { dx: 64.0, dy: 0.0 },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 2).rect.width, 768.0);

    // Growing past max_width stops cleanly at 904.
    for _ in 0..10 {
        let _ = reduce_with_layout(
            &mut state,
            Action::ResizeFocused { dx: 64.0, dy: 0.0 },
            Some(&mut reg),
        );
        assert!(
            pose(&state, 2).rect.width <= 904.0,
            "scroll column must not exceed max_width 904 (got {})",
            pose(&state, 2).rect.width
        );
    }
    assert_eq!(pose(&state, 2).rect.width, 904.0);

    // Interactive drag resize also clamps to [704, 904].
    let r = pose(&state, 2).rect;
    let _ = reduce_with_layout(
        &mut state,
        Action::BeginResize {
            window: WindowId(2),
            pointer: (r.x + r.width, r.y + r.height * 0.5),
            edges: Some(ResizeEdges {
                left: false,
                right: true,
                top: false,
                bottom: false,
            }),
        },
        Some(&mut reg),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::UpdateGrab {
            pointer: (r.x + r.width - 500.0, r.y + r.height * 0.5),
        },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 2).rect.width, 704.0);
    let _ = reduce_with_layout(
        &mut state,
        Action::UpdateGrab {
            pointer: (r.x + r.width + 500.0, r.y + r.height * 0.5),
        },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 2).rect.width, 904.0);
    let _ = reduce_with_layout(&mut state, Action::EndGrab, Some(&mut reg));

    // Stack W2 into W1's column and verify vertical min_height clamping on both windows.
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutCommand {
            command: "consume_or_expel_left".to_owned(),
            args: BTreeMap::new(),
        },
        Some(&mut reg),
    );
    // W2 (stacked lower window) has min_height = 604; shrinking W2 vertically must stop >= 604.
    for _ in 0..8 {
        let _ = reduce_with_layout(
            &mut state,
            Action::ResizeFocused { dx: 0.0, dy: -64.0 },
            Some(&mut reg),
        );
        assert!(
            pose(&state, 2).rect.height >= 604.0,
            "stacked scroll window must not shrink below min_height 604 (got {})",
            pose(&state, 2).rect.height
        );
    }
    // Growing upper window W1 vertically must also not push W2 below min_height = 604.
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    for _ in 0..8 {
        let _ = reduce_with_layout(
            &mut state,
            Action::ResizeFocused { dx: 0.0, dy: 64.0 },
            Some(&mut reg),
        );
        assert!(
            pose(&state, 2).rect.height >= 604.0,
            "growing sibling must not shrink stacked window below min_height 604 (got {})",
            pose(&state, 2).rect.height
        );
    }

    // Min width exceeding viewport width must clamp cleanly to viewport without panicking.
    let _ = reduce_with_layout(
        &mut state,
        Action::SetWindowSizeHints {
            id: WindowId(1),
            hints: WindowSizeHints {
                min_width: 3000,
                min_height: 0,
                max_width: 0,
                max_height: 0,
            },
        },
        Some(&mut reg),
    );
    assert!(pose(&state, 1).rect.width <= 1600.0);
}

#[test]
fn live_move_preview_shifts_columns_stacks_freezes_hit_test_and_reverts_on_cancel_and_cross_output()
{
    let (mut state, mut reg) = new_scroll_harness(1920, 1080);
    // Add a second independent output on the right for cross-output revert coverage.
    let out2 = kylver_core::OutputCoreState {
        id: kylver_core::OutputId(2),
        name: "DP-2".to_owned(),
        logical_rect: Rect::new(1920.0, 0.0, 1920.0, 1080.0),
        scale_120: 120,
        transform: 0,
        insets: kylver_core::OutputInsets::default(),
        active_workspace: 2,
        prev_workspace: 2,
        mirror_of: None,
        enabled: true,
    };
    let _ = reduce_with_layout(&mut state, Action::OutputAdded(out2), Some(&mut reg));

    // Create two asymmetric columns on workspace 1: col 1 = 70% wide, col 2 = 30% wide.
    add_win(&mut state, &mut reg, 1);
    let mut w1_args = BTreeMap::new();
    w1_args.insert("spec".to_owned(), LayoutValue::String("70%".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", w1_args);

    add_win(&mut state, &mut reg, 2);
    let mut w2_args = BTreeMap::new();
    w2_args.insert("spec".to_owned(), LayoutValue::String("30%".to_owned()));
    cmd(&mut state, &mut reg, "set_column_width", w2_args);

    let r1_orig = pose(&state, 1).rect;
    let r2_orig = pose(&state, 2).rect;
    assert!(
        r1_orig.width > r2_orig.width + 400.0,
        "asymmetric columns required to verify frozen hit-test stability"
    );

    // 1. Begin moving narrow column 2 (window 2).
    let start_pt = (r2_orig.x + 80.0, r2_orig.y + 200.0);
    let begin_fx = reduce_with_layout(
        &mut state,
        Action::BeginMove {
            window: WindowId(2),
            pointer: start_pt,
        },
        Some(&mut reg),
    );
    assert!(
        !begin_fx
            .iter()
            .any(|e| matches!(e, kylver_core::Effect::ConfigureWindow { .. })),
        "BeginMove in scroll must emit zero ConfigureWindow effects"
    );
    assert_eq!(state.drop_preview(), None);

    // 2. Drag w2 to x = r1_orig.x + r1_orig.width * 0.45 (left half of pre-drag col 1 -> new_col 1).
    //    In the preview layout `[w2 (30%), w1 (70%)]`, w1 shifts rightward to `r2_orig.width + gap`
    //    so this x now lies INSIDE previewed w1's left half! Because hit-testing uses frozen
    //    pre-drag column spans, nudging here must NOT oscillate!
    let preview_left_pt = (r1_orig.x + r1_orig.width * 0.45, 500.0);
    let u1_fx = reduce_with_layout(
        &mut state,
        Action::UpdateGrab {
            pointer: preview_left_pt,
        },
        Some(&mut reg),
    );
    assert!(
        !u1_fx
            .iter()
            .any(|e| matches!(e, kylver_core::Effect::ConfigureWindow { .. })),
        "UpdateGrab during move in scroll must emit zero ConfigureWindow effects"
    );
    assert_eq!(state.drop_preview(), None);
    let r1_shifted = pose(&state, 1).rect;
    assert!(
        r1_shifted.x > r1_orig.x + 200.0,
        "w1 must shift right to make room for w2 in col 1 during live preview (orig={r1_orig:?}, shifted={r1_shifted:?})"
    );
    // Real state.columns order must remain `[1, 2]` mid-drag.
    let mid_order = reg
        .overview_order(1, &state.layout_input_for_workspace(1))
        .expect("overview order mid-drag");
    assert_eq!(
        mid_order,
        vec![WindowId(1), WindowId(2)],
        "real scroll column order must remain untouched until EndGrab"
    );
    // Nudge 1px inside the overlap region: preview must remain rock-steady with zero oscillation!
    let _ = reduce_with_layout(
        &mut state,
        Action::UpdateGrab {
            pointer: (preview_left_pt.0 + 1.0, preview_left_pt.1),
        },
        Some(&mut reg),
    );
    assert_eq!(
        pose(&state, 1).rect,
        r1_shifted,
        "frozen pre-drag spans must prevent oscillation when previewed column shifts under pointer"
    );

    // 3. Drag onto independent output 2 -> origin output 1 live preview reverts cleanly!
    let _ = reduce_with_layout(
        &mut state,
        Action::UpdateGrab {
            pointer: (2400.0, 500.0),
        },
        Some(&mut reg),
    );
    assert_eq!(
        pose(&state, 1).rect,
        r1_orig,
        "dragging onto another independent output must revert scroll live preview on origin output"
    );

    // 4. Drag back over col 1 top 25% -> stack preview shifts w1 to bottom half, then CancelGrab
    //    cleanly reverts everything back to pre-drag columns & positions.
    let _ = reduce_with_layout(
        &mut state,
        Action::UpdateGrab {
            pointer: (r1_orig.x + r1_orig.width * 0.5, 80.0),
        },
        Some(&mut reg),
    );
    assert_eq!(state.drop_preview(), None);
    assert!(
        pose(&state, 1).rect.y > r1_orig.y && pose(&state, 1).rect.height < r1_orig.height,
        "dragging over top 25% of col 1 must preview stacked lower half for w1"
    );
    let _ = reduce_with_layout(&mut state, Action::CancelGrab, Some(&mut reg));
    assert!(state.active_grab().is_none());
    assert_eq!(state.drop_preview(), None);
    assert_eq!(pose(&state, 1).rect, r1_orig);
    assert_eq!(pose(&state, 2).rect, r2_orig);
    let post_cancel_order = reg
        .overview_order(1, &state.layout_input_for_workspace(1))
        .expect("overview order after cancel");
    assert_eq!(post_cancel_order, vec![WindowId(1), WindowId(2)]);

    // 5. Verify tiled_rect is preserved during scroll live preview, hovering over a tabbed column
    //    keeps the dragged window visible with TilingBorder decorations, and toggling floating
    //    mid-drag cleanly clears both core active_grab and scroll active_drag.
    let w1_tiled_before = state.window(WindowId(1)).expect("w1").tiled_rect;
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: WindowId(1) },
        Some(&mut reg),
    );
    cmd0(&mut state, &mut reg, "toggle_column_tabbed_display");
    let col1_rect = pose(&state, 1).rect;
    let col2_rect = pose(&state, 2).rect;

    let _ = reduce_with_layout(
        &mut state,
        Action::BeginMove {
            window: WindowId(2),
            pointer: (col2_rect.x + 80.0, col2_rect.y + 200.0),
        },
        Some(&mut reg),
    );
    // Hover over the center of tabbed column 1 (resolves to drop_target.kind == "tab").
    let _ = reduce_with_layout(
        &mut state,
        Action::UpdateGrab {
            pointer: (
                col1_rect.x + col1_rect.width * 0.5,
                col1_rect.y + col1_rect.height * 0.5,
            ),
        },
        Some(&mut reg),
    );
    assert_eq!(
        state.window(WindowId(1)).expect("w1").tiled_rect,
        w1_tiled_before,
        "scroll live preview must not overwrite win.tiled_rect with transient preview poses"
    );
    let dragged_pose = pose(&state, 2);
    assert!(
        !dragged_pose.hidden,
        "dragged window must stay visible when hovering over a tabbed column"
    );
    assert_eq!(
        dragged_pose.decorations,
        DecorationStyle::TilingBorder,
        "dragged window must retain TilingBorder decorations when hovering over a tabbed column"
    );
    assert!(
        dragged_pose.tab_strip.is_none(),
        "dragged window must not carry a tab_strip while floating under the cursor"
    );
    let col1_preview_pose = pose(&state, 1);
    assert!(
        !col1_preview_pose.hidden,
        "hovered tabbed column's existing active tab must remain visible during preview"
    );
    assert_eq!(col1_preview_pose.decorations, DecorationStyle::TabStrip);
    assert_eq!(
        col1_preview_pose
            .tab_strip
            .as_ref()
            .expect("hovered tabbed column must show preview tab_strip")
            .tabs
            .len(),
        2
    );

    // Toggle floating on the dragged window mid-drag -> clears grab and scroll active_drag cleanly.
    let _ = reduce_with_layout(
        &mut state,
        Action::ToggleFloating { id: WindowId(2) },
        Some(&mut reg),
    );
    assert!(
        state.active_grab().is_none(),
        "toggling floating mid-drag in scroll must clear core active_grab"
    );
    assert!(state.window(WindowId(2)).expect("w2").floating);
    let w2_float_rect = pose(&state, 2).rect;
    // Subsequent UpdateGrab must be ignored and col 1 must no longer show a 2-tab preview!
    let _ = reduce_with_layout(
        &mut state,
        Action::UpdateGrab {
            pointer: (100.0, 100.0),
        },
        Some(&mut reg),
    );
    assert_eq!(pose(&state, 2).rect, w2_float_rect);
    assert!(
        pose(&state, 1).tab_strip.is_none(),
        "clearing scroll active_drag on mid-drag float toggle must revert tabbed preview"
    );
}

#[test]
fn window_gaps_live_relayout_gapless_and_cache_invalidation_across_layouts() {
    // 1. Dwindle layout: default -> 0 px gapless -> custom (20, 32) gaps.
    {
        let mut reg =
            LayoutPluginRegistry::discover(vec![layouts_dir()], Some(DEFAULT_DWINDLE_LAYOUT_ID));
        assert!(reg.is_plugin_loaded(), "kylver.dwindle must load cleanly");
        let mut state = CompositorState::new(Size::new(1600, 900));
        let _ = reduce_with_layout(
            &mut state,
            Action::SetAvailableLayouts {
                layouts: vec![DEFAULT_DWINDLE_LAYOUT_ID.to_owned()],
                default_layout: DEFAULT_DWINDLE_LAYOUT_ID.to_owned(),
            },
            Some(&mut reg),
        );
        add_win(&mut state, &mut reg, 1);
        add_win(&mut state, &mut reg, 2);
        add_win(&mut state, &mut reg, 3);

        // Gapless 0 px tiling.
        let fx_zero = reduce_with_layout(
            &mut state,
            Action::SetWindowGaps {
                inner_gap: 0,
                outer_gap: 0,
            },
            Some(&mut reg),
        );
        assert!(
            fx_zero
                .iter()
                .any(|fx| matches!(fx, Effect::ConfigureWindow { id, .. } if *id == WindowId(1)))
        );
        let r1 = pose(&state, 1).rect;
        let r2 = pose(&state, 2).rect;
        let r3 = pose(&state, 3).rect;
        assert_eq!(r1.x, 0.0);
        assert_eq!(r1.y, 0.0);
        assert_eq!(r1.height, 900.0);
        assert_eq!(r2.x, r1.width);
        assert_eq!(r2.y, 0.0);
        assert_eq!(r1.width + r2.width, 1600.0);
        assert_eq!(r3.x, r2.x);
        assert_eq!(r3.y, r2.height);
        assert_eq!(r2.height + r3.height, 900.0);

        // Custom gaps (inner=20, outer=32) must invalidate cached Luau ctx and recompute.
        let _ = reduce_with_layout(
            &mut state,
            Action::SetWindowGaps {
                inner_gap: 20,
                outer_gap: 32,
            },
            Some(&mut reg),
        );
        let r1c = pose(&state, 1).rect;
        let r2c = pose(&state, 2).rect;
        let r3c = pose(&state, 3).rect;
        assert_eq!(r1c.x, 32.0);
        assert_eq!(r1c.y, 32.0);
        assert_eq!(r1c.height, 900.0 - 64.0);
        assert_eq!(r2c.x, r1c.x + r1c.width + 20.0);
        assert_eq!(r2c.x + r2c.width, 1600.0 - 32.0);
        assert_eq!(r3c.y, r2c.y + r2c.height + 20.0);
        assert_eq!(r3c.y + r3c.height, 900.0 - 32.0);
    }

    // 2. Master layout: 0 px gapless -> custom (16, 24) gaps.
    {
        let mut reg =
            LayoutPluginRegistry::discover(vec![layouts_dir()], Some(DEFAULT_MASTER_LAYOUT_ID));
        assert!(reg.is_plugin_loaded(), "kylver.master must load cleanly");
        let mut state = CompositorState::new(Size::new(1600, 900));
        let _ = reduce_with_layout(
            &mut state,
            Action::SetAvailableLayouts {
                layouts: vec![DEFAULT_MASTER_LAYOUT_ID.to_owned()],
                default_layout: DEFAULT_MASTER_LAYOUT_ID.to_owned(),
            },
            Some(&mut reg),
        );
        add_win(&mut state, &mut reg, 1);
        add_win(&mut state, &mut reg, 2);
        add_win(&mut state, &mut reg, 3);

        let _ = reduce_with_layout(
            &mut state,
            Action::SetWindowGaps {
                inner_gap: 0,
                outer_gap: 0,
            },
            Some(&mut reg),
        );
        let r1 = pose(&state, 1).rect;
        let r2 = pose(&state, 2).rect;
        let r3 = pose(&state, 3).rect;
        assert_eq!(r1.x, 0.0);
        assert_eq!(r1.y, 0.0);
        assert_eq!(r1.height, 900.0);
        assert_eq!(r2.x, r1.width);
        assert_eq!(r1.width + r2.width, 1600.0);
        assert_eq!(r3.y, r2.height);
        assert_eq!(r2.height + r3.height, 900.0);

        let _ = reduce_with_layout(
            &mut state,
            Action::SetWindowGaps {
                inner_gap: 16,
                outer_gap: 24,
            },
            Some(&mut reg),
        );
        let r1c = pose(&state, 1).rect;
        let r2c = pose(&state, 2).rect;
        let r3c = pose(&state, 3).rect;
        assert_eq!(r1c.x, 24.0);
        assert_eq!(r1c.y, 24.0);
        assert_eq!(r1c.height, 900.0 - 48.0);
        assert_eq!(r2c.x, r1c.x + r1c.width + 16.0);
        assert_eq!(r3c.y, r2c.y + r2c.height + 16.0);
        assert_eq!(r3c.y + r3c.height, 900.0 - 24.0);
    }

    // 3. Scroll layout: 0 px gapless (2 columns + stacked window) -> custom (20, 30) gaps.
    {
        let (mut state, mut reg) = new_scroll_harness(1920, 1080);
        add_win(&mut state, &mut reg, 1);
        add_win(&mut state, &mut reg, 2);
        add_win(&mut state, &mut reg, 3);
        // Stack window 3 into column 2 (window 2's column).
        let _ = cmd0(&mut state, &mut reg, "consume_or_expel_left");

        let fx_zero = reduce_with_layout(
            &mut state,
            Action::SetWindowGaps {
                inner_gap: 0,
                outer_gap: 0,
            },
            Some(&mut reg),
        );
        assert!(
            fx_zero
                .iter()
                .any(|fx| matches!(fx, Effect::ConfigureWindow { id, .. } if *id == WindowId(1)))
        );
        let r1 = pose(&state, 1).rect;
        let r2 = pose(&state, 2).rect;
        let r3 = pose(&state, 3).rect;
        assert_eq!(r1.x, 0.0);
        assert_eq!(r1.y, 0.0);
        assert_eq!(r1.width, 960.0);
        assert_eq!(r1.height, 1080.0);
        assert_eq!(r2.x, 960.0);
        assert_eq!(r2.y, 0.0);
        assert_eq!(r2.width, 960.0);
        assert_eq!(r3.x, 960.0);
        assert_eq!(r3.y, r2.height);
        assert_eq!(r2.height + r3.height, 1080.0);

        // Switch to custom gaps (inner=20, outer=30): viewport_w = 1860, viewport_h = 1020.
        // 0.5 column width = floor((1860 + 20) * 0.5 - 20 + 1e-6) = 920.
        let _ = reduce_with_layout(
            &mut state,
            Action::SetWindowGaps {
                inner_gap: 20,
                outer_gap: 30,
            },
            Some(&mut reg),
        );
        let r1c = pose(&state, 1).rect;
        let r2c = pose(&state, 2).rect;
        let r3c = pose(&state, 3).rect;
        assert_eq!(r1c.x, 30.0);
        assert_eq!(r1c.y, 30.0);
        assert_eq!(r1c.width, 920.0);
        assert_eq!(r1c.height, 1020.0);
        assert_eq!(r2c.x, 30.0 + 920.0 + 20.0);
        assert_eq!(r2c.y, 30.0);
        assert_eq!(r3c.y, r2c.y + r2c.height + 20.0);
        assert_eq!(r3c.y + r3c.height, 1080.0 - 30.0);
    }
}
