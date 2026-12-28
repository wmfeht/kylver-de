// SPDX-License-Identifier: MIT

use super::parse::read_seq_f32;
use tempfile::TempDir;

use super::*;

fn write_pack(dir: &Path, id: &str, script: &str) {
    std::fs::create_dir_all(dir).expect("mkdir");
    std::fs::write(
        dir.join("manifest.toml"),
        format!(
            r#"
id = "{id}"
name = "{id}"
kind = "decoration"
entry = "decoration.luau"
"#
        ),
    )
    .expect("write manifest");
    std::fs::write(dir.join("decoration.luau"), script).expect("write script");
}

fn assert_conic(spec: &DecorationSpec) {
    assert!(matches!(
        spec.borders[0].paint,
        BorderPaint::Gradient(BorderGradientSpec {
            kind: GradientKind::Conic,
            ..
        })
    ));
}

#[test]
fn declarative_pack_parses_base_and_rules_and_drops_vm() {
    let tmp = TempDir::new().expect("tempdir");
    let dir = tmp.path().join("custom");
    write_pack(
        &dir,
        "test.custom",
        r##"
return {
    base = {
        radius = { token = "base_radius", scale = 2.0, continuous = true },
        border = { width = 2, placement = "outside", color = "border.subtle" },
        shadows = {
            { x = 0, y = 8, blur = 20, color = "#000000", opacity = 0.40, punch_out = true },
        },
        glow = {},
    },
    rules = {
        {
            when = { focused = true },
            border = {
                width = 2,
                gradient = {
                    kind = "conic",
                    angle_deg = 45,
                    speed_deg_per_sec = 30,
                    stops = {
                        { pos = 0.0, color = "border.accent" },
                        { pos = 0.5, color = "#cba6f7" },
                        { pos = 1.0, color = "border.accent" },
                    },
                },
            },
            glow = {
                { placement = "outer", blur = 20, spread = 2, color = { token = "surface.accent", alpha = 0.30 } },
                { placement = "inner", blur = 4, color = "border.accent", opacity = 0.15 },
            },
        },
        {
            when = { app_id = { "foot", "*ghostty*" } },
            radius = 12,
        },
        {
            when = { fullscreen = true },
            enabled = false,
        },
    },
}
"##,
    );

    let mut plugin = LuauDecorationPlugin::load_dir(&dir).expect("load declarative pack");
    assert!(
        !plugin.has_dynamic_resolver(),
        "pure declarative pack should drop its Luau VM"
    );

    let ctx = WindowDecorationContext {
        window_id: WindowId(1),
        focused: true,
        app_id: "com.mitchellh.ghostty",
        ..WindowDecorationContext::default()
    };
    let spec = plugin.resolve(&ctx, 1);
    assert!(spec.enabled);
    assert_eq!(spec.radius.kind, RadiusKind::Fixed([12.0; 4]));
    assert_eq!(spec.glows.len(), 2);
    assert_conic(&spec);
}

