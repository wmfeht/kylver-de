// SPDX-License-Identifier: MIT

use tempfile::TempDir;

use super::action_parser::read_finite_f32;
use super::*;

mod bundled;
mod minimize;
mod validation;

fn test_ctx() -> WorkflowContext {
    WorkflowContext {
        terminal: "foot".to_owned(),
        focused_id: None,
        window_count: 0,
        master_ratio: 0.55,
        focused_floating: false,
        active_layout: "kylver.master".to_owned(),
        overview_active: false,
    }
}

fn focused_ctx() -> WorkflowContext {
    WorkflowContext {
        focused_id: Some(WindowId(1)),
        window_count: 2,
        ..test_ctx()
    }
}

fn write_workflow_plugin(dir: &Path, id: &str, script: &str) {
    std::fs::create_dir_all(dir).expect("mkdir");
    std::fs::write(
        dir.join("manifest.toml"),
        format!(
            r#"
id = "{id}"
name = "{id}"
kind = "workflow"
entry = "keybinds.luau"
capabilities = ["window.manage", "window.resize", "process.spawn", "session.control"]
"#
        ),
    )
    .expect("write manifest");
    std::fs::write(dir.join("keybinds.luau"), script).expect("write script");
}

fn write_init_plugin(dir: &Path, manifest: &str, script: &str) {
    std::fs::write(dir.join("manifest.toml"), manifest).expect("write manifest");
    std::fs::write(dir.join("init.luau"), script).expect("write init.luau");
}

#[test]
fn read_finite_f32_rejects_non_finite_and_f32_overflow_values() {
    let lua = Lua::new();
    let tbl = lua.create_table().expect("create table");
    tbl.set("overflow_pos", 1e300_f64).expect("set");
    tbl.set("overflow_neg", -1e300_f64).expect("set");
    tbl.set("nan", f64::NAN).expect("set");
    tbl.set("inf", f64::INFINITY).expect("set");
    tbl.set("neg_inf", f64::NEG_INFINITY).expect("set");
    tbl.set("f32_max", f64::from(f32::MAX)).expect("set");
    tbl.set("f32_min", f64::from(-f32::MAX)).expect("set");
    tbl.set("normal", 64.5_f64).expect("set");

    for (key, fallback, expected) in [
        ("overflow_pos", 0.0, 0.0),
        ("overflow_neg", 0.0, 0.0),
        ("nan", 1.5, 1.5),
        ("inf", -2.0, -2.0),
        ("neg_inf", 3.0, 3.0),
        ("f32_max", 0.0, f32::MAX),
        ("f32_min", 0.0, -f32::MAX),
        ("normal", 0.0, 64.5),
    ] {
        assert_eq!(
            read_finite_f32(&tbl, key, fallback).expect("read"),
            expected,
            "{key}"
        );
    }
}

fn resize_script() -> String {
    format!(
        r#"
local M = {{}}
function M.setup(kylver)
    kylver.bind("Mod+1", function(_ctx)
        return {{
            kylver.action.resize_focused(1e300, -1e300),
            kylver.action.resize_master(1e300),
        }}
    end)
    kylver.bind("Mod+2", function(_ctx)
        return {{
            kylver.action.resize_focused(0/0, 1/0),
            kylver.action.resize_master(-1/0),
        }}
    end)
    kylver.bind("Mod+3", function(_ctx)
        return {{
            kylver.action.resize_focused({f32_max}, {f32_neg_max}),
            kylver.action.resize_master(0.125),
        }}
    end)
end
return M
"#,
        f32_max = f64::from(f32::MAX),
        f32_neg_max = f64::from(-f32::MAX),
    )
}

