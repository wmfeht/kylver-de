// SPDX-License-Identifier: MIT

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use kylver_luau::{
    ColorSchemePreference, DEFAULT_SYNC_BUDGET, EnumOption, LuauError, MAX_APPEND_ARRAYS,
    MAX_COMMAND_ARGS, MAX_CONTENT_BYTES, MAX_INI_ENTRIES, MAX_RELOAD_ACTIONS, MAX_SCHEMA_DEPTH,
    MAX_SCRIPT_BYTES, MAX_SYNC_OPS, MAX_TEMPLATE_BYTES, MAX_TEMPLATE_FILTERS,
    MAX_TEMPLATE_PATH_SEGMENTS, MAX_TEMPLATE_PLACEHOLDERS, MAX_TEMPLATES_PER_PLUGIN,
    ManagedBlockPlacement, ManifestSource, PluginKind, ReloadAction, SettingFieldKind,
    SettingFieldSchema, SyncCategory, SyncCommandRule, SyncContextInput, SyncDbusRule,
    SyncDefaultMode, SyncManifest, SyncOp, SyncPathsInput, SyncPermissions, SyncPlan, SyncPlugin,
    SyncScalar, SyncSignalKind, SyncSignalRule, classify_sync_dir_source, discover_sync_plugins,
    discover_sync_plugins_with_sources, is_forbidden_dbus_destination, is_forbidden_shell_program,
    is_forbidden_sync_path, normalize_sync_logical_path, register_sync_helpers,
    resolve_and_validate_settings, validate_settings_schema,
};
use kylver_tokens::{InputConfig, SemanticTokens, ThemeTone, XdgEnv, tokyo_night};
use mlua::Lua;
use serde_json::{Map, json};
use tempfile::TempDir;

#[path = "sync_runtime/helpers.rs"]
mod helpers;
#[path = "sync_runtime/kitchen_sink.rs"]
mod kitchen_sink;
#[path = "sync_runtime/loader.rs"]
mod loader;
#[path = "sync_runtime/manifest.rs"]
mod manifest;
#[path = "sync_runtime/settings.rs"]
mod settings;
#[path = "sync_runtime/validation.rs"]
mod validation;
#[path = "sync_runtime/vm.rs"]
mod vm;

fn sample_ctx(tone: ThemeTone) -> SyncContextInput {
    let mut input = InputConfig::default();
    input.cursor.theme = Some("Bibata-Modern-Ice".to_owned());
    input.cursor.size = Some(24);
    let paths = SyncPathsInput {
        home: "/home/tester".to_owned(),
        config_home: "/home/tester/.config".to_owned(),
        data_home: "/home/tester/.local/share".to_owned(),
        cache_home: "/home/tester/.cache".to_owned(),
        state_home: "/home/tester/.local/state".to_owned(),
    };
    let mut ctx = SyncContextInput::from_tokens(tokyo_night(), tone, &input, paths);
    ctx.files.insert(
        "$XDG_CONFIG_HOME/kitty/kitty.conf".to_owned(),
        "font_size 11\n".to_owned(),
    );
    ctx
}

fn write_plugin(dir: &Path, manifest_toml: &str, script_luau: &str) {
    fs::create_dir_all(dir).expect("mkdir plugin dir");
    fs::write(dir.join("manifest.toml"), manifest_toml).expect("write manifest");
    fs::write(dir.join("sync.luau"), script_luau).expect("write script");
}

#[test]
fn valid_sync_manifest_parses_all_sections_cleanly() {
    let manifest =
        SyncManifest::from_toml_str(manifest::sample_manifest_toml(), Path::new("manifest.toml"))
            .expect("valid manifest must parse");
    manifest::assert_metadata(&manifest);
    manifest::assert_assets(&manifest);
    assert_eq!(manifest.permissions.signals.len(), 1);
    assert_eq!(
        manifest.permissions.signals[0],
        SyncSignalRule {
            process: "kitty".to_owned(),
            signal: SyncSignalKind::Usr1,
        }
    );
    assert_eq!(manifest.settings_schema.len(), 3);
}

#[test]
fn omitted_default_mode_defaults_to_opt_in() {
    let manifest = SyncManifest::from_toml_str(
        r#"
id = "user.minimal"
name = "Minimal Sync"
kind = "sync"
"#,
        Path::new("manifest.toml"),
    )
    .expect("minimal manifest must parse");
    assert_eq!(manifest.default_mode, SyncDefaultMode::OptIn);
}

