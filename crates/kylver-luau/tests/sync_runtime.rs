//! Comprehensive unit, security, and regression tests for the WP-2 external theme sync Luau
//! runtime (`sync_manifest`, `sync_plan`, `sync_helpers`, `sync`, and shared `ext_manifest`
//! settings resolution).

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

fn sample_manifest_toml() -> &'static str {
    r#"
id = "kylver.kitty"
name = "Kitty Terminal"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "terminal"
description = "Syncs Kylver theme colors to Kitty."
default_mode = "auto"
templates = ["templates/theme.conf.tmpl"]

[detect]
binaries = ["kitty"]
paths = ["$XDG_CONFIG_HOME/kitty"]
flatpaks = ["net.kovidgoyal.kitty"]

[permissions]
writes = [
    "$XDG_CONFIG_HOME/kitty/kylver-theme.conf",
    "$XDG_CONFIG_HOME/kitty/kitty.conf",
]
reads = [
    "$XDG_CONFIG_HOME/kitty/kitty.conf",
    "$XDG_CONFIG_HOME/kitty/*.conf",
]
gsettings_schemas = []
signals = [
    { process = "kitty", signal = "USR1" },
]
commands = []
dbus = []

[defaults]
sync_font = true
opacity_override = 0.0
palette_style = "semantic"

[[settings_schema]]
key = "sync_font"
label = "Sync Monospace Font"
type = "bool"

[[settings_schema]]
key = "opacity_override"
label = "Custom Opacity Override"
type = "float"
min = 0.0
max = 1.0
step = 0.05

[[settings_schema]]
key = "palette_style"
label = "Palette Style"
type = "enum"
options = [
    { value = "semantic", label = "Semantic" },
    { value = "muted", label = "Muted" },
]
"#
}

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
    let manifest = SyncManifest::from_toml_str(sample_manifest_toml(), Path::new("manifest.toml"))
        .expect("valid manifest must parse");
    assert_eq!(manifest.id, "kylver.kitty");
    assert_eq!(manifest.kind, PluginKind::Sync);
    assert_eq!(manifest.category, SyncCategory::Terminal);
    assert_eq!(manifest.default_mode, SyncDefaultMode::Auto);
    assert_eq!(manifest.entry, "sync.luau");
    assert_eq!(manifest.templates, vec!["templates/theme.conf.tmpl"]);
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
fn manifest_rejects_traversal_expanded_denylist_globs_shells_and_invalid_schemas() {
    // [BLOCKER-5] Expanded sensitive subpaths, bare anchors, and tilde paths.
    let forbidden_cases = [
        "$HOME/.ssh/authorized_keys",
        "$HOME/.ssh",
        "$HOME//./.ssh/./config",
        "$HOME/.gnupg/gpg.conf",
        "$HOME/.pki/nssdb/cert9.db",
        "$HOME/.bashrc",
        "$HOME/.bash_profile",
        "$HOME/.bash_login",
        "$HOME/.bash_logout",
        "$HOME/.profile",
        "$HOME/.zshrc",
        "$HOME/.zshenv",
        "$HOME/.zprofile",
        "$HOME/.zlogin",
        "$HOME/.zlogout",
        "$HOME/.kshrc",
        "$HOME/.cshrc",
        "$HOME/.tcshrc",
        "$HOME/.xprofile",
        "$HOME/.xinitrc",
        "$HOME/.xsession",
        "$HOME/.xsessionrc",
        "$HOME/.pam_environment",
        "$HOME/.local/bin/evil",
        "$HOME/.config/autostart/evil.desktop",
        "$XDG_CONFIG_HOME/autostart/evil.desktop",
        "$HOME/.config/systemd/user/evil.service",
        "$XDG_CONFIG_HOME/systemd/user/evil.service",
        "$HOME/.config/environment.d/99-evil.conf",
        "$XDG_CONFIG_HOME/environment.d/99-evil.conf",
        "$HOME/.local/share/systemd/user/evil.service",
        "$XDG_DATA_HOME/systemd/user/evil.service",
        "$HOME/.local/share/dbus-1/services/evil.service",
        "$XDG_DATA_HOME/dbus-1/services/evil.service",
        "$HOME/.local/share/applications/evil.desktop",
        "$XDG_DATA_HOME/applications/evil.desktop",
        "$HOME/.local/share/keyrings/login.keyring",
        "$XDG_DATA_HOME/keyrings/login.keyring",
        "$HOME/.gitconfig",
        "$HOME/.config/git/config",
        "$XDG_CONFIG_HOME/git/config",
        "$HOME/.netrc",
        "$HOME/.aws/credentials",
        "$HOME/.kube/config",
        "$HOME/.docker/config.json",
        "$HOME/.password-store/bank.gpg",
        "$HOME/.config/kylver/theme.toml",
        "$XDG_CONFIG_HOME/kylver/theme.toml",
        "$XDG_CONFIG_HOME//./kylver/./sync.toml",
        "$HOME/.local/share/kylver/sync/evil/sync.luau",
        "$XDG_DATA_HOME/kylver/sync/evil/sync.luau",
        "$HOME/.local/state/kylver/sync-state.json",
        "$XDG_STATE_HOME/kylver/sync-state.json",
        ".config/kylver/theme.toml",
        ".local/share/kylver/sync/evil/sync.luau",
        ".local/state/kylver/sync-state.json",
        ".ssh/id_ed25519",
        // [EDGE-CASE-6] Bare anchors & tilde paths must return true.
        "$HOME",
        "$XDG_CONFIG_HOME",
        "$XDG_DATA_HOME",
        "$XDG_CACHE_HOME",
        "$XDG_STATE_HOME",
        "$HOME/",
        "$XDG_CONFIG_HOME/",
        "$UNKNOWN_VAR/foo",
        "~",
        "~/",
        "~/.ssh/id_rsa",
        "~/.bashrc",
        "~root/.ssh/authorized_keys",
    ];
    for bad in forbidden_cases {
        assert!(
            is_forbidden_sync_path(bad),
            "expected `{bad}` to be caught by is_forbidden_sync_path"
        );
        if bad.starts_with('$') || bad.starts_with('~') {
            assert!(
                normalize_sync_logical_path(bad, false).is_err(),
                "expected `{bad}` to be rejected by normalize_sync_logical_path"
            );
        }
    }

    // Exact segment matching & case-sensitivity: nearby safe paths must NOT be falsely blocked.
    for safe in [
        "$XDG_CONFIG_HOME/kylver-extra/theme.conf",
        "$XDG_CONFIG_HOME/kitty/kylver-theme.conf",
        "$XDG_DATA_HOME/my-keyrings/theme.conf",
        "$HOME/.Xresources",
        "$HOME/.gtkrc-2.0",
        "$HOME/.SSH/not-dot-ssh",
    ] {
        assert!(
            !is_forbidden_sync_path(safe),
            "expected `{safe}` to be allowed"
        );
        assert!(
            normalize_sync_logical_path(safe, false).is_ok(),
            "expected `{safe}` to normalize cleanly"
        );
    }

    // [BUG-1] Glob metacharacters rejected in writes anywhere and in top-level read segments.
    for bad_read_glob in [
        "$HOME/.ss*/*",
        "$HOME/.[s]sh/id_rsa",
        "$HOME/.bash?c",
        "$XDG_CONFIG_HOME/kylve*/*",
        "$XDG_CONFIG_HOME/[k]ylver/theme.toml",
        "$XDG_DATA_HOME/keyring*/*",
        "$XDG_CACHE_HOME/app*/*",
        "$XDG_STATE_HOME/app?/*",
        "$HOME/.config/kylve*/*",
        "$HOME/.local/share/keyring*/*",
        "$HOME/.local/b*n/*",
    ] {
        assert!(
            normalize_sync_logical_path(bad_read_glob, true).is_err(),
            "expected read glob `{bad_read_glob}` to be rejected"
        );
    }
    // Safe sub-file globs inside an explicit non-forbidden app directory remain allowed for reads,
    // while still rejected for writes.
    assert!(normalize_sync_logical_path("$XDG_CONFIG_HOME/kitty/*.conf", true).is_ok());
    assert!(normalize_sync_logical_path("$XDG_CONFIG_HOME/kitty/*.conf", false).is_err());
    assert!(normalize_sync_logical_path("$XDG_CONFIG_HOME/kitty/[a-z].conf", false).is_err());

    // Traversal, raw absolute paths, unanchored paths, non-dotfile $HOME, NUL.
    for bad in [
        "/etc/passwd",
        "/home/user/.config/kitty/kitty.conf",
        "kitty/kitty.conf",
        "$XDG_CONFIG_HOME/",
        "$XDG_CONFIG_HOME/.",
        "$XDG_CONFIG_HOME/kitty/../kylver/theme.toml",
        "$XDG_CONFIG_HOME/kitty/theme\0.conf",
        "$HOME/Documents/notes.txt",
        "$HOME/.",
    ] {
        assert!(
            normalize_sync_logical_path(bad, false).is_err(),
            "expected write path `{bad}` to be rejected"
        );
    }

    // Manifest-level rejections (including [BUG-3] backslash, [EDGE-CASE-5] detect validation).
    let bad_manifests = [
        r#"
id = ""
name = "Empty"
kind = "sync"
"#,
        r#"
id = "kylver.bad"
name = "Wrong Kind"
kind = "layout"
"#,
        r#"
id = "kylver.bad"
name = "Escape Entry"
kind = "sync"
entry = "../escape.luau"
"#,
        r#"
id = "kylver.bad"
name = "Backslash Entry"
kind = "sync"
entry = "sub\\sync.luau"
"#,
        r#"
id = "kylver.bad"
name = "Abs Entry"
kind = "sync"
entry = "/tmp/sync.luau"
"#,
        r#"
id = "kylver.bad"
name = "Escape Template"
kind = "sync"
templates = ["templates/../../secret.tmpl"]
"#,
        r#"
id = "kylver.bad"
name = "Forbidden Write"
kind = "sync"
[permissions]
writes = ["$XDG_CONFIG_HOME/kylver/theme.toml"]
"#,
        r#"
id = "kylver.bad"
name = "Bad Signal Process"
kind = "sync"
[permissions]
signals = [{ process = "/usr/bin/kitty", signal = "USR1" }]
"#,
        r#"
id = "kylver.bad"
name = "Invalid Schema Min Max"
kind = "sync"
[[settings_schema]]
key = "opacity"
label = "Opacity"
type = "float"
min = 1.0
max = 0.5
"#,
        r#"
id = "kylver.bad"
name = "Empty Enum Options"
kind = "sync"
[[settings_schema]]
key = "style"
label = "Style"
type = "enum"
options = []
"#,
        r#"
id = "kylver.bad"
name = "Bad Detect Path"
kind = "sync"
[detect]
paths = ["/etc/passwd"]
"#,
        r#"
id = "kylver.bad"
name = "Forbidden Detect Path"
kind = "sync"
[detect]
paths = ["$HOME/.ssh"]
"#,
        r#"
id = "kylver.bad"
name = "Bad Detect Binary"
kind = "sync"
[detect]
binaries = ["/usr/bin/kitty"]
"#,
        r#"
id = "kylver.bad"
name = "Bad Detect Flatpak"
kind = "sync"
[detect]
flatpaks = ["not-reverse-dns"]
"#,
    ];

    for (idx, toml_src) in bad_manifests.iter().enumerate() {
        assert!(
            SyncManifest::from_toml_str(toml_src, Path::new("manifest.toml")).is_err(),
            "bad manifest #{idx} must fail validation"
        );
    }

    // [BLOCKER-6] Shells, interpreters, trampolines, wrappers, and versioned suffixes rejected.
    let forbidden_programs = [
        "sh",
        "bash",
        "bash5",
        "dash",
        "zsh",
        "zsh5",
        "fish",
        "ksh",
        "ksh93",
        "csh",
        "tcsh",
        "ash",
        "rbash",
        "yash",
        "nu",
        "nushell",
        "env",
        "busybox",
        "python",
        "python3",
        "python3.12",
        "perl",
        "perl5",
        "ruby",
        "ruby3.3",
        "node",
        "deno",
        "bun",
        "lua",
        "luajit",
        "awk",
        "gawk",
        "mawk",
        "sed",
        "php",
        "tclsh",
        "xargs",
        "find",
        "nohup",
        "timeout",
        "setsid",
        "nice",
        "stdbuf",
        "script",
        "systemd-run",
        "flatpak-spawn",
        "bwrap",
        "unshare",
        "chroot",
        "strace",
        "gdb",
        "sudo",
        "su",
        "doas",
        "pkexec",
        "ssh",
        "gdbus",
        "busctl",
        "BASH",
        "/bin/sh",
    ];
    for prog in forbidden_programs {
        assert!(
            is_forbidden_shell_program(prog),
            "expected `{prog}` to be flagged as forbidden command"
        );
        let src = format!(
            r#"
id = "kylver.shell"
name = "Shell"
kind = "sync"
[permissions]
commands = [{{ program = "{prog}", args_prefix = [] }}]
"#
        );
        assert!(
            SyncManifest::from_toml_str(&src, Path::new("manifest.toml")).is_err(),
            "manifest with command `{prog}` must be rejected"
        );
    }

    // Safe command rule helper check.
    let rule = SyncCommandRule {
        program: "tmux".to_owned(),
        args_prefix: vec!["source-file".to_owned()],
    };
    assert!(!is_forbidden_shell_program("tmux"));
    assert!(!is_forbidden_shell_program("xrdb"));
    assert!(rule.matches(
        "tmux",
        &["source-file".to_owned(), "/tmp/theme.conf".to_owned()]
    ));
    assert!(!rule.matches("tmux", &["kill-server".to_owned()]));
    assert!(!rule.matches("xrdb", &["source-file".to_owned()]));
}