#[test]
fn dynamic_resolver_memoizes_and_enforces_budget() {
    let tmp = TempDir::new().expect("tempdir");
    let dir = tmp.path().join("dyn");
    write_pack(
        &dir,
        "test.dyn",
        r##"
local calls = 0
return {
    base = {
        border = { width = 1, color = "border.subtle" },
    },
    resolve = function(ctx)
        calls = calls + 1
        return {
            border = { width = calls, color = "border.accent" },
        }
    end,
}
"##,
    );

    let mut plugin = LuauDecorationPlugin::load_dir(&dir).expect("load dynamic pack");
    assert!(plugin.has_dynamic_resolver());

    let ctx = WindowDecorationContext {
        window_id: WindowId(7),
        focused: true,
        ..WindowDecorationContext::default()
    };
    let s1 = plugin.resolve(&ctx, 1);
    let s2 = plugin.resolve(&ctx, 1);
    assert_eq!(s1.borders[0].widths, BorderWidths::Uniform(1.0));
    assert_eq!(
        s2.borders[0].widths,
        BorderWidths::Uniform(1.0),
        "identical (context, theme_rev) must hit memo cache"
    );

    let s3 = plugin.resolve(&ctx, 2);
    assert_eq!(
        s3.borders[0].widths,
        BorderWidths::Uniform(2.0),
        "bumped theme_rev must invalidate memo cache"
    );

    // Infinite loop in resolve must abort via budget
    let hang_dir = tmp.path().join("hang");
    write_pack(
        &hang_dir,
        "test.hang",
        r#"
return {
    resolve = function(_ctx)
        while true do end
    end,
}
"#,
    );
    let mut hang = LuauDecorationPlugin::load_dir_with_budget(&hang_dir, Duration::from_millis(8))
        .expect("module loads");
    let err = hang
        .resolve_spec(&ctx, 1)
        .expect_err("infinite loop must abort");
    assert!(matches!(err, LuauError::BudgetExceeded { .. }));
}

#[test]
fn registry_shadows_user_packs_and_preserves_last_known_good_on_reload_error() {
    let tmp = TempDir::new().expect("tempdir");
    let sys_root = tmp.path().join("sys");
    let user_root = tmp.path().join("user");
    write_pack(
        &sys_root.join("default"),
        DEFAULT_DECORATION_ID,
        r#"return { base = { border = { width = 1, color = "border.subtle" } } }"#,
    );
    write_pack(
        &user_root.join("default"),
        DEFAULT_DECORATION_ID,
        r#"return { base = { border = { width = 4, color = "border.accent" } } }"#,
    );

    let mut reg = DecorationPluginRegistry::discover(vec![sys_root, user_root.clone()], None);
    assert!(reg.is_plugin_loaded());
    let ctx = WindowDecorationContext::default();
    assert_eq!(
        reg.resolve(&ctx, 1).borders[0].widths,
        BorderWidths::Uniform(4.0)
    );

    // Corrupt the user script and reload -> must keep last-known-good width = 4
    std::fs::write(
        user_root.join("default/decoration.luau"),
        "return {{{ broken",
    )
    .expect("write broken");
    reg.rescan_and_reload();
    assert_eq!(
        reg.resolve(&ctx, 1).borders[0].widths,
        BorderWidths::Uniform(4.0)
    );
}

#[test]
fn bundled_decoration_packs_discover_and_resolve_cleanly() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../decorations");
    let mut reg = DecorationPluginRegistry::discover(vec![root], None);
    assert!(reg.is_plugin_loaded());
    assert_eq!(
        reg.ordered_decoration_ids(),
        vec![
            DEFAULT_DECORATION_ID.to_owned(),
            NEON_DECORATION_ID.to_owned(),
            MINIMAL_DECORATION_ID.to_owned(),
        ]
    );

    let focused = WindowDecorationContext {
        window_id: WindowId(1),
        focused: true,
        ..WindowDecorationContext::default()
    };
    assert_default(&reg.resolve(&focused, 1));
    // Switch via short alias "neon"
    assert_eq!(
        reg.set_active("neon").expect("set neon"),
        NEON_DECORATION_ID
    );
    let neon_spec = reg.resolve(&focused, 1);
    assert_conic(&neon_spec);
    assert!(neon_spec.glows[0].pulse.is_some());

    // Switch via short alias "minimal"
    assert_eq!(
        reg.set_active("minimal").expect("set minimal"),
        MINIMAL_DECORATION_ID
    );
    let min_spec = reg.resolve(&focused, 1);
    assert_eq!(min_spec.borders[0].widths, BorderWidths::Uniform(1.0));
    assert!(min_spec.shadows.is_empty());
    assert!(min_spec.glows.is_empty());

    assert_drop_targets(&mut reg);
}