#[test]
fn manifest_rejects_traversal_expanded_denylist_globs_shells_and_invalid_schemas() {
    manifest::assert_forbidden_paths();
    manifest::assert_safe_neighbors();
    manifest::assert_glob_policy();
    manifest::assert_invalid_paths();
    manifest::assert_invalid_manifests();
    manifest::assert_forbidden_programs();
    // Safe command rule helper check.
    let rule = SyncCommandRule {
        program: "tmux".to_owned(),
        args_prefix: vec!["source-file".to_owned()],
    };
    assert!(!is_forbidden_shell_program("tmux"));
    assert!(!is_forbidden_shell_program("xrdb"));
    manifest::assert_command_prefix(&rule);
}

#[test]
fn dbus_gating_rejects_undeclared_malformed_and_denylisted_destinations() {
    manifest::assert_forbidden_destinations();
    // Valid manifest declaring one exact D-Bus rule.
    let manifest = SyncManifest::from_toml_str(
        r#"
id = "kylver.dbusok"
name = "DBus OK"
kind = "sync"
[permissions]
dbus = [
    { destination = "org.example.Demo", path = "/org/example/Demo", interface = "org.example.Demo", method = "Reload" }
]
"#,
        Path::new("manifest.toml"),
    )
    .expect("valid dbus manifest");

    // Exact match passes.
    let ok_plan = SyncPlan {
        ops: Vec::new(),
        reload: vec![ReloadAction::Dbus {
            destination: "org.example.Demo".to_owned(),
            path: "/org/example/Demo".to_owned(),
            interface: "org.example.Demo".to_owned(),
            method: "Reload".to_owned(),
            args: vec![json!("dark")],
        }],
    };
    ok_plan
        .validate_against(&manifest)
        .expect("declared D-Bus call must pass");

    manifest::assert_undeclared_calls(&manifest);
}

#[test]
fn settings_schema_depth_guard_key_whitespace_and_enum_label_validation() {
    settings::reject_deep_schema();
    settings::reject_invalid_keys();
    settings::reject_empty_labels();
}

#[test]
fn settings_resolution_merges_overrides_clamps_ranges_and_falls_back_cleanly() {
    let schema = settings::schema();
    let mut defaults = Map::new();
    defaults.insert("enabled".to_owned(), json!(true));
    defaults.insert("font_size".to_owned(), json!(12));
    defaults.insert("opacity".to_owned(), json!(0.92));
    defaults.insert("style".to_owned(), json!("semantic"));
    defaults.insert("tags".to_owned(), json!(["a", "b"]));
    defaults.insert("rules".to_owned(), json!([]));
    defaults.insert("extra_default".to_owned(), json!("keep"));

    let mut overrides = Map::new();
    overrides.insert("enabled".to_owned(), json!("not-a-bool"));
    overrides.insert("font_size".to_owned(), json!(999));
    overrides.insert("opacity".to_owned(), json!(-5.0));
    overrides.insert("style".to_owned(), json!("unknown-variant"));
    overrides.insert("tags".to_owned(), json!(["ok", 42]));
    overrides.insert(
        "rules".to_owned(),
        json!([{ "name": "primary", "weight": 50 }]),
    );
    overrides.insert("custom_unschemed".to_owned(), json!("passed-through"));

    let resolved = resolve_and_validate_settings(&defaults, &schema, &overrides);
    settings::assert_scalar_overrides(&resolved);
    settings::assert_lists(&resolved);
    assert_eq!(resolved["extra_default"], json!("keep"));
    assert_eq!(resolved["custom_unschemed"], json!("passed-through"));
}

#[test]
fn kylver_color_and_template_helpers_enforce_clamps_aliases_and_dos_bounds() {
    let lua = Lua::new();
    lua.sandbox(true).expect("enable sandbox");
    register_sync_helpers(&lua).expect("register helpers");

    helpers::assert_colors(&lua);
    helpers::assert_filters(&lua);
    helpers::assert_template_errors(&lua);
}

#[test]
fn validate_against_enforces_symlinks_modes_injections_commands_and_limits() {
    let manifest = SyncManifest::from_toml_str(
        r#"
id = "kylver.test"
name = "Test"
kind = "sync"

[permissions]
writes = [
    "$XDG_CONFIG_HOME/demo/theme.conf",
    "$XDG_CONFIG_HOME/demo/current",
    "$XDG_CONFIG_HOME/demo/app.conf",
    "$XDG_CONFIG_HOME/demo/settings.ini",
    "$HOME/.demo_link",
]
gsettings_schemas = ["org.gnome.desktop.interface"]
signals = [{ process = "demo", signal = "USR1" }]
commands = [{ program = "xrdb", args_prefix = ["-merge"] }]
"#,
        Path::new("manifest.toml"),
    )
    .expect("manifest must be valid");

    validation::valid_plan(&manifest);
    validation::symlink_targets(&manifest);
    validation::file_modes(&manifest);
    validation::ini_injections(&manifest);
    validation::managed_blocks(&manifest);
    validation::gsettings(&manifest);
    validation::command_prefix(&manifest);
    validation::plan_limits(&manifest);
    validation::entry_limits(&manifest);
    validation::unvalidated_permissions();
}