#[test]
fn dbus_gating_rejects_undeclared_malformed_and_denylisted_destinations() {
    // [BLOCKER-1] Every dangerous bus name must be unconditionally denied.
    for bad_dest in [
        "org.freedesktop.systemd1",
        "org.freedesktop.secrets",
        "org.freedesktop.Flatpak",
        "org.gnome.Shell",
        "org.kde.KWin",
        "org.freedesktop.DBus",
        "org.kylver.Compositor",
        ":1.42",
    ] {
        assert!(
            is_forbidden_dbus_destination(bad_dest),
            "expected D-Bus destination `{bad_dest}` to be forbidden"
        );
        let manifest_src = format!(
            r#"
id = "kylver.dbusbad"
name = "DBus Bad"
kind = "sync"
[permissions]
dbus = [{{ destination = "{bad_dest}", path = "/org/example/Obj", interface = "org.example.Iface", method = "Reload" }}]
"#
        );
        assert!(
            SyncManifest::from_toml_str(&manifest_src, Path::new("manifest.toml")).is_err(),
            "manifest declaring forbidden D-Bus destination `{bad_dest}` must be rejected"
        );
    }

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

    // Different method, path, interface, or denylisted destination must fail.
    for bad_action in [
        ReloadAction::Dbus {
            destination: "org.example.Demo".to_owned(),
            path: "/org/example/Demo".to_owned(),
            interface: "org.example.Demo".to_owned(),
            method: "Quit".to_owned(),
            args: Vec::new(),
        },
        ReloadAction::Dbus {
            destination: "org.example.Other".to_owned(),
            path: "/org/example/Demo".to_owned(),
            interface: "org.example.Demo".to_owned(),
            method: "Reload".to_owned(),
            args: Vec::new(),
        },
        ReloadAction::Dbus {
            destination: "org.freedesktop.systemd1".to_owned(),
            path: "/org/freedesktop/systemd1".to_owned(),
            interface: "org.freedesktop.systemd1.Manager".to_owned(),
            method: "StartUnit".to_owned(),
            args: Vec::new(),
        },
    ] {
        let plan = SyncPlan {
            ops: Vec::new(),
            reload: vec![bad_action],
        };
        assert!(matches!(
            plan.validate_against(&manifest),
            Err(LuauError::InvalidOutput { .. })
        ));
    }
}

