// SPDX-License-Identifier: MIT

use crate::*;
use kylver_core::{
    ChromeMode, Direction, LayoutEngine, LayoutEvent, LayoutInput, LayoutValue, LayoutWindow, Rect,
    Size, TabPosition, WindowChrome, WindowId, WindowPose, WorkspaceTarget,
};
use std::{collections::BTreeMap, path::Path};
use tempfile::TempDir;

fn sample_input(count: usize, master_ratio: f32) -> LayoutInput {
    let windows = (0..count)
        .map(|idx| LayoutWindow {
            id: WindowId((idx + 1) as u64),
            order: idx,
            focused: idx + 1 == count,
            weight: 1.0,
            committed_size: Size::default(),
            app_id: String::new(),
            title: String::new(),
            floating: false,
            fullscreen: false,
            floating_rect: None,
            min_width: 0,
            min_height: 0,
            max_width: 0,
            max_height: 0,
        })
        .collect();
    LayoutInput {
        workspace: 1,
        layout_id: DEFAULT_MASTER_LAYOUT_ID.to_owned(),
        output_size: Size::new(1000, 600),
        top_inset: 0,
        outer_gap: 12,
        inner_gap: 10,
        master_ratio,
        focused: if count > 0 {
            Some(WindowId(count as u64))
        } else {
            None
        },
        windows,
    }
}

#[test]
fn bundled_master_layout_plugin_computes_master_stack_poses() {
    let master_dir = super::bundled_root().join("layouts/master");
    let mut plugin = LuauLayoutPlugin::load_dir(&master_dir).expect("load bundled master");
    assert_eq!(plugin.manifest().id, DEFAULT_MASTER_LAYOUT_ID);

    // 1 window -> full usable area (976x576)
    let poses_1 = plugin
        .compute_poses(&sample_input(1, 0.55))
        .expect("compute 1 window");
    let p1 = poses_1.get(&WindowId(1)).expect("w1 pose");

    assert_eq!(p1.rect, Rect::new(12.0, 12.0, 976.0, 576.0));
    assert_eq!(p1.chrome, WindowChrome::None);
    assert_eq!(p1.chrome_mode(), ChromeMode::None);

    // 3 windows -> master (531x576) + 2 equal stack windows (435x283 each)
    let poses_3 = plugin
        .compute_poses(&sample_input(3, 0.55))
        .expect("compute 3 windows");
    let m = poses_3.get(&WindowId(1)).expect("master");
    let s1 = poses_3.get(&WindowId(2)).expect("stack 1");
    let s2 = poses_3.get(&WindowId(3)).expect("stack 2");
    assert_eq!(m.rect.width, 531.0);
    assert_eq!(m.rect.height, 576.0);

    assert_stack(s1, s2);
}

fn assert_stack(s1: &WindowPose, s2: &WindowPose) {
    assert_eq!(s1.rect.x, 12.0 + 531.0 + 10.0);

    for window in [s1, s2] {
        assert_eq!(window.rect.width, 435.0);
    }
    assert_eq!(s1.rect.height + 10.0 + s2.rect.height, 576.0);
}

#[test]
fn bundled_dwindle_and_scroll_layouts_register_icons_and_compute_poses() {
    let layouts_root = super::bundled_root().join("layouts");
    let mut reg = LayoutPluginRegistry::discover(vec![layouts_root], None);

    assert_layout_catalog(&reg);
    assert_dwindle_splits(&mut reg);
    assert_scroll_follows_focus(&mut reg);
    assert_floating_cascade(&mut reg);
}

fn assert_layout_catalog(reg: &LayoutPluginRegistry) {
    assert_eq!(
        reg.ordered_layout_ids(),
        vec![
            DEFAULT_MASTER_LAYOUT_ID.to_owned(),
            DEFAULT_DWINDLE_LAYOUT_ID.to_owned(),
            DEFAULT_SCROLL_LAYOUT_ID.to_owned(),
            DEFAULT_FLOATING_LAYOUT_ID.to_owned(),
        ]
    );

    for (layout, icon) in [
        (DEFAULT_MASTER_LAYOUT_ID, "layout-master"),
        (DEFAULT_DWINDLE_LAYOUT_ID, "layout-dwindle"),
        (DEFAULT_SCROLL_LAYOUT_ID, "layout-scroll"),
        (DEFAULT_FLOATING_LAYOUT_ID, "layout-floating"),
    ] {
        assert_eq!(reg.icon_for(layout), Some(icon), "{layout}");
    }
}

