// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_core::{Direction, LayoutEvent, LayoutInput, LayoutWindow, Size};
use tempfile::TempDir;

use super::*;
use kylver_core::OverviewWindow;

mod fixtures;
mod stress;

fn write_inline_plugin(
    dir: &Path,
    id: &str,
    defaults_toml: &str,
    script: &str,
) -> LuauLayoutPlugin {
    std::fs::create_dir_all(dir).expect("create plugin dir");
    let manifest = format!(
        "id = \"{id}\"\nname = \"Test\"\nkind = \"layout\"\nentry = \"layout.luau\"\n{defaults_toml}\n"
    );
    std::fs::write(dir.join("manifest.toml"), manifest).expect("write manifest");
    std::fs::write(dir.join("layout.luau"), script).expect("write layout.luau");
    LuauLayoutPlugin::load_dir(dir).expect("load inline layout plugin")
}

fn base_input() -> LayoutInput {
    LayoutInput {
        workspace: 1,
        layout_id: "test.cache".to_owned(),
        output_size: Size::new(1920, 1080),
        top_inset: 32,
        outer_gap: 12,
        inner_gap: 8,
        master_ratio: 0.55,
        focused: Some(WindowId(1)),
        windows: vec![
            LayoutWindow {
                id: WindowId(1),
                order: 0,
                focused: true,
                weight: 1.0,
                committed_size: Size::new(800, 600),
                app_id: "foot".to_owned(),
                title: "terminal".to_owned(),
                floating: false,
                fullscreen: false,
                floating_rect: None,
                min_width: 0,
                min_height: 0,
                max_width: 0,
                max_height: 0,
            },
            LayoutWindow {
                id: WindowId(2),
                order: 1,
                focused: false,
                weight: 1.5,
                committed_size: Size::new(900, 700),
                app_id: "firefox".to_owned(),
                title: "browser".to_owned(),
                floating: false,
                fullscreen: false,
                floating_rect: None,
                min_width: 0,
                min_height: 0,
                max_width: 0,
                max_height: 0,
            },
        ],
    }
}

#[test]
fn ctx_and_defaults_are_cached_by_reference_across_hooks_and_evicted_on_drop_workspace() {
    let tmp = TempDir::new().expect("tempdir");
    let mut plugin = write_inline_plugin(
        &tmp.path().join("cache_ref"),
        "test.cache",
        "[defaults]\nextra_height = 42\nlabel = \"scroll\"",
        fixtures::REFERENCE_CACHE,
    );
    let input = base_input();

    // 1. handle_event builds ctx once (init_workspace runs first on the same ctx, then on_event).
    let fx = plugin
        .handle_event(
            1,
            &LayoutEvent::FocusDirection {
                dir: Direction::Right,
            },
            &input,
        )
        .expect("handle_event");
    assert!(fx.handled);

    // 2. Immediate compute_poses with identical LayoutInput must reuse the exact ctx reference.
    let poses_1 = plugin.compute_poses(&input).expect("compute 1");
    assert_eq!(
        poses_1[&WindowId(1)].rect.x,
        1.0,
        "compute 1 must hit ctx cache"
    );
    assert_eq!(poses_1[&WindowId(1)].rect.y, 1.0, "defaults must be reused");
    assert_eq!(poses_1[&WindowId(1)].rect.height, 342.0);

    // 3. Repeated compute_poses with identical input produces identical poses and hits cache.
    let poses_2 = plugin.compute_poses(&input).expect("compute 2");
    assert_eq!(poses_2[&WindowId(1)].rect, poses_1[&WindowId(1)].rect);
    assert_eq!(poses_2[&WindowId(2)].rect, poses_1[&WindowId(2)].rect);

    // 4. on_command and overview_order with identical input also reuse the exact cached ctx.
    let cmd_fx = plugin
        .handle_command(1, "noop", &BTreeMap::new(), &input)
        .expect("handle_command");
    assert!(cmd_fx.handled);
    let order = plugin
        .query_overview_order(1, &input)
        .expect("query_overview_order");
    assert_eq!(order, Some(vec![WindowId(1), WindowId(2)]));

    let poses_3 = plugin.compute_poses(&input).expect("compute 3");
    // compute_hits = 3, event_hits = 1 (same ctx as init_workspace), command_hits = 1, overview_hits = 1
    assert_eq!(poses_3[&WindowId(1)].z_index, 3 * 100 + 10 + 1 + 1);

    assert_workspace_eviction(&mut plugin, &input);
}