#[test]
fn settings_schema_depth_guard_key_whitespace_and_enum_label_validation() {
    // [EDGE-CASE-1] Deeply nested object_list exceeding MAX_SCHEMA_DEPTH is rejected.
    let mut nested = vec![SettingFieldSchema {
        key: "leaf".to_owned(),
        label: "Leaf".to_owned(),
        description: None,
        section: None,
        kind: SettingFieldKind::Bool,
    }];
    for i in 0..=MAX_SCHEMA_DEPTH {
        nested = vec![SettingFieldSchema {
            key: format!("level_{i}"),
            label: format!("Level {i}"),
            description: None,
            section: None,
            kind: SettingFieldKind::ObjectList {
                item_fields: nested,
            },
        }];
    }
    assert!(matches!(
        validate_settings_schema("test.deep", &nested),
        Err(LuauError::ManifestValidation { .. })
    ));

    // Leading/trailing whitespace or NUL in key rejected.
    for bad_key in [" leading", "trailing ", "has\0nul"] {
        let schema = vec![SettingFieldSchema {
            key: bad_key.to_owned(),
            label: "Bad".to_owned(),
            description: None,
            section: None,
            kind: SettingFieldKind::Bool,
        }];
        assert!(
            validate_settings_schema("test.key", &schema).is_err(),
            "key `{bad_key}` must be rejected"
        );
    }

    // Empty enum option label rejected.
    let empty_label_enum = vec![SettingFieldSchema {
        key: "mode".to_owned(),
        label: "Mode".to_owned(),
        description: None,
        section: None,
        kind: SettingFieldKind::Enum {
            options: vec![EnumOption {
                value: "fast".to_owned(),
                label: "   ".to_owned(),
                description: None,
            }],
        },
    }];
    assert!(validate_settings_schema("test.enum", &empty_label_enum).is_err());
}

#[test]
fn settings_resolution_merges_overrides_clamps_ranges_and_falls_back_cleanly() {
    let schema = vec![
        SettingFieldSchema {
            key: "enabled".to_owned(),
            label: "Enabled".to_owned(),
            description: None,
            section: None,
            kind: SettingFieldKind::Bool,
        },
        SettingFieldSchema {
            key: "font_size".to_owned(),
            label: "Font Size".to_owned(),
            description: None,
            section: None,
            kind: SettingFieldKind::Int {
                min: Some(8),
                max: Some(32),
                step: Some(1),
                unit: Some("pt".to_owned()),
            },
        },
        SettingFieldSchema {
            key: "opacity".to_owned(),
            label: "Opacity".to_owned(),
            description: None,
            section: None,
            kind: SettingFieldKind::Float {
                min: Some(0.1),
                max: Some(1.0),
                step: Some(0.05),
                unit: None,
            },
        },
        SettingFieldSchema {
            key: "style".to_owned(),
            label: "Style".to_owned(),
            description: None,
            section: None,
            kind: SettingFieldKind::Enum {
                options: vec![
                    EnumOption {
                        value: "semantic".to_owned(),
                        label: "Semantic".to_owned(),
                        description: None,
                    },
                    EnumOption {
                        value: "muted".to_owned(),
                        label: "Muted".to_owned(),
                        description: None,
                    },
                ],
            },
        },
        SettingFieldSchema {
            key: "tags".to_owned(),
            label: "Tags".to_owned(),
            description: None,
            section: None,
            kind: SettingFieldKind::StringList,
        },
        SettingFieldSchema {
            key: "rules".to_owned(),
            label: "Rules".to_owned(),
            description: None,
            section: None,
            kind: SettingFieldKind::ObjectList {
                item_fields: vec![
                    SettingFieldSchema {
                        key: "name".to_owned(),
                        label: "Name".to_owned(),
                        description: None,
                        section: None,
                        kind: SettingFieldKind::String {
                            placeholder: None,
                            secret: false,
                        },
                    },
                    SettingFieldSchema {
                        key: "weight".to_owned(),
                        label: "Weight".to_owned(),
                        description: None,
                        section: None,
                        kind: SettingFieldKind::Int {
                            min: Some(1),
                            max: Some(10),
                            step: Some(1),
                            unit: None,
                        },
                    },
                ],
            },
        },
    ];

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
    assert_eq!(resolved["enabled"], json!(true));
    assert_eq!(resolved["font_size"], json!(32));
    assert_eq!(resolved["opacity"], json!(0.1));
    assert_eq!(resolved["style"], json!("semantic"));
    assert_eq!(resolved["tags"], json!(["a", "b"]));
    assert_eq!(
        resolved["rules"],
        json!([{ "name": "primary", "weight": 10 }])
    );
    assert_eq!(resolved["extra_default"], json!("keep"));
    assert_eq!(resolved["custom_unschemed"], json!("passed-through"));
}