fn assert_default(default_spec: &DecorationSpec) {
    assert!(default_spec.enabled);
    assert!(default_spec.borders.is_empty());
    assert!(default_spec.glows.is_empty());
    assert_eq!(default_spec.shadows.len(), 2);
}

fn assert_single_solid(spec: &DecorationSpec) {
    assert_eq!(spec.borders.len(), 1);
    assert!(spec.borders[0].dash.is_none());
    assert!(matches!(spec.borders[0].paint, BorderPaint::Solid(_)));
}

fn assert_pulsing(spec: &DecorationSpec) {
    assert_eq!(spec.glows.len(), 2);
    assert!(spec.glows[0].pulse.is_some());
}

fn assert_drop_targets(reg: &mut DecorationPluginRegistry) {
    // Every bundled pack's drop_target rule must omit marching-ants dashed borders and use
    // solid 9-slice-eligible borders with pack-appropriate theme-aware glow highlights.
    let drop_ctx = WindowDecorationContext {
        window_id: WindowId(2),
        drop_target: true,
        ..WindowDecorationContext::default()
    };

    reg.set_active("default").expect("set default");
    let default_drop = reg.resolve(&drop_ctx, 1);
    assert_single_solid(&default_drop);
    assert_pulsing(&default_drop);
    reg.set_active("neon").expect("set neon");
    let neon_drop = reg.resolve(&drop_ctx, 1);
    assert_eq!(neon_drop.borders.len(), 2);
    assert!(
        neon_drop
            .borders
            .iter()
            .all(|b| b.dash.is_none() && matches!(b.paint, BorderPaint::Solid(_)))
    );
    assert_pulsing(&neon_drop);
    reg.set_active("minimal").expect("set minimal");
    let minimal_drop = reg.resolve(&drop_ctx, 1);
    assert_single_solid(&minimal_drop);
    assert_eq!(minimal_drop.borders[0].widths, BorderWidths::Uniform(2.0));
    assert!(minimal_drop.glows.is_empty());
}

#[test]
fn read_seq_f32_rejects_non_finite_and_f32_overflow_values() {
    let lua = Lua::new();
    let tbl = lua.create_table().expect("create table");
    tbl.raw_set(1, 1e300_f64).expect("set");
    tbl.raw_set(2, -1e300_f64).expect("set");
    tbl.raw_set(3, f64::NAN).expect("set");
    tbl.raw_set(4, f64::INFINITY).expect("set");
    tbl.raw_set(5, f64::from(f32::MAX)).expect("set");
    tbl.raw_set(6, f64::from(-f32::MAX)).expect("set");
    tbl.raw_set(7, 12.5_f64).expect("set");

    for index in 1..=4 {
        assert_eq!(read_seq_f32(&tbl, index, 8.0).expect("read"), 8.0);
    }
    assert_eq!(read_seq_f32(&tbl, 5, 8.0).expect("read"), f32::MAX);
    assert_eq!(read_seq_f32(&tbl, 6, 8.0).expect("read"), -f32::MAX);
    assert_eq!(read_seq_f32(&tbl, 7, 8.0).expect("read"), 12.5);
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

    let roots = DecorationPluginRegistry::default_roots_with(
        &env,
        Some(Path::new("/env/decorations")),
        Some(Path::new("/cli/decorations")),
    );
    assert_eq!(
        roots,
        vec![
            PathBuf::from("/usr/share/kylver/decorations"),
            PathBuf::from("/opt/distro/share/kylver/decorations"),
            PathBuf::from("/opt/kylver/share/kylver/decorations"),
            PathBuf::from("/home/alice/.local/share/kylver/decorations"),
            PathBuf::from("/opt/decorations"),
            PathBuf::from("/work/kylver-de/decorations"),
            PathBuf::from("/env/decorations"),
            PathBuf::from("/cli/decorations"),
            PathBuf::from("/home/alice/.config/kylver/decorations"),
        ]
    );
}