#[test]
fn workflow_resize_actions_reject_f32_overflow_and_non_finite_numbers() {
    let tmp = TempDir::new().expect("tempdir");
    let dir = tmp.path().join("resize_bounds");
    write_workflow_plugin(&dir, "test.resize_bounds", &resize_script());

    let plugin = LuauWorkflowPlugin::load_dir(&dir).expect("load plugin");
    let ctx = focused_ctx();

    assert_eq!(
        plugin
            .trigger(&KeyChord::parse("Mod+1").expect("parse"), &ctx)
            .expect("trigger Mod+1")
            .expect("bound"),
        vec![
            Action::ResizeFocused { dx: 0.0, dy: 0.0 },
            Action::ResizeMaster { delta: 0.0 },
        ]
    );
    assert_eq!(
        plugin
            .trigger(&KeyChord::parse("Mod+2").expect("parse"), &ctx)
            .expect("trigger Mod+2")
            .expect("bound"),
        vec![
            Action::ResizeFocused { dx: 0.0, dy: 0.0 },
            Action::ResizeMaster { delta: 0.0 },
        ]
    );
    assert_eq!(
        plugin
            .trigger(&KeyChord::parse("Mod+3").expect("parse"), &ctx)
            .expect("trigger Mod+3")
            .expect("bound"),
        vec![
            Action::ResizeFocused {
                dx: f32::MAX,
                dy: -f32::MAX,
            },
            Action::ResizeMaster { delta: 0.125 },
        ]
    );
}

const ALIAS_SCRIPT: &str = r#"
local M = {}
function M.setup(kylver)
    -- Primary bind followed by alias using different modifier alias/casing.
    kylver.bind("Mod+Page_Up", function(_ctx)
        return { kylver.action.toggle_launcher() }
    end)
    kylver.bind_if_unbound("super+page_up", function(_ctx)
        return { kylver.action.focus_workspace_delta(-1) }
    end)

    -- Fallback bind followed by primary bind: primary wins.
    kylver.bind_if_unbound("Mod+H", function(_ctx)
        return { kylver.action.focus_direction("left") }
    end)
    kylver.bind("mod+h", function(_ctx)
        return { kylver.action.close_focused() }
    end)

    -- Unclaimed fallback binds normally.
    kylver.bind_if_unbound("Mod+U", function(_ctx)
        return { kylver.action.focus_workspace_delta(-1) }
    end)
end
return M
"#;

#[test]
fn bind_if_unbound_respects_normalized_chords_and_yields_to_explicit_bind() {
    let tmp = TempDir::new().expect("tempdir");
    let dir = tmp.path().join("bind_if_unbound");
    write_workflow_plugin(&dir, "test.bind_if_unbound", ALIAS_SCRIPT);

    let plugin = LuauWorkflowPlugin::load_dir(&dir).expect("load plugin");
    let ctx = focused_ctx();

    assert_eq!(
        plugin
            .trigger(&KeyChord::parse("Mod+Page_Up").expect("parse"), &ctx)
            .expect("trigger")
            .expect("bound"),
        vec![Action::ToggleLauncher]
    );
    assert_eq!(
        plugin
            .trigger(&KeyChord::parse("Mod+H").expect("parse"), &ctx)
            .expect("trigger")
            .expect("bound"),
        vec![Action::CloseFocused]
    );
    assert_eq!(
        plugin
            .trigger(&KeyChord::parse("Mod+U").expect("parse"), &ctx)
            .expect("trigger")
            .expect("bound"),
        vec![Action::FocusWorkspaceDelta(-1)]
    );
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

    let roots = WorkflowRegistry::default_roots_with(
        &env,
        Some(Path::new("/env/workflows")),
        Some(Path::new("/cli/workflows")),
    );
    assert_eq!(
        roots,
        vec![
            PathBuf::from("/usr/share/kylver/workflows"),
            PathBuf::from("/opt/distro/share/kylver/workflows"),
            PathBuf::from("/opt/kylver/share/kylver/workflows"),
            PathBuf::from("/home/alice/.local/share/kylver/workflows"),
            PathBuf::from("/opt/workflows"),
            PathBuf::from("/work/kylver-de/workflows"),
            PathBuf::from("/env/workflows"),
            PathBuf::from("/cli/workflows"),
            PathBuf::from("/home/alice/.config/kylver/workflows"),
        ]
    );
}