#[test]
fn kylver_color_and_template_helpers_enforce_clamps_aliases_and_dos_bounds() {
    let lua = Lua::new();
    lua.sandbox(true).expect("enable sandbox");
    register_sync_helpers(&lua).expect("register helpers");

    // Verify all kylver.color functions including [EDGE-CASE-3] f64 clamping before f32 cast.
    let color_ok: bool = lua
        .load(
            r##"
local c = kylver.color
assert(c.strip_hash("#5e9cff") == "5e9cff")
assert(c.strip_hash("5e9cff") == "5e9cff")

local rgb = c.rgb("#5e9cff")
assert(rgb.r == 94 and rgb.g == 156 and rgb.b == 255)

local rgbf = c.rgb_f("#ffffff")
assert(math.abs(rgbf.r - 1.0) < 1e-6 and math.abs(rgbf.g - 1.0) < 1e-6 and math.abs(rgbf.b - 1.0) < 1e-6)

assert(c.rgba_css("#5e9cff", 0.94) == "rgba(94, 156, 255, 0.94)")
assert(c.rgba_css("#5e9cff") == "rgba(94, 156, 255, 1)")
assert(c.argb_hex("#5e9cff", 0.94) == "#f05e9cff")
assert(c.argb_hex("#5e9cff") == "#ff5e9cff")
assert(c.argb_hex("#5e9cff", 1e300) == "#ff5e9cff")
assert(c.argb_hex("#5e9cff", -1e300) == "#005e9cff")
assert(c.with_alpha("#5e9cff", 0.5) == "#5e9cff80")
assert(c.with_alpha("#5e9cff", 1e300) == "#5e9cffff")
assert(c.with_alpha("#5e9cff", -1e300) == "#5e9cff00")
assert(c.blend("#000000", "#ffffff", 0.0) == "#000000")
assert(c.blend("#000000", "#ffffff", 1.0) == "#ffffff")
assert(c.blend("#000000", "#ffffff", 1e300) == "#ffffff")
assert(c.blend("#000000", "#ffffff", -1e300) == "#000000")

local lighter = c.lighten("#334455", 0.15)
local darker = c.darken("#334455", 0.15)
assert(c.luminance(lighter) > c.luminance("#334455"))
assert(c.luminance(darker) < c.luminance("#334455"))
assert(c.lighten("#334455", 1e300) == "#ffffff")
assert(c.darken("#334455", 1e300) == "#000000")

assert(math.abs(c.contrast_ratio("#000000", "#ffffff") - 21.0) < 1e-3)
assert(c.readable_on("#111318") == "#ffffff")
assert(c.readable_on("#f8fafc") == "#000000")
assert(c.readable_on("#111318", "#101010", "#eeeeee") == "#eeeeee")
return true
"##,
        )
        .eval()
        .expect("color helper assertions must pass");
    assert!(color_ok);

    // Helpers must be read-only.
    let mutate_err = lua
        .load("kylver.color.strip_hash = function() return '' end")
        .exec();
    assert!(mutate_err.is_err());

    // Verify kylver.template.render including `argb_hex` alias.
    let rendered: String = lua
        .load(
            r##"
local vars = {
    name = "Tokyo Night",
    enabled = true,
    size = 12,
    surface = { base = "#5e9cff" },
    ansi = { [0] = "#15161e", red = "#f7768e" },
}
local tmpl = table.concat({
    "name={{ name | lower }}/{{ name | upper }}",
    "plain={{ surface.base | strip_hash }}",
    "chain={{ surface.base | strip_hash | upper }}",
    "csv={{ surface.base | rgb_csv }}",
    "css={{ surface.base | rgba_css(0.92) }}",
    "argb={{ surface.base | hex_argb }}",
    "argb_alias={{ surface.base | argb_hex(0.5) }}",
    "c0={{ ansi.0 }}",
    "red={{ ansi.red }}",
    "flag={{ enabled }}:{{ size }}",
    "braces={a={b}}",
}, "\n")
return kylver.template.render(tmpl, vars)
"##,
        )
        .eval()
        .expect("template render must succeed");

    assert_eq!(
        rendered,
        [
            "name=tokyo night/TOKYO NIGHT",
            "plain=5e9cff",
            "chain=5E9CFF",
            "csv=94, 156, 255",
            "css=rgba(94, 156, 255, 0.92)",
            "argb=#ff5e9cff",
            "argb_alias=#805e9cff",
            "c0=#15161e",
            "red=#f7768e",
            "flag=true:12",
            "braces={a={b}}",
        ]
        .join("\n")
    );

    // Template error cases including empty parens on no-arg filters and [BLOCKER-3] DoS bounds.
    let too_many_filters = format!(
        "kylver.template.render(\"{{{{ a {} }}}}\", {{ a = \"x\" }})",
        "| lower ".repeat(MAX_TEMPLATE_FILTERS + 1)
    );
    let too_many_segments = format!(
        "kylver.template.render(\"{{{{ {} }}}}\", {{ a = {{}} }})",
        vec!["a"; MAX_TEMPLATE_PATH_SEGMENTS + 1].join(".")
    );
    let too_many_placeholders = format!(
        "kylver.template.render(string.rep(\"{{{{a}}}}\", {}), {{ a = \"x\" }})",
        MAX_TEMPLATE_PLACEHOLDERS + 1
    );
    let output_bomb =
        r#"kylver.template.render(string.rep("{{big}}", 200), { big = string.rep("A", 10000) })"#;
    let huge_template = format!(
        "kylver.template.render(string.rep(\"x\", {}), {{}})",
        MAX_TEMPLATE_BYTES + 1
    );

    let bad_templates = [
        r##"kylver.template.render("hello {{ missing.key }}", { a = 1 })"##,
        r##"kylver.template.render("{{ bg | nope }}", { bg = "#112233" })"##,
        r##"kylver.template.render("{{ bg | rgba_css(abc) }}", { bg = "#112233" })"##,
        r##"kylver.template.render("{{ bg | strip_hash() }}", { bg = "#112233" })"##,
        r##"kylver.template.render("{{ bg | lower() }}", { bg = "#112233" })"##,
        r##"kylver.template.render("unclosed {{ bg", { bg = "#112233" })"##,
        r##"kylver.template.render("nested {{ a {{ b }}", { a = "x", b = "y" })"##,
        r##"kylver.template.render("empty {{   }}", { a = "x" })"##,
        &too_many_filters,
        &too_many_segments,
        &too_many_placeholders,
        output_bomb,
        &huge_template,
    ];
    for script in bad_templates {
        assert!(
            lua.load(script).eval::<String>().is_err(),
            "expected template script `{script}` to fail"
        );
    }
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

    // Valid plan passes.
    let valid_plan = SyncPlan {
        ops: vec![
            SyncOp::Write {
                path: "$XDG_CONFIG_HOME//./demo/theme.conf".to_owned(),
                content: "ok".to_owned(),
                mode: Some(0o644),
            },
            SyncOp::Symlink {
                path: "$XDG_CONFIG_HOME/demo/current".to_owned(),
                target: "theme.conf".to_owned(),
            },
            SyncOp::GSettings {
                schema: "org.gnome.desktop.interface".to_owned(),
                key: "color-scheme".to_owned(),
                value: SyncScalar::String("prefer-dark".to_owned()),
            },
        ],
        reload: vec![
            ReloadAction::Signal {
                process: "demo".to_owned(),
                signal: SyncSignalKind::Usr1,
            },
            ReloadAction::Command {
                program: "xrdb".to_owned(),
                args: vec!["-merge".to_owned(), "/tmp/x".to_owned()],
            },
        ],
    };
    valid_plan
        .validate_against(&manifest)
        .expect("declared ops and reloads must pass");

    // [BLOCKER-2] Symlink lock-down: reject raw `/`, `..`, sibling app dirs, and sibling $HOME dotfiles.
    for (link_path, bad_target) in [
        ("$XDG_CONFIG_HOME/demo/current", "/etc/passwd"),
        (
            "$XDG_CONFIG_HOME/demo/current",
            "/home/tester/.config/demo/theme.conf",
        ),
        ("$XDG_CONFIG_HOME/demo/current", "../secret"),
        ("$XDG_CONFIG_HOME/demo/current", "$HOME/.ssh/id_rsa"),
        (
            "$XDG_CONFIG_HOME/demo/current",
            "$XDG_CONFIG_HOME/other-app/theme.conf",
        ),
        ("$HOME/.demo_link", ".other_undeclared_dotfile"),
    ] {
        let bad_symlink = SyncPlan {
            ops: vec![SyncOp::Symlink {
                path: link_path.to_owned(),
                target: bad_target.to_owned(),
            }],
            reload: Vec::new(),
        };
        assert!(
            matches!(
                bad_symlink.validate_against(&manifest),
                Err(LuauError::InvalidOutput { .. })
            ),
            "symlink `{link_path}` -> `{bad_target}` must be rejected"
        );
    }

    // [BUG-2] Restricted file modes on Write.
    for safe_mode in [0o600, 0o640, 0o644] {
        let p = SyncPlan {
            ops: vec![SyncOp::Write {
                path: "$XDG_CONFIG_HOME/demo/theme.conf".to_owned(),
                content: "ok".to_owned(),
                mode: Some(safe_mode),
            }],
            reload: Vec::new(),
        };
        p.validate_against(&manifest)
            .expect("safe config mode must pass");
    }
    for bad_mode in [0o755, 0o700, 0o666, 0o664, 0o444, 0o4755, 0o2644] {
        let p = SyncPlan {
            ops: vec![SyncOp::Write {
                path: "$XDG_CONFIG_HOME/demo/theme.conf".to_owned(),
                content: "nope".to_owned(),
                mode: Some(bad_mode),
            }],
            reload: Vec::new(),
        };
        assert!(
            matches!(
                p.validate_against(&manifest),
                Err(LuauError::InvalidOutput { .. })
            ),
            "mode `0o{bad_mode:o}` must be rejected"
        );
    }

    // [BUG-4] MergeIni injection guards.
    let bad_ini_cases = [
        (
            "Sec]ion",
            "key",
            SyncScalar::String("ok".to_owned()),
            "bracket in section",
        ),
        (
            "Settings\n[Evil]",
            "key",
            SyncScalar::String("ok".to_owned()),
            "newline in section",
        ),
        (
            "Settings",
            "bad=key",
            SyncScalar::String("ok".to_owned()),
            "equals in key",
        ),
        (
            "Settings",
            "key",
            SyncScalar::String("val\n[Evil]\nx=1".to_owned()),
            "newline in value",
        ),
        (
            "Settings",
            "key",
            SyncScalar::String("val\0nul".to_owned()),
            "NUL in value",
        ),
    ];
    for (sec, key, val, label) in bad_ini_cases {
        let mut sections = BTreeMap::new();
        let mut entries = BTreeMap::new();
        entries.insert(key.to_owned(), val);
        sections.insert(sec.to_owned(), entries);
        let p = SyncPlan {
            ops: vec![SyncOp::MergeIni {
                path: "$XDG_CONFIG_HOME/demo/settings.ini".to_owned(),
                sections,
                create_if_missing: true,
            }],
            reload: Vec::new(),
        };
        assert!(
            matches!(
                p.validate_against(&manifest),
                Err(LuauError::InvalidOutput { .. })
            ),
            "MergeIni case `{label}` must be rejected"
        );
    }

    // [BUG-4] ManagedBlock marker spoofing & NUL rejection.
    for bad_content in [
        "line1\n# END KYLVER SYNC other\nline2",
        "# begin kylver sync fake",
        "ok\0nul",
    ] {
        let p = SyncPlan {
            ops: vec![SyncOp::ManagedBlock {
                path: "$XDG_CONFIG_HOME/demo/app.conf".to_owned(),
                marker: "kylver.test".to_owned(),
                comment: "#".to_owned(),
                content: bad_content.to_owned(),
                create_if_missing: true,
                placement: ManagedBlockPlacement::Bottom,
            }],
            reload: Vec::new(),
        };
        assert!(
            matches!(
                p.validate_against(&manifest),
                Err(LuauError::InvalidOutput { .. })
            ),
            "ManagedBlock content `{bad_content}` must be rejected"
        );
    }

    // [BUG-4] GSettings key regex & NUL value rejection.
    for (bad_key, bad_val) in [
        ("-leading-dash", SyncScalar::String("ok".to_owned())),
        ("UpperCase", SyncScalar::String("ok".to_owned())),
        ("has_underscore", SyncScalar::String("ok".to_owned())),
        (
            "color-scheme",
            SyncScalar::String("prefer-dark\0".to_owned()),
        ),
    ] {
        let p = SyncPlan {
            ops: vec![SyncOp::GSettings {
                schema: "org.gnome.desktop.interface".to_owned(),
                key: bad_key.to_owned(),
                value: bad_val,
            }],
            reload: Vec::new(),
        };
        assert!(
            matches!(
                p.validate_against(&manifest),
                Err(LuauError::InvalidOutput { .. })
            ),
            "GSettings key `{bad_key}` must be rejected"
        );
    }

    // [BLOCKER-6] SyncCommandRule prefix enforcement.
    let bad_prefix_cmd = SyncPlan {
        ops: Vec::new(),
        reload: vec![ReloadAction::Command {
            program: "xrdb".to_owned(),
            args: vec!["-load".to_owned(), "/tmp/x".to_owned()],
        }],
    };
    assert!(matches!(
        bad_prefix_cmd.validate_against(&manifest),
        Err(LuauError::InvalidOutput { .. })
    ));

    // [BLOCKER-3] Plan resource limits enforced inside validate_against.
    let too_many_ops = SyncPlan {
        ops: (0..=MAX_SYNC_OPS)
            .map(|_| SyncOp::Remove {
                path: "$XDG_CONFIG_HOME/demo/theme.conf".to_owned(),
            })
            .collect(),
        reload: Vec::new(),
    };
    assert!(matches!(
        too_many_ops.validate_against(&manifest),
        Err(LuauError::InvalidOutput { .. })
    ));

    let too_many_reloads = SyncPlan {
        ops: Vec::new(),
        reload: (0..=MAX_RELOAD_ACTIONS)
            .map(|_| ReloadAction::Signal {
                process: "demo".to_owned(),
                signal: SyncSignalKind::Usr1,
            })
            .collect(),
    };
    assert!(matches!(
        too_many_reloads.validate_against(&manifest),
        Err(LuauError::InvalidOutput { .. })
    ));

    let oversized_write = SyncPlan {
        ops: vec![SyncOp::Write {
            path: "$XDG_CONFIG_HOME/demo/theme.conf".to_owned(),
            content: "x".repeat(MAX_CONTENT_BYTES + 1),
            mode: None,
        }],
        reload: Vec::new(),
    };
    assert!(matches!(
        oversized_write.validate_against(&manifest),
        Err(LuauError::InvalidOutput { .. })
    ));

    let mut huge_ini = BTreeMap::new();
    let mut entries = BTreeMap::new();
    for i in 0..=MAX_INI_ENTRIES {
        entries.insert(format!("k{i}"), SyncScalar::Int(i as i64));
    }
    huge_ini.insert("Settings".to_owned(), entries);
    let too_many_ini = SyncPlan {
        ops: vec![SyncOp::MergeIni {
            path: "$XDG_CONFIG_HOME/demo/settings.ini".to_owned(),
            sections: huge_ini,
            create_if_missing: true,
        }],
        reload: Vec::new(),
    };
    assert!(matches!(
        too_many_ini.validate_against(&manifest),
        Err(LuauError::InvalidOutput { .. })
    ));

    let mut too_many_args = vec!["-merge".to_owned()];
    too_many_args.extend((0..MAX_COMMAND_ARGS).map(|i| format!("arg{i}")));
    let cmd_too_many_args = SyncPlan {
        ops: Vec::new(),
        reload: vec![ReloadAction::Command {
            program: "xrdb".to_owned(),
            args: too_many_args,
        }],
    };
    assert!(matches!(
        cmd_too_many_args.validate_against(&manifest),
        Err(LuauError::InvalidOutput { .. })
    ));

    // [EDGE-CASE-9] Hand-constructed unvalidated manifest with bad signal/schema is still rejected
    // inside validate_against.
    let unvalidated_manifest = SyncManifest {
        id: "kylver.raw".to_owned(),
        name: "Raw".to_owned(),
        version: "0.1.0".to_owned(),
        kind: PluginKind::Sync,
        entry: "sync.luau".to_owned(),
        category: SyncCategory::Desktop,
        description: String::new(),
        default_mode: SyncDefaultMode::Auto,
        templates: Vec::new(),
        detect: Default::default(),
        permissions: SyncPermissions {
            writes: Vec::new(),
            reads: Vec::new(),
            gsettings_schemas: vec!["not-a-valid-schema".to_owned()],
            signals: vec![SyncSignalRule {
                process: "/bin/evil".to_owned(),
                signal: SyncSignalKind::Usr1,
            }],
            commands: Vec::new(),
            dbus: vec![SyncDbusRule {
                destination: "org.freedesktop.systemd1".to_owned(),
                path: "/org/freedesktop/systemd1".to_owned(),
                interface: "org.freedesktop.systemd1.Manager".to_owned(),
                method: "StartUnit".to_owned(),
            }],
        },
        defaults: Map::new(),
        settings_schema: Vec::new(),
    };
    assert!(
        SyncPlan {
            ops: vec![SyncOp::GSettings {
                schema: "not-a-valid-schema".to_owned(),
                key: "color-scheme".to_owned(),
                value: SyncScalar::String("prefer-dark".to_owned()),
            }],
            reload: Vec::new(),
        }
        .validate_against(&unvalidated_manifest)
        .is_err()
    );
    assert!(
        SyncPlan {
            ops: Vec::new(),
            reload: vec![ReloadAction::Signal {
                process: "/bin/evil".to_owned(),
                signal: SyncSignalKind::Usr1,
            }],
        }
        .validate_against(&unvalidated_manifest)
        .is_err()
    );
    assert!(
        SyncPlan {
            ops: Vec::new(),
            reload: vec![ReloadAction::Dbus {
                destination: "org.freedesktop.systemd1".to_owned(),
                path: "/org/freedesktop/systemd1".to_owned(),
                interface: "org.freedesktop.systemd1.Manager".to_owned(),
                method: "StartUnit".to_owned(),
                args: Vec::new(),
            }],
        }
        .validate_against(&unvalidated_manifest)
        .is_err()
    );
}