#[test]
fn vm_memory_limit_billion_laughs_dag_sparse_arrays_and_frozen_ctx() {
    let tmp = TempDir::new().expect("tempdir");

    vm::memory_limit(&tmp);
    vm::shared_table_dag(&tmp);
    vm::invalid_output(&tmp);
    vm::frozen_context(&tmp);
}

#[test]
fn infinite_loop_in_reduce_aborts_with_budget_exceeded() {
    let tmp = TempDir::new().expect("tempdir");
    let dir = tmp.path().join("hang");
    vm::write_infinite_loop(&dir);

    let plugin = SyncPlugin::load_from_dir_with_budget(
        &dir,
        ManifestSource::User,
        Duration::from_millis(10),
    )
    .expect("load hang plugin");
    let err = plugin
        .reduce(&sample_ctx(ThemeTone::Default))
        .expect_err("infinite loop must abort");
    assert!(matches!(err, LuauError::BudgetExceeded { .. }));
    assert_eq!(DEFAULT_SYNC_BUDGET, Duration::from_millis(15));
}

#[test]
fn plugin_loader_rejects_symlinks_escapes_and_oversized_files() {
    let tmp = TempDir::new().expect("tempdir");
    loader::symlinks(&tmp);
    loader::oversized_files(&tmp);
    loader::template_count(&tmp);
}

#[test]
fn end_to_end_reduce_lowers_and_normalizes_all_sync_ops_and_reload_actions() {
    let tmp = TempDir::new().expect("tempdir");
    let dir = tmp.path().join("kylver.kitchensink");
    kitchen_sink::write_files(&dir);
    let plugin = SyncPlugin::load_from_dir(&dir, ManifestSource::Bundled).expect("load plugin");
    let mut ctx = sample_ctx(ThemeTone::Darker);
    // Out-of-range user override (5.0) must be clamped to 1.0 before entering Luau.
    ctx.settings.insert("opacity".to_owned(), json!(5.0));
    ctx.settings
        .insert("style".to_owned(), json!("invalid-enum"));

    assert_eq!(
        ctx.appearance.color_scheme,
        ColorSchemePreference::PreferDark
    );
    let plan = plugin.reduce(&ctx).expect("reduce must succeed");
    assert_eq!(plan.ops.len(), 8);
    assert_eq!(plan.reload.len(), 3);

    kitchen_sink::assert_writes(&plan, &ctx);
    kitchen_sink::assert_merges(&plan);
    kitchen_sink::assert_links_and_settings(&plan);
    kitchen_sink::assert_reload(&plan);
}

#[test]
fn discover_sync_plugins_applies_layered_precedence_and_isolates_errors() {
    let tmp = TempDir::new().expect("tempdir");
    let sys_dir = tmp.path().join("sys");
    let user_dir = tmp.path().join("user");

    loader::write_system_plugins(&sys_dir);
    let user_broken = loader::write_user_plugins(&user_dir);
    let discovered = discover_sync_plugins(&[sys_dir.clone(), user_dir.clone()]);
    let mut loaded: BTreeMap<String, SyncPlugin> = BTreeMap::new();
    let mut err_dirs: Vec<PathBuf> = Vec::new();
    for item in discovered {
        match item {
            Ok(plugin) => {
                loaded.insert(plugin.manifest().id.clone(), plugin);
            }
            Err((dir, _err)) => err_dirs.push(dir),
        }
    }

    assert_eq!(loaded.len(), 2);
    assert_eq!(err_dirs, vec![user_broken]);

    let alpha = &loaded["kylver.alpha"];
    assert_eq!(alpha.manifest().name, "User Alpha");
    assert_eq!(alpha.source(), ManifestSource::User);
    let plan = alpha
        .reduce(&sample_ctx(ThemeTone::Default))
        .expect("reduce shadowed alpha");
    assert_eq!(
        plan.ops[0],
        SyncOp::Write {
            path: "$XDG_CONFIG_HOME/alpha/theme.conf".to_owned(),
            content: "user-override".to_owned(),
            mode: None,
        }
    );

    // Fail-closed: temporary directories outside /usr/share, /usr/local/share, /opt are User.
    let beta = &loaded["kylver.beta"];
    assert_eq!(beta.source(), ManifestSource::User);

    let explicit = discover_sync_plugins_with_sources(&[
        (sys_dir, ManifestSource::Bundled),
        (user_dir, ManifestSource::User),
    ]);
    let mut explicit_map = BTreeMap::new();
    for plugin in explicit.into_iter().flatten() {
        explicit_map.insert(plugin.manifest().id.clone(), plugin.source());
    }
    assert_eq!(explicit_map["kylver.alpha"], ManifestSource::User);
    assert_eq!(explicit_map["kylver.beta"], ManifestSource::Bundled);
}