fn assert_workspace_eviction(plugin: &mut LuauLayoutPlugin, input: &LayoutInput) {
    // 5. Dropping an unrelated workspace must NOT evict workspace 1's cached ctx.
    plugin.drop_workspace(2);
    let poses_after_other_drop = plugin.compute_poses(input).expect("compute after ws2 drop");
    assert_eq!(
        poses_after_other_drop[&WindowId(1)].rect.x,
        1.0,
        "dropping workspace 2 must keep workspace 1 cached ctx"
    );

    // 6. Dropping workspace 1 evicts its cached ctx, while defaults stays cached by reference.
    plugin.drop_workspace(1);
    assert!(plugin.cached_contexts.is_empty());
    let poses_after_ws1_drop = plugin.compute_poses(input).expect("compute after ws1 drop");
    // Note: init_workspace runs on the newly built ctx (setting prev_ctx), then compute runs on
    // that same newly built ctx, so check init_same_ctx == false via workspace snapshot!
    let snaps = plugin.export_workspace_snapshots();
    let ws1_state = snaps.get(&1).expect("ws1 state snapshot");
    assert_eq!(
        ws1_state
            .get("init_same_ctx")
            .and_then(serde_json::Value::as_bool),
        Some(false),
        "dropping workspace 1 must rebuild a fresh ctx table"
    );
    assert_eq!(
        ws1_state
            .get("init_same_defaults")
            .and_then(serde_json::Value::as_bool),
        Some(true),
        "defaults table must remain the exact same cached reference across ctx rebuilds"
    );
    assert_eq!(poses_after_ws1_drop[&WindowId(1)].rect.height, 342.0);
}

#[test]
fn ctx_cache_invalidates_on_any_layout_input_change() {
    let tmp = TempDir::new().expect("tempdir");
    let mut plugin = write_inline_plugin(
        &tmp.path().join("cache_invalidation"),
        "test.invalidate",
        "[defaults]\nalpha = 1",
        fixtures::INPUT_CACHE,
    );

    let mut input = base_input();
    let initial = plugin.compute_poses(&input).expect("initial compute");
    assert_eq!(initial[&WindowId(1)].rect.x, 0.0, "first call builds ctx");
    assert_eq!(
        initial[&WindowId(1)].rect.y,
        0.0,
        "first call records defaults"
    );

    // Immediate repeat hits cache.
    let hit = plugin.compute_poses(&input).expect("repeat compute");
    assert_eq!(hit[&WindowId(1)].rect.x, 1.0);
    assert_eq!(hit[&WindowId(1)].rect.y, 1.0);

    for (label, mutate) in INPUT_MUTATIONS {
        mutate(&mut input);
        let fresh = plugin
            .compute_poses(&input)
            .expect("compute after mutation");
        assert_eq!(
            fresh[&WindowId(1)].rect.x,
            0.0,
            "mutating `{label}` must invalidate cached ctx"
        );
        assert_eq!(
            fresh[&WindowId(1)].rect.y,
            1.0,
            "mutating `{label}` must keep cached defaults reference"
        );

        // Next call with the same mutated input must hit the updated cache and match values.
        let cached = plugin.compute_poses(&input).expect("cached compute");
        assert_eq!(
            cached[&WindowId(1)].rect.x,
            1.0,
            "repeat after `{label}` must hit cached ctx"
        );
        assert_cached_geometry(&cached, &fresh);
    }

    // Verify the plugin observed the final mutated values.
    let final_poses = plugin.compute_poses(&input).expect("final compute");
    assert_eq!(final_poses.len(), 3);
    assert_eq!(final_poses[&WindowId(1)].rect.width, 2560.0);
    assert_eq!(final_poses[&WindowId(1)].rect.height, 768.0);
}