#[test]
fn vm_memory_limit_billion_laughs_dag_sparse_arrays_and_frozen_ctx() {
    let tmp = TempDir::new().expect("tempdir");

    // 1. [BLOCKER-3] VM memory bomb (16 MiB cap) aborts cleanly.
    let oom_dir = tmp.path().join("oom");
    write_plugin(
        &oom_dir,
        r#"
id = "test.oom"
name = "OOM"
kind = "sync"
"#,
        r#"
return {
    reduce = function(_ctx)
        local s = string.rep("A", 1024)
        for i = 1, 20 do
            s = s .. s
        end
        return { ops = {} }
    end
}
"#,
    );
    let oom_plugin = SyncPlugin::load_from_dir(&oom_dir, ManifestSource::User).expect("load oom");
    let oom_err = oom_plugin
        .reduce(&sample_ctx(ThemeTone::Default))
        .expect_err("memory bomb must abort");
    assert!(matches!(
        oom_err,
        LuauError::Runtime { .. } | LuauError::BudgetExceeded { .. }
    ));

    // 2. [BLOCKER-3] Billion-laughs shared table DAG in merge_json aborted by MAX_JSON_NODES.
    let dag_dir = tmp.path().join("dag");
    write_plugin(
        &dag_dir,
        r#"
id = "test.dag"
name = "DAG"
kind = "sync"
[permissions]
writes = ["$XDG_CONFIG_HOME/dag/settings.json"]
"#,
        r#"
return {
    reduce = function(_ctx)
        local node = { "a", "b" }
        for i = 1, 18 do
            node = { left = node, right = node }
        end
        return {
            ops = {
                { kind = "merge_json", path = "$XDG_CONFIG_HOME/dag/settings.json", patch = node }
            }
        }
    end
}
"#,
    );
    let dag_plugin = SyncPlugin::load_from_dir(&dag_dir, ManifestSource::User).expect("load dag");
    let dag_err = dag_plugin
        .reduce(&sample_ctx(ThemeTone::Default))
        .expect_err("billion-laughs DAG must abort");
    assert!(
        matches!(dag_err, LuauError::InvalidOutput { .. }),
        "expected InvalidOutput for node-budget violation, got {dag_err:?}"
    );

    // 3. [BUG-5 & BUG-7] Schema errors and sparse arrays return InvalidOutput (not Runtime).
    let sparse_dir = tmp.path().join("sparse");
    write_plugin(
        &sparse_dir,
        r#"
id = "test.sparse"
name = "Sparse"
kind = "sync"
[permissions]
writes = ["$XDG_CONFIG_HOME/sparse/a.conf"]
"#,
        r#"
return {
    reduce = function(_ctx)
        local ops = {}
        ops[1] = { kind = "remove", path = "$XDG_CONFIG_HOME/sparse/a.conf" }
        ops[3] = { kind = "remove", path = "$XDG_CONFIG_HOME/sparse/a.conf" }
        return { ops = ops }
    end
}
"#,
    );
    let sparse_plugin =
        SyncPlugin::load_from_dir(&sparse_dir, ManifestSource::User).expect("load sparse");
    assert!(matches!(
        sparse_plugin.reduce(&sample_ctx(ThemeTone::Default)),
        Err(LuauError::InvalidOutput { .. })
    ));

    let bad_kind_dir = tmp.path().join("badkind");
    write_plugin(
        &bad_kind_dir,
        r#"
id = "test.badkind"
name = "BadKind"
kind = "sync"
"#,
        r#"
return {
    reduce = function(_ctx)
        return { ops = { { kind = "exec_shell" } } }
    end
}
"#,
    );
    let bad_kind_plugin =
        SyncPlugin::load_from_dir(&bad_kind_dir, ManifestSource::User).expect("load badkind");
    assert!(matches!(
        bad_kind_plugin.reduce(&sample_ctx(ThemeTone::Default)),
        Err(LuauError::InvalidOutput { .. })
    ));

    // 4. [EDGE-CASE-7] ctx and nested subtables are recursively frozen read-only.
    let mutate_ctx_dir = tmp.path().join("mutate_ctx");
    write_plugin(
        &mutate_ctx_dir,
        r#"
id = "test.mutate"
name = "Mutate"
kind = "sync"
"#,
        r##"
return {
    reduce = function(ctx)
        ctx.theme.surface.base = "#000000"
        return { ops = {} }
    end
}
"##,
    );
    let mutate_plugin =
        SyncPlugin::load_from_dir(&mutate_ctx_dir, ManifestSource::User).expect("load mutate");
    assert!(matches!(
        mutate_plugin.reduce(&sample_ctx(ThemeTone::Default)),
        Err(LuauError::Runtime { .. })
    ));
}

