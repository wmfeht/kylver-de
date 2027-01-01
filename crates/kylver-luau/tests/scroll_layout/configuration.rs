// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn hot_reload_preserves_columns_widths_tabs_and_camera_per_workspace() {
    let mut layout = Layout::scroll();

    // Workspace 1: custom width on col 1, stacked tabbed col [2, 3], col 4, scrolled camera.
    layout.add(1);
    layout.set_width("700px");

    layout.add_windows([2, 3]);
    layout.command("consume_or_expel_left");
    layout.command("toggle_column_tabbed_display");
    layout.add(4);

    // Capture poses & overview order on workspace 1 BEFORE hot-reload.
    let ws1_poses_before: BTreeMap<WindowId, kylver_core::WindowPose> = (1..=4)
        .map(|id| (WindowId(id), layout.pose(id).clone()))
        .collect();
    let ws1_order_before = layout
        .reg
        .overview_order(1, &layout.state.layout_input_for_workspace(1))
        .expect("ws1 overview order before reload");

    // Workspace 2: independent strip with custom width.
    layout.apply(Action::SwitchWorkspace(2));
    layout.add(10);
    layout.set_width("1100px");
    let ws2_pose_before = layout.pose(10).clone();

    // Perform live `.luau` hot-reload!
    layout.reg.rescan_and_reload();
    assert!(layout.reg.is_plugin_loaded());

    // Relayout workspace 2 and verify exact preservation.
    layout.apply(Action::Relayout);
    assert_eq!(layout.rect(10), ws2_pose_before.rect);

    // Switch back to workspace 1 and verify exact columns, widths, hidden tabs, and camera_x!
    layout.apply(Action::SwitchWorkspace(1));
    for id in 1..=4 {
        let before = &ws1_poses_before[&WindowId(id)];
        let after = layout.pose(id);
        assert_eq!(
            after.rect, before.rect,
            "window {id} rect must survive hot-reload identically"
        );
        assert_eq!(
            after.hidden, before.hidden,
            "window {id} hidden tab flag must survive hot-reload"
        );
        assert_eq!(
            after.chrome_mode(),
            before.chrome_mode(),
            "window {id} chrome mode must survive hot-reload"
        );
    }
    let ws1_order_after = layout
        .reg
        .overview_order(1, &layout.state.layout_input_for_workspace(1))
        .expect("ws1 overview order after reload");
    assert_eq!(ws1_order_after, ws1_order_before);
}

#[test]
fn migrate_workspace_handles_json_null_stringified_keys_and_missing_fields() {
    let mut plugin =
        LuauLayoutPlugin::load_dir(&layouts_dir().join("scroll")).expect("load scroll plugin");

    let saved = legacy_snapshot();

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
    let right = &poses[&WindowId(20)];
    assert_eq!(right.rect.width, 700.0);
    assert!(right.rect.x > poses[&WindowId(11)].rect.x);

    let order = plugin
        .query_overview_order(1, &input)
        .expect("overview_order after migration")
        .expect("non-none order");
    assert_eq!(order, [10, 11, 20].map(WindowId));
}

#[test]
fn config_cache_invalidates_when_defaults_change() {
    // Part A: End-to-end custom manifest defaults + live reload with updated defaults.
    let plugin = ScrollOverride::new();
    plugin
        .write_defaults(
            r#"default_column_width = "600px"
preset_column_widths = "500px,700px"
always_center_single_column = false"#,
        )
        .expect("write initial manifest");

    let mut layout = plugin.load();

    layout.add(1);
    assert_eq!(layout.rect(1).width, 600.0);
    layout.command("switch_preset_column_width");
    assert_eq!(layout.rect(1).width, 700.0);

    // Update manifest defaults on disk and hot-reload.
    plugin
        .write_defaults(
            r#"default_column_width = "820px"
preset_column_widths = "450px,950px"
always_center_single_column = false"#,
        )
        .expect("write updated manifest");
    layout.reg.rescan_and_reload();
    assert!(layout.reg.is_plugin_loaded());

    layout.add(2);
    assert_eq!(
        layout.rect(2).width,
        820.0,
        "new column must reflect updated default_column_width after reload"
    );
    layout.command("switch_preset_column_width");
    assert_eq!(
        layout.rect(2).width,
        950.0,
        "preset cycling must reflect updated preset_column_widths after reload"
    );

    check_defaults_in_one_vm();
}

fn legacy_snapshot() -> serde_json::Value {
    // Craft a snapshot with stringified 1-based object keys (out of order), JSON nulls, and omitted optional fields.
    serde_json::json!({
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
    })
}

fn check_defaults_in_one_vm() {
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
    lua.load(CACHE_DRIVER)
        .set_name("@scroll_config_cache_test")
        .exec()
        .expect("in-VM scroll config cache invalidation checks must pass");
}

const CACHE_DRIVER: &str = r#"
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