#[test]
fn cached_ctx_and_nested_tables_are_readonly() {
    let tmp = TempDir::new().expect("tempdir");
    let mut plugin = write_inline_plugin(
        &tmp.path().join("readonly_ctx"),
        "test.readonly",
        "[defaults]\nvalue = 17\npreset = \"orig\"",
        fixtures::READONLY,
    );
    let input = base_input();

    // Populate cache first.
    let before = plugin.compute_poses(&input).expect("initial compute");
    assert_eq!(before[&WindowId(1)].rect.x, 8.0);
    assert_eq!(before[&WindowId(1)].rect.y, 17.0);

    for target in [
        "ctx",
        "output",
        "gaps",
        "windows",
        "window_entry",
        "committed",
        "defaults",
    ] {
        let err = plugin
            .handle_command(1, target, &BTreeMap::new(), &input)
            .expect_err("mutating readonly ctx table must fail");
        let msg = err.to_string();
        assert!(
            msg.contains("readonly"),
            "expected readonly error when mutating `{target}`, got: {msg}"
        );
    }

    // Cached ctx must remain completely uncorrupted.
    let after = plugin
        .compute_poses(&input)
        .expect("compute after failed mutations");
    assert_eq!(after, before);
}

#[test]
fn stateless_plugin_fast_paths_missing_hooks_without_building_ctx() {
    let tmp = TempDir::new().expect("tempdir");
    let mut plugin = write_inline_plugin(
        &tmp.path().join("stateless_fast_path"),
        "test.stateless",
        "",
        fixtures::STATELESS,
    );
    assert!(plugin.hooks.on_event.is_none());
    assert!(plugin.hooks.on_command.is_none());
    assert!(plugin.hooks.overview_order.is_none());
    assert_no_workspace_hooks(&plugin.hooks);

    let input = base_input();
    let ev_fx = plugin
        .handle_event(
            1,
            &LayoutEvent::FocusDirection {
                dir: Direction::Left,
            },
            &input,
        )
        .expect("stateless handle_event");
    assert_eq!(ev_fx, LayoutEffects::default());

    let cmd_fx = plugin
        .handle_command(1, "anything", &BTreeMap::new(), &input)
        .expect("stateless handle_command");
    assert_eq!(cmd_fx, LayoutEffects::default());

    let order = plugin
        .query_overview_order(1, &input)
        .expect("stateless overview_order");
    assert_eq!(order, None);

    // None of the missing-hook calls should have built or cached a ctx table.
    assert!(
        plugin.cached_contexts.is_empty(),
        "missing hooks must short-circuit before building ctx or entering VM"
    );

    assert_bundled_stateless(&input);
}

#[test]
fn drop_workspace_normalizes_zero_and_one_consistently() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("layouts");
    let mut plugin =
        write_inline_plugin(&root.join("norm"), "test.norm", "", fixtures::NORMALIZATION);

    // 1. Live state + cached ctx for workspace 1, plus pending snapshots at keys 0 and 1.
    let mut input_ws1 = base_input();
    input_ws1.layout_id = "test.norm".to_owned();
    input_ws1.workspace = 1;
    plugin
        .handle_event(1, &LayoutEvent::WorkspaceActivated, &input_ws1)
        .expect("handle_event ws1");
    let mut snapshots = BTreeMap::new();
    snapshots.insert(0, serde_json::json!({ "workspace": 0, "count": 9 }));
    snapshots.insert(1, serde_json::json!({ "workspace": 1, "count": 8 }));
    snapshots.insert(2, serde_json::json!({ "workspace": 2, "count": 7 }));
    plugin.import_workspace_snapshots(snapshots);
    assert!(plugin.workspace_states.contains_key(&1));
    assert_eq!(plugin.cached_contexts.len(), 1);

    // Dropping workspace 0 must normalize to 1 and evict live ws1 state, cached ws1 ctx,
    // and both pending snapshots 0 and 1 while preserving workspace 2.
    plugin.drop_workspace(0);
    assert!(!plugin.workspace_states.contains_key(&1));
    assert_normalized_snapshots(&plugin.pending_snapshots);
    assert!(plugin.cached_contexts.is_empty());

    // 2. Cached ctx built with unnormalized input.workspace == 0 is evicted by drop_workspace(1).
    let mut input_ws0 = input_ws1.clone();
    input_ws0.workspace = 0;
    let poses = plugin.compute_poses(&input_ws0).expect("compute ws0");
    assert_eq!(poses[&WindowId(1)].rect.x, 0.0);
    assert!(plugin.workspace_states.contains_key(&1));
    assert_eq!(plugin.cached_contexts.len(), 1);

    plugin.drop_workspace(1);
    assert!(!plugin.workspace_states.contains_key(&1));
    assert!(plugin.cached_contexts.is_empty());

    // 3. LayoutPluginRegistry::drop_workspace_state(0) also normalizes saved_snapshots.
    let mut reg = LayoutPluginRegistry::discover(vec![root], Some("test.norm"));
    let mut saved = BTreeMap::new();
    saved.insert(0, serde_json::json!({ "count": 5 }));
    saved.insert(1, serde_json::json!({ "count": 6 }));
    saved.insert(2, serde_json::json!({ "count": 7 }));
    reg.saved_snapshots.insert("test.norm".to_owned(), saved);

    reg.on_event(1, &LayoutEvent::WorkspaceActivated, &input_ws1)
        .expect("reg on_event");
    reg.drop_workspace_state(0);

    let reg_snaps = reg
        .saved_snapshots
        .get("test.norm")
        .expect("saved_snapshots entry");
    assert_normalized_snapshots(reg_snaps);
    let reset_poses = reg.compute(&input_ws1).expect("reg compute after drop(0)");
    assert_eq!(reset_poses[&WindowId(1)].rect.x, 0.0);
}