#[test]
fn infinite_loop_in_reduce_aborts_with_budget_exceeded() {
    let tmp = TempDir::new().expect("tempdir");
    let dir = tmp.path().join("hang");
    write_plugin(
        &dir,
        r#"
id = "test.hang"
name = "Hang"
kind = "sync"
"#,
        r#"
local Sync = {}
function Sync.reduce(_ctx)
    while true do end
end
return Sync
"#,
    );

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
    let outside_secret = tmp.path().join("secret.txt");
    fs::write(&outside_secret, "top-secret").expect("write secret");

    // 1. [BUG-3] Symlinked entry script rejected.
    let sym_script_dir = tmp.path().join("sym_script");
    fs::create_dir_all(&sym_script_dir).expect("mkdir");
    fs::write(
        sym_script_dir.join("manifest.toml"),
        "id = \"test.sym1\"\nname = \"Sym1\"\nkind = \"sync\"\n",
    )
    .expect("write manifest");
    std::os::unix::fs::symlink(&outside_secret, sym_script_dir.join("sync.luau"))
        .expect("create symlink");
    assert!(matches!(
        SyncPlugin::load_from_dir(&sym_script_dir, ManifestSource::User),
        Err(LuauError::InvalidManifest { .. })
    ));

    // 2. [BUG-3] Symlinked template file rejected.
    let sym_tmpl_dir = tmp.path().join("sym_tmpl");
    fs::create_dir_all(sym_tmpl_dir.join("templates")).expect("mkdir");
    fs::write(
        sym_tmpl_dir.join("manifest.toml"),
        "id = \"test.sym2\"\nname = \"Sym2\"\nkind = \"sync\"\ntemplates = [\"templates/a.tmpl\"]\n",
    )
    .expect("write manifest");
    fs::write(
        sym_tmpl_dir.join("sync.luau"),
        "return { reduce = function() return { ops = {} } end }",
    )
    .expect("write script");
    std::os::unix::fs::symlink(&outside_secret, sym_tmpl_dir.join("templates/a.tmpl"))
        .expect("create symlink");
    assert!(matches!(
        SyncPlugin::load_from_dir(&sym_tmpl_dir, ManifestSource::User),
        Err(LuauError::InvalidManifest { .. })
    ));

    // 3. [BUG-3] Symlinked intermediate `templates/` directory escaping plugin dir rejected.
    let outside_dir = tmp.path().join("outside_templates");
    fs::create_dir_all(&outside_dir).expect("mkdir outside");
    fs::write(outside_dir.join("a.tmpl"), "leaked").expect("write outside tmpl");
    let sym_parent_dir = tmp.path().join("sym_parent");
    fs::create_dir_all(&sym_parent_dir).expect("mkdir");
    fs::write(
        sym_parent_dir.join("manifest.toml"),
        "id = \"test.sym3\"\nname = \"Sym3\"\nkind = \"sync\"\ntemplates = [\"templates/a.tmpl\"]\n",
    )
    .expect("write manifest");
    fs::write(
        sym_parent_dir.join("sync.luau"),
        "return { reduce = function() return { ops = {} } end }",
    )
    .expect("write script");
    std::os::unix::fs::symlink(&outside_dir, sym_parent_dir.join("templates"))
        .expect("create dir symlink");
    assert!(matches!(
        SyncPlugin::load_from_dir(&sym_parent_dir, ManifestSource::User),
        Err(LuauError::InvalidManifest { .. })
    ));

    // 4. [BUG-3] Oversized script (> MAX_SCRIPT_BYTES) rejected.
    let big_script_dir = tmp.path().join("big_script");
    write_plugin(
        &big_script_dir,
        "id = \"test.bigscript\"\nname = \"BigScript\"\nkind = \"sync\"\n",
        &format!("-- {}", "a".repeat(MAX_SCRIPT_BYTES + 1)),
    );
    assert!(matches!(
        SyncPlugin::load_from_dir(&big_script_dir, ManifestSource::User),
        Err(LuauError::InvalidManifest { .. })
    ));

    // 5. Oversized template (> MAX_TEMPLATE_BYTES) rejected.
    let big_dir = tmp.path().join("big");
    fs::create_dir_all(big_dir.join("templates")).expect("mkdir");
    fs::write(
        big_dir.join("manifest.toml"),
        r#"
id = "test.big"
name = "Big"
kind = "sync"
templates = ["templates/huge.tmpl"]
"#,
    )
    .expect("write manifest");
    fs::write(
        big_dir.join("sync.luau"),
        "return { reduce = function() return { ops = {} } end }",
    )
    .expect("write script");
    fs::write(
        big_dir.join("templates/huge.tmpl"),
        "a".repeat(MAX_TEMPLATE_BYTES + 1),
    )
    .expect("write huge template");
    assert!(matches!(
        SyncPlugin::load_from_dir(&big_dir, ManifestSource::User),
        Err(LuauError::InvalidManifest { .. })
    ));

    // 6. Too many templates (> MAX_TEMPLATES_PER_PLUGIN) rejected.
    let many_dir = tmp.path().join("many");
    fs::create_dir_all(many_dir.join("templates")).expect("mkdir");
    let names: Vec<String> = (0..=MAX_TEMPLATES_PER_PLUGIN)
        .map(|i| format!("\"templates/t{i}.tmpl\""))
        .collect();
    fs::write(
        many_dir.join("manifest.toml"),
        format!(
            "id = \"test.many\"\nname = \"Many\"\nkind = \"sync\"\ntemplates = [{}]\n",
            names.join(", ")
        ),
    )
    .expect("write manifest");
    fs::write(
        many_dir.join("sync.luau"),
        "return { reduce = function() return { ops = {} } end }",
    )
    .expect("write script");
    assert!(matches!(
        SyncPlugin::load_from_dir(&many_dir, ManifestSource::User),
        Err(LuauError::InvalidManifest { .. })
    ));
}