fn assert_dwindle_splits(reg: &mut LayoutPluginRegistry) {
    // Dwindle with 4 windows splits vertically, then horizontally, then vertically again.
    let mut dwindle_input = sample_input(4, 0.55);
    dwindle_input.layout_id = DEFAULT_DWINDLE_LAYOUT_ID.to_owned();
    let d_poses = reg.compute(&dwindle_input).expect("compute dwindle");
    let d1 = d_poses.get(&WindowId(1)).expect("d1");
    let d2 = d_poses.get(&WindowId(2)).expect("d2");
    let d3 = d_poses.get(&WindowId(3)).expect("d3");
    let d4 = d_poses.get(&WindowId(4)).expect("d4");

    assert_eq!((d1.rect.width, d1.rect.height), (531.0, 576.0));
    assert_eq!(d2.rect.x, d1.rect.x + d1.rect.width + 10.0);

    assert_alternating_splits(d2, d3, d4);
}

fn assert_alternating_splits(d2: &WindowPose, d3: &WindowPose, d4: &WindowPose) {
    assert!(d3.rect.y > d2.rect.y);
    assert!(d4.rect.x > d3.rect.x);
}

fn focus(input: &mut LayoutInput, id: WindowId) {
    input.focused = Some(id);
    for w in &mut input.windows {
        w.focused = w.id == id;
    }
}

fn assert_scroll_follows_focus(reg: &mut LayoutPluginRegistry) {
    // Scroll with 3 windows glides horizontally when focused window moves from 1 to 3.
    let mut scroll_input = sample_input(3, 0.55);
    scroll_input.layout_id = DEFAULT_SCROLL_LAYOUT_ID.to_owned();

    focus(&mut scroll_input, WindowId(1));
    let s_first = reg.compute(&scroll_input).expect("compute scroll focus 1");
    let x1_when_first = s_first[&WindowId(1)].rect.x;
    let x3_when_first = s_first[&WindowId(3)].rect.x;
    assert_eq!(x1_when_first, 12.0);
    assert!(x3_when_first > x1_when_first);

    focus(&mut scroll_input, WindowId(3));
    let s_last = reg.compute(&scroll_input).expect("compute scroll focus 3");
    assert!(
        s_last[&WindowId(3)].rect.x < x3_when_first,
        "camera must scroll left to bring focused window 3 into view"
    );
}

fn assert_floating_cascade(reg: &mut LayoutPluginRegistry) {
    // Floating cascades windows diagonally and raises the focused window above peers.
    let mut float_input = sample_input(3, 0.55);
    float_input.layout_id = DEFAULT_FLOATING_LAYOUT_ID.to_owned();

    focus(&mut float_input, WindowId(2));
    let f_poses = reg.compute(&float_input).expect("compute floating");
    let f1 = &f_poses[&WindowId(1)];
    let f2 = &f_poses[&WindowId(2)];
    let f3 = &f_poses[&WindowId(3)];
    assert_eq!(f1.chrome, WindowChrome::Titlebar);
    assert_eq!(f1.chrome_mode(), ChromeMode::Titlebar);

    for (prev, next) in [(f1, f2), (f2, f3)] {
        assert!(next.rect.x > prev.rect.x && next.rect.y > prev.rect.y);
    }
    assert!(f2.z_index > f1.z_index && f2.z_index > f3.z_index);
}

