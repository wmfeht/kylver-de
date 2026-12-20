// SPDX-License-Identifier: MIT

use super::*;

const MANIFEST: &str = r#"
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
"#;

const SCRIPT: &str = r##"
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
"##;

pub(super) fn write_files(dir: &Path) {
    fs::create_dir_all(dir.join("templates")).expect("mkdir");

    fs::write(dir.join("manifest.toml"), MANIFEST).expect("write manifest");

    fs::write(
        dir.join("templates/theme.tmpl"),
        "tone={{ tone }}\nbg={{ bg | strip_hash }}\nansi0={{ ansi.0 }}\nansi_red={{ ansi.red }}\nraw_bg={{ raw_bg }}\nopacity={{ opacity }}\n",
    )
    .expect("write template");

    fs::write(dir.join("sync.luau"), SCRIPT).expect("write script");
}

pub(super) fn assert_writes(plan: &SyncPlan, ctx: &SyncContextInput) {
    match &plan.ops[0] {
        SyncOp::Write {
            path,
            content,
            mode,
        } => {
            // [EDGE-CASE-2] Normalized logical path stored in returned plan.
            assert_eq!(path, "$XDG_CONFIG_HOME/demo/theme.conf");
            assert_eq!(*mode, Some(0o644));
            assert_rendered_theme(content, ctx);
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
}

fn assert_rendered_theme(content: &str, ctx: &SyncContextInput) {
    assert!(content.contains("tone=darker\n"));
    assert!(content.contains("opacity=1\n"));
    assert!(content.contains(&format!("raw_bg={}\n", ctx.raw.surface.base.to_hex_rgb())));
    assert!(content.contains(&format!(
        "bg={}\n",
        ctx.theme.surface.base.to_hex_rgb().trim_start_matches('#')
    )));
}

pub(super) fn assert_merges(plan: &SyncPlan) {
    match &plan.ops[2] {
        SyncOp::MergeJson {
            patch,
            create_if_missing,
            ..
        } => {
            assert!(!create_if_missing);
            assert_eq!(patch["cursor_size"], json!(24));
            assert_eq!(patch["scheme"], json!("prefer-dark"));
            assert_json_theme(patch);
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
}

fn assert_json_theme(patch: &Map<String, serde_json::Value>) {
    assert_eq!(patch["theme"]["name"], json!("tokyo-night"));
    assert_eq!(patch["theme"]["list"], json!(["one", "two"]));
}

pub(super) fn assert_links_and_settings(plan: &SyncPlan) {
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
}

pub(super) fn assert_reload(plan: &SyncPlan) {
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