#[test]
fn end_to_end_reduce_lowers_and_normalizes_all_sync_ops_and_reload_actions() {
    let tmp = TempDir::new().expect("tempdir");
    let dir = tmp.path().join("kylver.kitchensink");
    fs::create_dir_all(dir.join("templates")).expect("mkdir");

    fs::write(
        dir.join("manifest.toml"),
        r#"
id = "kylver.kitchensink"
name = "Kitchen Sink"
version = "0.1.0"
kind = "sync"
category = "desktop"
default_mode = "opt-in"
templates = ["templates/theme.tmpl"]

[permissions]
writes = [
    "$XDG_CONFIG_HOME/demo/theme.conf",
    "$XDG_CONFIG_HOME/demo/app.conf",
    "$XDG_CONFIG_HOME/demo/settings.json",
    "$XDG_CONFIG_HOME/demo/config.toml",
    "$XDG_CONFIG_HOME/demo/settings.ini",
    "$XDG_CONFIG_HOME/demo/current.conf",
    "$XDG_CONFIG_HOME/demo/legacy.conf",
]
reads = [
    "$XDG_CONFIG_HOME/kitty/kitty.conf",
]
gsettings_schemas = ["org.gnome.desktop.interface"]
signals = [{ process = "demo-app", signal = "USR2" }]
commands = [{ program = "xrdb", args_prefix = ["-merge"] }]
dbus = [
    { destination = "org.example.Demo", path = "/org/example/Demo", interface = "org.example.Demo", method = "Reload" }
]

[defaults]
opacity = 0.90
style = "semantic"

[[settings_schema]]
key = "opacity"
label = "Opacity"
type = "float"
min = 0.2
max = 1.0

[[settings_schema]]
key = "style"
label = "Style"
type = "enum"
options = [
    { value = "semantic", label = "Semantic" },
    { value = "muted", label = "Muted" },
]
"#,
    )
    .expect("write manifest");

    fs::write(
        dir.join("templates/theme.tmpl"),
        "tone={{ tone }}\nbg={{ bg | strip_hash }}\nansi0={{ ansi.0 }}\nansi_red={{ ansi.red }}\nraw_bg={{ raw_bg }}\nopacity={{ opacity }}\n",
    )
    .expect("write template");

    fs::write(
        dir.join("sync.luau"),
        r##"
--!strict
local Sync = {}

function Sync.reduce(ctx)
    local t = ctx.theme
    local rendered = kylver.template.render(ctx.templates["templates/theme.tmpl"], {
        tone = t.tone,
        bg = t.surface.base,
        ansi = t.ansi,
        raw_bg = t.raw.surface.base,
        opacity = ctx.settings.opacity,
    })

    return {
        ops = {
            {
                kind = "write",
                -- Redundant slashes must be normalized into canonical path in returned SyncPlan.
                path = "$XDG_CONFIG_HOME//./demo/./theme.conf",
                content = rendered,
                mode = 420, -- 0o644
            },
            {
                kind = "managed_block",
                path = "$XDG_CONFIG_HOME/demo/app.conf",
                marker = "kylver.kitchensink",
                comment = "/*",
                create_if_missing = true,
                placement = "top",
                content = "@import url('kylver-colors.css');",
            },
            {
                kind = "merge_json",
                path = "$XDG_CONFIG_HOME/demo/settings.json",
                patch = {
                    theme = {
                        name = t.slug,
                        accent = t.surface.accent,
                        list = { "one", "two" },
                    },
                    cursor_size = ctx.input.cursor_size,
                    scheme = ctx.appearance.color_scheme,
                },
            },
            {
                kind = "merge_toml",
                path = "$XDG_CONFIG_HOME/demo/config.toml",
                create_if_missing = false,
                append_arrays = { "general.import" },
                patch = {
                    general = {
                        import = { "kylver-theme.toml" },
                    },
                    colors = {
                        primary = t.surface.base,
                        readable = kylver.color.readable_on(t.surface.accent),
                    },
                },
            },
            {
                kind = "merge_ini",
                path = "$XDG_CONFIG_HOME/demo/settings.ini",
                create_if_missing = true,
                sections = {
                    Settings = {
                        ["gtk-application-prefer-dark-theme"] = not t.is_light,
                        ["gtk-cursor-theme-name"] = ctx.input.cursor_theme,
                        ["gtk-cursor-theme-size"] = ctx.input.cursor_size,
                    },
                },
            },
            {
                kind = "symlink",
                path = "$XDG_CONFIG_HOME/demo/current.conf",
                target = "theme.conf",
            },
            {
                kind = "remove",
                path = "$XDG_CONFIG_HOME/demo/legacy.conf",
            },
            {
                kind = "gsettings",
                schema = "org.gnome.desktop.interface",
                key = "color-scheme",
                value = ctx.appearance.color_scheme,
            },
        },
        reload = {
            { kind = "signal", process = "demo-app", signal = "USR2" },
            { kind = "command", program = "xrdb", args = { "-merge", ctx.paths.home .. "/.Xresources" } },
            {
                kind = "dbus",
                destination = "org.example.Demo",
                path = "/org/example/Demo",
                interface = "org.example.Demo",
                method = "Reload",
                args = { t.slug, 1 },
            },
        },
    }
end

return Sync
"##,
    )
    .expect("write script");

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

    match &plan.ops[0] {
        SyncOp::Write {
            path,
            content,
            mode,
        } => {
            // [EDGE-CASE-2] Normalized logical path stored in returned plan.
            assert_eq!(path, "$XDG_CONFIG_HOME/demo/theme.conf");
            assert_eq!(*mode, Some(0o644));
            assert!(content.contains("tone=darker\n"));
            assert!(content.contains("opacity=1\n"));
            assert!(content.contains(&format!("raw_bg={}\n", ctx.raw.surface.base.to_hex_rgb())));
            assert!(content.contains(&format!(
                "bg={}\n",
                ctx.theme.surface.base.to_hex_rgb().trim_start_matches('#')
            )));
        }
        other => panic!("expected Write, got {other:?}"),
    }

    assert!(matches!(
        &plan.ops[1],
        SyncOp::ManagedBlock {
            marker,
            comment,
            create_if_missing: true,
            placement: ManagedBlockPlacement::Top,
            ..
        } if marker == "kylver.kitchensink" && comment == "/*"
    ));

    match &plan.ops[2] {
        SyncOp::MergeJson {
            patch,
            create_if_missing,
            ..
        } => {
            assert!(!create_if_missing);
            assert_eq!(patch["cursor_size"], json!(24));
            assert_eq!(patch["scheme"], json!("prefer-dark"));
            assert_eq!(patch["theme"]["name"], json!("tokyo-night"));
            assert_eq!(patch["theme"]["list"], json!(["one", "two"]));
        }
        other => panic!("expected MergeJson, got {other:?}"),
    }

    match &plan.ops[3] {
        SyncOp::MergeToml {
            append_arrays,
            patch,
            ..
        } => {
            assert_eq!(append_arrays, &vec!["general.import".to_owned()]);
            assert_eq!(patch["general"]["import"], json!(["kylver-theme.toml"]));
        }
        other => panic!("expected MergeToml, got {other:?}"),
    }

    match &plan.ops[4] {
        SyncOp::MergeIni {
            sections,
            create_if_missing,
            ..
        } => {
            assert!(*create_if_missing);
            let settings = &sections["Settings"];
            assert_eq!(
                settings["gtk-application-prefer-dark-theme"],
                SyncScalar::Bool(true)
            );
            assert_eq!(
                settings["gtk-cursor-theme-name"],
                SyncScalar::String("Bibata-Modern-Ice".to_owned())
            );
            assert_eq!(settings["gtk-cursor-theme-size"], SyncScalar::Int(24));
        }
        other => panic!("expected MergeIni, got {other:?}"),
    }

    assert_eq!(
        plan.ops[5],
        SyncOp::Symlink {
            path: "$XDG_CONFIG_HOME/demo/current.conf".to_owned(),
            target: "theme.conf".to_owned(),
        }
    );
    assert_eq!(
        plan.ops[6],
        SyncOp::Remove {
            path: "$XDG_CONFIG_HOME/demo/legacy.conf".to_owned(),
        }
    );
    assert_eq!(
        plan.ops[7],
        SyncOp::GSettings {
            schema: "org.gnome.desktop.interface".to_owned(),
            key: "color-scheme".to_owned(),
            value: SyncScalar::String("prefer-dark".to_owned()),
        }
    );

    assert_eq!(
        plan.reload[0],
        ReloadAction::Signal {
            process: "demo-app".to_owned(),
            signal: SyncSignalKind::Usr2,
        }
    );
    assert_eq!(
        plan.reload[1],
        ReloadAction::Command {
            program: "xrdb".to_owned(),
            args: vec!["-merge".to_owned(), "/home/tester/.Xresources".to_owned()],
        }
    );
    assert_eq!(
        plan.reload[2],
        ReloadAction::Dbus {
            destination: "org.example.Demo".to_owned(),
            path: "/org/example/Demo".to_owned(),
            interface: "org.example.Demo".to_owned(),
            method: "Reload".to_owned(),
            args: vec![json!("tokyo-night"), json!(1)],
        }
    );
}