#[test]
fn classify_sync_dir_source_is_fail_closed() {
    let xdg = XdgEnv {
        home: Some(PathBuf::from("/home/alice")),
        xdg_config_home: Some(PathBuf::from("/home/alice/.config")),
        xdg_data_home: Some(PathBuf::from("/home/alice/.local/share")),
        xdg_cache_home: Some(PathBuf::from("/home/alice/.cache")),
        xdg_state_home: Some(PathBuf::from("/home/alice/.local/state")),
        ..XdgEnv::default()
    };

    // Only read-only system installation prefixes outside $HOME are Bundled.
    for bundled in [
        "/usr/share/kylver/sync",
        "/usr/local/share/kylver/sync",
        "/opt/kylver/sync",
    ] {
        assert_eq!(
            classify_sync_dir_source(Path::new(bundled), &xdg),
            ManifestSource::Bundled,
            "expected `{bundled}` to classify as Bundled"
        );
    }

    // Everything under $HOME, XDG user roots, CWD, /tmp, traversal, or bogus prefixes is User.
    for user_path in [
        "/home/alice/.config/kylver/sync",
        "/home/alice/.local/share/kylver/sync",
        "/home/alice/dev/kylver-de/sync",
        "/tmp/kylver-sync",
        "./sync",
        "sync",
        "/usr/share-evil/kylver/sync",
        "/usr/share/kylver/../../../home/alice/sync",
        "/etc/kylver/sync",
    ] {
        assert_eq!(
            classify_sync_dir_source(Path::new(user_path), &xdg),
            ManifestSource::User,
            "expected `{user_path}` to classify fail-closed as User"
        );
    }

    // Even if $HOME itself were somehow placed under /opt, it must still classify as User.
    let home_in_opt = XdgEnv {
        home: Some(PathBuf::from("/opt/users/alice")),
        ..XdgEnv::default()
    };
    assert_eq!(
        classify_sync_dir_source(
            Path::new("/opt/users/alice/.local/share/kylver/sync"),
            &home_in_opt
        ),
        ManifestSource::User
    );
}

#[test]
fn managed_block_placement_and_merge_toml_append_arrays_validation() {
    let tmp = TempDir::new().expect("tempdir");

    // 1. Invalid ManagedBlock placement value rejected with InvalidOutput.
    let bad_placement_dir = tmp.path().join("bad_placement");
    vm::write_bad_placement(&bad_placement_dir);
    let plugin = SyncPlugin::load_from_dir(&bad_placement_dir, ManifestSource::User).expect("load");
    assert!(matches!(
        plugin.reduce(&sample_ctx(ThemeTone::Default)),
        Err(LuauError::InvalidOutput { .. })
    ));

    validation::append_arrays();
}

#[test]
fn reduce_enforces_manifest_permissions_on_luau_output() {
    let tmp = TempDir::new().expect("tempdir");
    let dir = tmp.path().join("rogue");
    vm::write_undeclared_path(&dir);

    let plugin = SyncPlugin::load_from_dir(&dir, ManifestSource::User).expect("load plugin");
    let err = plugin
        .reduce(&SyncContextInput::from_tokens(
            SemanticTokens::default(),
            ThemeTone::Default,
            &InputConfig::default(),
            SyncPathsInput::default(),
        ))
        .expect_err("undeclared write from Luau must be rejected");
    assert!(matches!(err, LuauError::InvalidOutput { .. }));
}

#[test]
fn manifest_id_rejects_dot_traversal_and_unsafe_path_components() {
    for bad_id in [
        ".",
        "..",
        "foo..bar",
        ".leading",
        "trailing.",
        "../escape",
        "a/b",
    ] {
        let manifest = SyncManifest {
            id: bad_id.to_owned(),
            name: "Bad ID".to_owned(),
            version: "0.1.0".to_owned(),
            kind: PluginKind::Sync,
            entry: "sync.luau".to_owned(),
            category: SyncCategory::Desktop,
            description: String::new(),
            default_mode: SyncDefaultMode::Auto,
            templates: Vec::new(),
            detect: Default::default(),
            permissions: SyncPermissions::default(),
            defaults: Map::new(),
            settings_schema: Vec::new(),
        };
        assert!(
            matches!(manifest.validate(), Err(LuauError::InvalidManifest { .. })),
            "manifest id `{bad_id}` must be rejected"
        );
    }

    // Valid single-component reverse-DNS ID passes.
    let valid_toml = r#"
id = "kylver.safe-plugin_1"
name = "Safe"
kind = "sync"
"#;
    SyncManifest::from_toml_str(valid_toml, Path::new("manifest.toml"))
        .expect("valid manifest id must pass");
}