#[test]
fn compute_overview_hook_runs_in_sandbox_and_registry_falls_back_on_error() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().to_path_buf();

    let _grid = write_inline_plugin(
        &root.join("grid"),
        "test.grid",
        "[defaults]\ncols = 2\n",
        fixtures::GRID,
    );

    let broken_script = r#"
local M = {}
function M.compute(ctx)
    local out = {}
    for _, w in ipairs(ctx.windows) do
        out[w.id] = { rect = { x = 0, y = 0, width = 800, height = 600 } }
    end
    return out
end
function M.compute_overview(_state, _ctx)
    error("boom in compute_overview")
end
return M
"#;
    let _broken = write_inline_plugin(&root.join("broken"), "test.broken", "", broken_script);

    let mut reg = LayoutPluginRegistry::discover(vec![root], Some("test.grid"));

    // Hydrate workspace 1 state first via compute.
    let mut layout_in = base_input();
    layout_in.layout_id = "test.grid".to_owned();
    let _ = reg.compute(&layout_in).expect("compute");

    let ov_input = grid_input();

    let ov = reg
        .compute_overview(1, &ov_input)
        .expect("compute_overview ok")
        .expect("custom overview layout");
    assert_eq!(ov.camera_x, 12.5);
    assert_eq!(ov.poses.len(), 2);
    assert_grid_poses(&ov);

    // Returning `nil` from Luau yields `Ok(None)`.
    let mut empty_ov = ov_input.clone();
    empty_ov.items.clear();
    assert!(
        reg.compute_overview(1, &empty_ov)
            .expect("nil compute_overview")
            .is_none()
    );

    // Runtime error in `compute_overview` logs warning and falls back to `Ok(None)` in registry.
    let mut broken_ov = ov_input.clone();
    broken_ov.layout_id = "test.broken".to_owned();
    assert!(
        reg.compute_overview(1, &broken_ov)
            .expect("registry fallback on compute_overview error")
            .is_none()
    );

    // Hot-reload while in overview hydrates pending workspace snapshots directly when
    // `migrate_workspace` is absent so preserved state reaches `compute_overview`.
    reg.rescan_and_reload();
    let ov_after_reload = reg
        .compute_overview(1, &ov_input)
        .expect("compute_overview after hot-reload")
        .expect("hydrated custom overview after hot-reload");
    assert_eq!(ov_after_reload.camera_x, 12.5);
    assert_eq!(ov_after_reload.poses[&WindowId(1)].rect.x, 40.0);
}