#[test]
fn discover_sync_plugins_applies_layered_precedence_and_isolates_errors() {
    let tmp = TempDir::new().expect("tempdir");
    let sys_dir = tmp.path().join("sys");
    let user_dir = tmp.path().join("user");

    let sys_a = sys_dir.join("kylver.alpha");
    write_plugin(
        &sys_a,
        r#"
id = "kylver.alpha"
name = "Bundled Alpha"
kind = "sync"
[permissions]
writes = ["$XDG_CONFIG_HOME/alpha/theme.conf"]
"#,
        r#"
return {
    reduce = function(_ctx)
        return { ops = { { kind = "write", path = "$XDG_CONFIG_HOME/alpha/theme.conf", content = "bundled" } } }
    end
}
"#,
    );

    let sys_b = sys_dir.join("kylver.beta");
    write_plugin(
        &sys_b,
        r#"
id = "kylver.beta"
name = "Bundled Beta"
kind = "sync"
"#,
        "return { reduce = function() return { ops = {} } end }",
    );

    let user_a = user_dir.join("alpha-override");
    write_plugin(
        &user_a,
        r#"
id = "kylver.alpha"
name = "User Alpha"
kind = "sync"
[permissions]
writes = ["$XDG_CONFIG_HOME/alpha/theme.conf"]
"#,
        r#"
return {
    reduce = function(_ctx)
        return { ops = { { kind = "write", path = "$XDG_CONFIG_HOME/alpha/theme.conf", content = "user-override" } } }
    end
}
"#,
    );

    let user_broken = user_dir.join("broken");
    fs::create_dir_all(&user_broken).expect("mkdir broken");
    fs::write(
        user_broken.join("manifest.toml"),
        r#"
id = "kylver.broken"
name = "Broken"
kind = "sync"
[permissions]
writes = ["$HOME/.ssh/authorized_keys"]
"#,
    )
    .expect("write broken manifest");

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
    write_plugin(
        &bad_placement_dir,
        r#"
id = "test.badplace"
name = "BadPlace"
kind = "sync"
[permissions]
writes = ["$XDG_CONFIG_HOME/demo/gtk.css"]
"#,
        r#"
return {
    reduce = function(_ctx)
        return {
            ops = {
                {
                    kind = "managed_block",
                    path = "$XDG_CONFIG_HOME/demo/gtk.css",
                    marker = "test",
                    comment = "/*",
                    placement = "middle",
                    content = "@import url('a.css');",
                }
            }
        }
    end
}
"#,
    );
    let plugin = SyncPlugin::load_from_dir(&bad_placement_dir, ManifestSource::User).expect("load");
    assert!(matches!(
        plugin.reduce(&sample_ctx(ThemeTone::Default)),
        Err(LuauError::InvalidOutput { .. })
    ));

    // 2. MergeToml.append_arrays validation (valid, empty, NUL, newline, trailing dot, > MAX_APPEND_ARRAYS).
    let manifest = SyncManifest::from_toml_str(
        r#"
id = "kylver.tomltest"
name = "Toml Test"
kind = "sync"
[permissions]
writes = ["$XDG_CONFIG_HOME/alacritty/alacritty.toml"]
"#,
        Path::new("manifest.toml"),
    )
    .expect("valid manifest");

    let valid_toml = SyncPlan {
        ops: vec![SyncOp::MergeToml {
            path: "$XDG_CONFIG_HOME/alacritty/alacritty.toml".to_owned(),
            patch: Map::new(),
            create_if_missing: false,
            append_arrays: vec!["general.import".to_owned()],
        }],
        reload: Vec::new(),
    };
    valid_toml
        .validate_against(&manifest)
        .expect("valid append_arrays must pass");

    for bad_entry in [
        "",
        "   ",
        "general..import",
        ".import",
        "general.",
        "a\nb",
        "a\0b",
    ] {
        let p = SyncPlan {
            ops: vec![SyncOp::MergeToml {
                path: "$XDG_CONFIG_HOME/alacritty/alacritty.toml".to_owned(),
                patch: Map::new(),
                create_if_missing: false,
                append_arrays: vec![bad_entry.to_owned()],
            }],
            reload: Vec::new(),
        };
        assert!(
            matches!(
                p.validate_against(&manifest),
                Err(LuauError::InvalidOutput { .. })
            ),
            "append_arrays entry `{bad_entry}` must be rejected"
        );
    }

    let too_many = SyncPlan {
        ops: vec![SyncOp::MergeToml {
            path: "$XDG_CONFIG_HOME/alacritty/alacritty.toml".to_owned(),
            patch: Map::new(),
            create_if_missing: false,
            append_arrays: (0..=MAX_APPEND_ARRAYS).map(|i| format!("a.k{i}")).collect(),
        }],
        reload: Vec::new(),
    };
    assert!(matches!(
        too_many.validate_against(&manifest),
        Err(LuauError::InvalidOutput { .. })
    ));
}

#[test]
fn reduce_enforces_manifest_permissions_on_luau_output() {
    let tmp = TempDir::new().expect("tempdir");
    let dir = tmp.path().join("rogue");
    write_plugin(
        &dir,
        r#"
id = "test.rogue"
name = "Rogue"
kind = "sync"
[permissions]
writes = ["$XDG_CONFIG_HOME/rogue/allowed.conf"]
"#,
        r#"
return {
    reduce = function(_ctx)
        return {
            ops = {
                { kind = "write", path = "$XDG_CONFIG_HOME/rogue/sneaky.conf", content = "boom" }
            }
        }
    end
}
"#,
    );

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