#[test]
fn sandbox_blocks_infinite_loops_via_budget() {
    let tmp = TempDir::new().expect("tempdir");
    let dir = tmp.path().join("hang");
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(
        dir.join("manifest.toml"),
        r#"
id = "test.hang"
name = "Hang"
kind = "layout"
entry = "layout.luau"
"#,
    )
    .expect("write manifest");
    std::fs::write(
        dir.join("layout.luau"),
        r#"
return {
    compute = function(ctx)
        while true do end
    end
}
"#,
    )
    .expect("write script");

    let mut plugin =
        LuauLayoutPlugin::load_dir_with_budget(&dir, std::time::Duration::from_millis(10))
            .expect("module loads cleanly");

    let err = plugin
        .compute_poses(&sample_input(1, 0.5))
        .expect_err("infinite loop must abort");
    assert!(matches!(err, LuauError::BudgetExceeded { .. }));
}

#[test]
fn user_override_root_shadows_bundled_plugin_by_id() {
    let tmp = TempDir::new().expect("tempdir");
    let sys_root = tmp.path().join("sys");
    let user_root = tmp.path().join("user");
    std::fs::create_dir_all(sys_root.join("master")).expect("mkdir sys");
    std::fs::create_dir_all(user_root.join("master")).expect("mkdir user");

    let manifest = r#"
id = "kylver.master"
name = "Master"
kind = "layout"
entry = "layout.luau"
"#;
    std::fs::write(sys_root.join("master/manifest.toml"), manifest).expect("write");
    std::fs::write(user_root.join("master/manifest.toml"), manifest).expect("write");

    std::fs::write(
        sys_root.join("master/layout.luau"),
        r#"
return {
    compute = function(ctx)
        local out = {}
        for _, w in ipairs(ctx.windows) do
            out[w.id] = { rect = { x = 1, y = 1, width = 100, height = 100 } }
        end
        return out
    end
}
"#,
    )
    .expect("write sys");

    std::fs::write(
        user_root.join("master/layout.luau"),
        r#"
return {
    compute = function(ctx)
        local out = {}
        for _, w in ipairs(ctx.windows) do
            out[w.id] = { rect = { x = 42, y = 42, width = 500, height = 400 } }
        end
        return out
    end
}
"#,
    )
    .expect("write user");

    let mut reg = LayoutPluginRegistry::discover(vec![sys_root, user_root], None);
    assert!(reg.is_plugin_loaded());
    let poses = reg.compute(&sample_input(1, 0.5)).expect("compute");
    let p = poses.get(&WindowId(1)).expect("w1");
    assert_eq!(p.rect.x, 42.0);
    assert_eq!(p.rect.width, 500.0);
}

const STATEFUL_LAYOUT: &str = r#"
local M = {}

function M.init_workspace(ctx)
    return {
        version = 1,
        workspace = ctx.workspace,
        offset_x = 0,
        tabbed = false,
        events_seen = 0,
    }
end

function M.on_event(state, event, ctx)
    state.events_seen = state.events_seen + 1
    if event.type == "focus_direction" and event.dir == "right" then
        state.offset_x = state.offset_x + 50
        return state, {
            handled = true,
            snap_springs = true,
            drop_preview = { x = 10, y = 20, width = 300, height = 400 },
        }
    end
    return state, { handled = false }
end

function M.on_command(state, command, args, ctx)
    if command == "shift" then
        state.offset_x = state.offset_x + (args.px or 0)
        return state, {
            handled = true,
            switch_workspace = args.switch_ws,
        }
    elseif command == "toggle_tabs" then
        state.tabbed = not state.tabbed
        return state, { handled = true }
    end
    return state, { handled = false }
end

function M.overview_order(state, ctx)
    local ids = {}
    for i = #ctx.windows, 1, -1 do
        table.insert(ids, ctx.windows[i].id)
    end
    return ids
end