#[test]
fn compute_overview_rejects_nan_inf_and_f32_overflow_coordinates() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().to_path_buf();

    let nan_script = fixtures::invalid_pose("0 / 0", "0.5");
    let overflow_script = fixtures::invalid_pose("1e300", "0.5");
    let inf_scale_script = fixtures::invalid_pose("100", "1e300");
    let mut nan_plugin = write_inline_plugin(&root.join("nan"), "test.nan", "", &nan_script);
    let mut overflow_plugin = write_inline_plugin(
        &root.join("overflow"),
        "test.overflow",
        "",
        &overflow_script,
    );
    let mut inf_scale_plugin = write_inline_plugin(
        &root.join("infscale"),
        "test.infscale",
        "",
        &inf_scale_script,
    );

    let base_ov = invalid_pose_input();
    assert!(nan_plugin.compute_overview_layout(1, &base_ov).is_err());
    assert!(
        overflow_plugin
            .compute_overview_layout(1, &base_ov)
            .is_err()
    );
    assert!(
        inf_scale_plugin
            .compute_overview_layout(1, &base_ov)
            .is_err()
    );

    // Registry catches errors and falls back cleanly to Ok(None).
    let mut reg = LayoutPluginRegistry::discover(vec![root], Some("test.nan"));
    for id in ["test.nan", "test.overflow", "test.infscale"] {
        let mut ov = base_ov.clone();
        ov.layout_id = id.to_owned();
        assert!(
            reg.compute_overview(1, &ov)
                .expect("registry fallback")
                .is_none(),
            "plugin `{id}` should fall back to Ok(None)"
        );
    }
}

#[test]
fn default_roots_with_follows_xdg_data_dirs_and_override_precedence() {
    let env = kylver_tokens::XdgEnv {
        home: Some(PathBuf::from("/home/alice")),
        xdg_data_dirs: Some("/opt/distro/share:/usr/share".to_owned()),
        exe_dir: Some(PathBuf::from("/opt/kylver/bin")),
        cwd: Some(PathBuf::from("/work/kylver-de")),
        ..kylver_tokens::XdgEnv::default()
    };

    let roots = LayoutPluginRegistry::default_roots_with(
        &env,
        Some(Path::new("/env/layouts")),
        Some(Path::new("/cli/layouts")),
    );
    assert_eq!(
        roots,
        vec![
            PathBuf::from("/usr/share/kylver/layouts"),
            PathBuf::from("/opt/distro/share/kylver/layouts"),
            PathBuf::from("/opt/kylver/share/kylver/layouts"),
            PathBuf::from("/home/alice/.local/share/kylver/layouts"),
            PathBuf::from("/opt/layouts"),
            PathBuf::from("/work/kylver-de/layouts"),
            PathBuf::from("/env/layouts"),
            PathBuf::from("/cli/layouts"),
            PathBuf::from("/home/alice/.config/kylver/layouts"),
        ]
    );
}

type InputMutation = (&'static str, fn(&mut LayoutInput));
const INPUT_MUTATIONS: [InputMutation; 18] = [
    ("workspace", |i| i.workspace = 2),
    ("output_size", |i| i.output_size = Size::new(2560, 1440)),
    ("top_inset", |i| i.top_inset = 40),
    ("outer_gap", |i| i.outer_gap = 24),
    ("inner_gap", |i| i.inner_gap = 16),
    ("master_ratio", |i| i.master_ratio = 0.65),
    ("focused", |i| i.focused = Some(WindowId(2))),
    ("committed_size", |i| {
        i.windows[0].committed_size = Size::new(1024, 768);
    }),
    ("weight", |i| i.windows[0].weight = 2.0),
    ("title", |i| {
        i.windows[0].title = "updated-title".to_owned();
    }),
    ("app_id", |i| i.windows[0].app_id = "alacritty".to_owned()),
    ("win_focused", |i| i.windows[0].focused = false),
    ("floating", |i| i.windows[0].floating = true),
    ("floating_rect", |i| {
        i.windows[0].floating_rect = Some(Rect::new(40.0, 50.0, 500.0, 400.0));
    }),
    ("fullscreen", |i| i.windows[0].fullscreen = true),
    ("min_size", |i| {
        i.windows[0].min_width = 500;
        i.windows[0].min_height = 400;
    }),
    ("max_size", |i| {
        i.windows[0].max_width = 900;
        i.windows[0].max_height = 700;
    }),
    ("windows_len", |i| {
        i.windows.push(LayoutWindow {
            id: WindowId(3),
            order: 2,
            focused: false,
            weight: 1.0,
            committed_size: Size::new(640, 480),
            app_id: "kitty".to_owned(),
            title: "extra".to_owned(),
            floating: false,
            fullscreen: false,
            floating_rect: None,
            min_width: 0,
            min_height: 0,
            max_width: 0,
            max_height: 0,
        });
    }),
];

fn assert_cached_geometry(cached: &LayoutOutput, fresh: &LayoutOutput) {
    assert_eq!(
        cached[&WindowId(1)].rect.width,
        fresh[&WindowId(1)].rect.width
    );
    assert_eq!(
        cached[&WindowId(1)].rect.height,
        fresh[&WindowId(1)].rect.height
    );
    let cached = &cached[&WindowId(1)];
    let fresh = &fresh[&WindowId(1)];
    assert_eq!(cached.z_index, fresh.z_index);
    assert_eq!(cached.scale, fresh.scale);
}

fn assert_no_workspace_hooks(hooks: &LayoutHooks) {
    assert!(hooks.init_workspace.is_none());
    assert!(hooks.migrate_workspace.is_none());
}

fn assert_bundled_stateless(input: &LayoutInput) {
    // Bundled stateless layouts also return defaults/None cleanly.
    for name in ["master", "dwindle"] {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../layouts")
            .join(name);
        let mut bundled = LuauLayoutPlugin::load_dir(&dir).expect("load bundled layout");
        assert_eq!(
            bundled
                .handle_event(1, &LayoutEvent::WorkspaceActivated, input)
                .expect("bundled handle_event"),
            LayoutEffects::default()
        );
        assert_eq!(
            bundled
                .handle_command(1, "noop", &BTreeMap::new(), input)
                .expect("bundled handle_command"),
            LayoutEffects::default()
        );
        let order = bundled
            .query_overview_order(1, input)
            .expect("bundled overview_order");
        assert_eq!(order, None);
        assert!(bundled.cached_contexts.is_empty());
        let poses = bundled.compute_poses(input).expect("bundled compute");
        assert_eq!(poses.len(), input.windows.len());
        assert_eq!(bundled.cached_contexts.len(), 1);
    }
}

fn assert_normalized_snapshots(reg_snaps: &BTreeMap<u32, serde_json::Value>) {
    assert!(!reg_snaps.contains_key(&0));
    assert!(!reg_snaps.contains_key(&1));
    assert!(reg_snaps.contains_key(&2));
}

fn grid_input() -> OverviewLayoutInput {
    OverviewLayoutInput {
        workspace: 1,
        layout_id: "test.grid".to_owned(),
        output_size: Size::new(1600, 900),
        top_inset: 32,
        top_hud_inset: 56.0,
        items: vec![
            OverviewWindow {
                id: WindowId(1),
                width: 800.0,
                height: 600.0,
                selected: true,
                hovered: false,
                floating: false,
                app_id: "foot".to_owned(),
                title: "terminal".to_owned(),
            },
            OverviewWindow {
                id: WindowId(2),
                width: 900.0,
                height: 700.0,
                selected: false,
                hovered: true,
                floating: false,
                app_id: "firefox".to_owned(),
                title: "browser".to_owned(),
            },
        ],
        camera_x: 0.0,
        manual_pan: false,
        zoom: 0.52,
        card_gap: 28.0,
        label_height: 56.0,
        label_gap: 12.0,
    }
}

fn assert_grid_poses(ov: &OverviewLayout) {
    assert_eq!(ov.poses[&WindowId(1)].rect.x, 40.0);
    assert_eq!(ov.poses[&WindowId(1)].rect.y, 108.0);
    assert_eq!(ov.poses[&WindowId(1)].scale, 0.55);
    let second = &ov.poses[&WindowId(2)];
    assert_eq!(second.rect.x, 540.0);
    assert_eq!(second.scale, 0.45);
}

fn invalid_pose_input() -> OverviewLayoutInput {
    OverviewLayoutInput {
        workspace: 1,
        layout_id: "test.nan".to_owned(),
        output_size: Size::new(1600, 900),
        top_inset: 0,
        top_hud_inset: 0.0,
        items: vec![OverviewWindow {
            id: WindowId(1),
            width: 800.0,
            height: 600.0,
            selected: true,
            hovered: false,
            floating: false,
            app_id: "foot".to_owned(),
            title: "term".to_owned(),
        }],
        camera_x: 0.0,
        manual_pan: false,
        zoom: 0.52,
        card_gap: 28.0,
        label_height: 56.0,
        label_gap: 12.0,
    }
}