function M.compute(ctx, state)
    local out = {}
    for idx, w in ipairs(ctx.windows) do
        local is_hidden = state.tabbed and idx > 1
        local strip = nil
        if state.tabbed and idx == 1 then
            strip = {
                position = "left",
                place_within_column = true,
                tabs = {
                    { id = ctx.windows[1].id, active = true, urgent = false },
                    { id = ctx.windows[#ctx.windows].id, active = false, urgent = true },
                },
            }
        end
        out[w.id] = {
            rect = { x = state.offset_x + (idx - 1) * 400, y = 0, width = 400, height = 600 },
            hidden = is_hidden,
            hover_focusable = idx == 1,
            chrome = "none",
            tab_strip = strip,
        }
    end
    return out
end

return M
"#;

#[test]
fn stateful_layout_hooks_per_workspace_isolation_and_hot_reload_preservation() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("layouts");
    let plugin_dir = root.join("stateful");
    std::fs::create_dir_all(&plugin_dir).expect("mkdir");
    std::fs::write(
        plugin_dir.join("manifest.toml"),
        r#"
id = "test.stateful"
name = "Stateful"
kind = "layout"
entry = "layout.luau"
"#,
    )
    .expect("write manifest");

    std::fs::write(plugin_dir.join("layout.luau"), STATEFUL_LAYOUT).expect("write v1");

    let mut reg = LayoutPluginRegistry::discover(vec![root], Some("test.stateful"));
    assert!(reg.is_plugin_loaded());

    let mut ws1_in = sample_input(2, 0.5);
    ws1_in.workspace = 1;
    ws1_in.layout_id = "test.stateful".to_owned();
    ws1_in.windows[0].app_id = "foot".to_owned();
    ws1_in.windows[0].title = "shell".to_owned();

    let mut ws2_in = sample_input(2, 0.5);
    ws2_in.workspace = 2;
    ws2_in.layout_id = "test.stateful".to_owned();

    focus_right(&mut reg, &ws1_in);
    shift_and_tab(&mut reg, &ws1_in);
    let mut args2 = BTreeMap::new();
    args2.insert("px".to_owned(), LayoutValue::Int(200));
    let _ = reg
        .on_command(2, "shift", &args2, &ws2_in)
        .expect("on_command ws2");

    assert_tabbed_workspace(&mut reg, &ws1_in);
    let poses_ws2 = reg.compute(&ws2_in).expect("compute ws2");
    assert_eq!(poses_ws2[&WindowId(1)].rect.x, 200.0);
    assert!(!poses_ws2[&WindowId(2)].hidden);

    // Verify overview_order hook returns reversed order.
    assert_eq!(
        reg.overview_order(1, &ws1_in),
        Some(vec![WindowId(2), WindowId(1)])
    );

    migrate_workspaces(&mut reg, &plugin_dir);
    let reloaded_ws1 = reg.compute(&ws1_in).expect("compute reloaded ws1");
    let reloaded_ws2 = reg.compute(&ws2_in).expect("compute reloaded ws2");
    assert_eq!(reloaded_ws1[&WindowId(1)].rect.x, 135.0); // 125 preserved + 10 migrated
    assert!(reloaded_ws1[&WindowId(2)].hidden); // tabbed flag preserved!
    assert_eq!(reloaded_ws2[&WindowId(1)].rect.x, 210.0); // 200 preserved + 10 migrated

    // Drop workspace 1 state -> resets cleanly to init_workspace (offset_x = 0).
    reg.drop_workspace_state(1);
    let reset_ws1 = reg.compute(&ws1_in).expect("compute reset ws1");
    assert_eq!(reset_ws1[&WindowId(1)].rect.x, 0.0);
    assert!(!reset_ws1[&WindowId(2)].hidden);
}

fn focus_right(reg: &mut LayoutPluginRegistry, ws1_in: &LayoutInput) {
    let fx = reg
        .on_event(
            1,
            &LayoutEvent::FocusDirection {
                dir: Direction::Right,
            },
            ws1_in,
        )
        .expect("on_event");
    assert!(fx.handled);
    assert!(fx.snap_springs);
    assert_eq!(fx.drop_preview, Some(Rect::new(10.0, 20.0, 300.0, 400.0)));
}

fn shift_and_tab(reg: &mut LayoutPluginRegistry, ws1_in: &LayoutInput) {
    let mut args1 = BTreeMap::new();
    args1.insert("px".to_owned(), LayoutValue::Int(75));
    args1.insert(
        "switch_ws".to_owned(),
        LayoutValue::String("down".to_owned()),
    );
    let cmd_fx = reg
        .on_command(1, "shift", &args1, ws1_in)
        .expect("on_command ws1");
    assert!(cmd_fx.handled);
    assert_eq!(cmd_fx.switch_workspace, Some(WorkspaceTarget::Down));

    let _ = reg
        .on_command(1, "toggle_tabs", &BTreeMap::new(), ws1_in)
        .expect("toggle tabs");
}

fn assert_tabbed_workspace(reg: &mut LayoutPluginRegistry, ws1_in: &LayoutInput) {
    let poses_ws1 = reg.compute(ws1_in).expect("compute ws1");
    let p1 = &poses_ws1[&WindowId(1)];
    let p2 = &poses_ws1[&WindowId(2)];
    assert_eq!(p1.rect.x, 125.0); // 50 + 75

    assert_tab_visibility(p1, true);
    assert_tab_visibility(p2, false);
    let strip = p1.tab_strip.as_ref().expect("tab strip parsed");
    assert_eq!(strip.position, TabPosition::Left);
    assert!(strip.place_within_column);

    assert_tab_entries(&strip.tabs);
}

fn assert_tab_entries(tabs: &[kylver_core::TabEntrySpec]) {
    assert_eq!(tabs.len(), 2);
    assert!(tabs[0].active);
    assert!(tabs[1].urgent);
}

fn assert_tab_visibility(pose: &WindowPose, visible: bool) {
    assert_eq!(pose.hidden, !visible);
    assert_eq!(pose.hover_focusable, visible);
}

fn migrate_workspaces(reg: &mut LayoutPluginRegistry, plugin_dir: &Path) {
    // LIVE HOT-RELOAD: rewrite script with `migrate_workspace` adding +10 bonus during v1->v2
    // migration, reload registry, and verify BOTH workspaces survive intact!
    let v2_script = format!(
        "{}\n",
        STATEFUL_LAYOUT.replace(
            "function M.init_workspace(ctx)",
            r#"function M.migrate_workspace(saved, ctx)
    saved.version = 2
    saved.offset_x = (saved.offset_x or 0) + 10
    return saved
end

function M.init_workspace(ctx)"#,
        )
    );
    std::fs::write(plugin_dir.join("layout.luau"), v2_script).expect("write v2");
    reg.rescan_and_reload();
    assert!(reg.is_plugin_loaded());
}

#[test]
fn window_pose_parses_non_uniform_scale_and_3d_perspective_fields() {
    let tmp = TempDir::new().expect("tempdir");
    let dir = tmp.path().join("tilt");
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(
        dir.join("manifest.toml"),
        r#"
id = "test.tilt"
name = "Tilt"
kind = "layout"
entry = "layout.luau"
"#,
    )
    .expect("write manifest");
    std::fs::write(
        dir.join("layout.luau"),
        r#"
return {
    compute = function(ctx)
        return {
            [1] = {
                rect = { x = 10, y = 20, width = 400, height = 300 },
                scale_x = 1.25,
                scale_y = 0.01,
                rotate_x = 0.3,
                rotate_y = -0.45,
                perspective = 900,
            },
            [2] = {
                rect = { x = 50, y = 60, width = 300, height = 200 },
                perspective = -200,
                rotate_x = 0 / 0,
            },
        }
    end
}
"#,
    )
    .expect("write script");

    let mut plugin = LuauLayoutPlugin::load_dir(&dir).expect("load tilt plugin");
    let poses = plugin
        .compute_poses(&sample_input(2, 0.5))
        .expect("compute tilt poses");

    let p1 = &poses[&WindowId(1)];
    assert_eq!(p1.scale_x, 1.25);
    assert_eq!(p1.scale_y, 0.05);
    assert!((p1.rotate_x - 0.3).abs() < 1e-6);
    assert!((p1.rotate_y + 0.45).abs() < 1e-6);
    assert_eq!(p1.perspective, 900.0);

    let p2 = &poses[&WindowId(2)];
    assert_eq!(p2.scale_x, 1.0);
    assert_eq!(p2.scale_y, 1.0);
    assert_eq!(p2.rotate_x, 0.0);
    assert_eq!(p2.rotate_y, 0.0);
    assert_eq!(p2.perspective, 0.0);
}
