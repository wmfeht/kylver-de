// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn modal_args_distinguish_arrays_objects_and_raw_json() {
    let lua = Lua::new();
    for (expression, expected) in [
        ("{}", Some("{}")),
        ("{[2] = false, [1] = {x = 3}}", Some(r#"[{"x":3},false]"#)),
        (r#"'  { "x": 3 }  '"#, Some(r#"{ "x": 3 }"#)),
        ("'  '", None),
    ] {
        let value = lua.load(expression).eval().expect("evaluate args");
        let args = json_codec::modal_args("test", Some(value)).expect("encode args");
        assert_eq!(args.as_deref(), expected, "{expression}");
    }
}

#[test]
fn modal_args_reject_sparse_mixed_and_oversized_values() {
    let lua = Lua::new();
    for (expression, message) in [
        ("{[2] = true}", "object keys must be strings"),
        ("{1, x = 2}", "object keys must be strings"),
        ("'{bad}'", "is not valid JSON"),
        ("{string.rep('x', 16384)}", "exceeds byte budget"),
        (r#"{string.rep('"', 8192)}"#, "exceeds 16384 bytes"),
        ("{{{{{{{{{{}}}}}}}}}}", "exceeds max nesting depth 8"),
    ] {
        let value = lua.load(expression).eval().expect("evaluate args");
        let err = json_codec::modal_args("test", Some(value)).expect_err("reject args");
        assert!(err.to_string().contains(message), "{expression}: {err}");
    }
}

const LAYOUT_SCRIPT: &str = r#"
local M = {}
function M.setup(kylver)
    kylver.bind("Mod+Space", function(_ctx)
        return { kylver.action.cycle_keyboard_layout() }
    end)
    kylver.bind("Mod+Shift+Space", function(_ctx)
        return { kylver.action.cycle_keyboard_layout(-1) }
    end)
    kylver.bind("Mod+Ctrl+1", function(_ctx)
        return { kylver.action.set_keyboard_layout(2) }
    end)
    kylver.bind("Mod+Ctrl+2", function(_ctx)
        return { kylver.action.set_keyboard_layout(-1) }
    end)
    kylver.bind("Mod+Ctrl+3", function(_ctx)
        return { kylver.action.cycle_keyboard_layout(1.5) }
    end)
    kylver.bind("Mod+Ctrl+4", function(_ctx)
        return { kylver.action.cycle_keyboard_layout(0 / 0) }
    end)
    kylver.bind("Mod+Ctrl+5", function(_ctx)
        return { kylver.action.cycle_keyboard_layout(math.huge) }
    end)
    kylver.bind("Mod+Ctrl+6", function(_ctx)
        return { kylver.action.cycle_keyboard_layout(-math.huge) }
    end)
    kylver.bind("Mod+Ctrl+7", function(_ctx)
        return { kylver.action.cycle_keyboard_layout(2 ^ 31) }
    end)
    kylver.bind("Mod+Ctrl+8", function(_ctx)
        return { kylver.action.set_keyboard_layout(2 ^ 32) }
    end)
    kylver.bind("Mod+Ctrl+9", function(_ctx)
        return { kylver.action.set_keyboard_layout(0 / 0) }
    end)
    kylver.bind("Mod+Ctrl+0", function(_ctx)
        return { kylver.action.set_keyboard_layout(math.huge) }
    end)
end
return M
"#;

#[test]
fn keyboard_layout_workflow_actions_parse_and_validate_arguments() {
    let ctx = test_ctx();
    let tmp = tempfile::tempdir().expect("tempdir");
    write_init_plugin(
        tmp.path(),
        r#"
id = "test.keyboard_layouts"
name = "Keyboard Layouts"
version = "0.1.0"
kind = "workflow"
entry = "init.luau"
capabilities = ["window.manage"]
"#,
        LAYOUT_SCRIPT,
    );

    let plugin = LuauWorkflowPlugin::load_dir(tmp.path()).expect("load keyboard layout plugin");
    let next_chord = KeyChord::parse("Mod+Space").expect("parse Mod+Space");
    let prev_chord = KeyChord::parse("Mod+Shift+Space").expect("parse Mod+Shift+Space");
    let set_chord = KeyChord::parse("Mod+Ctrl+1").expect("parse Mod+Ctrl+1");

    assert_eq!(
        plugin.trigger(&next_chord, &ctx).expect("trigger next"),
        Some(vec![Action::CycleKeyboardLayout { delta: 1 }])
    );
    assert_eq!(
        plugin.trigger(&prev_chord, &ctx).expect("trigger prev"),
        Some(vec![Action::CycleKeyboardLayout { delta: -1 }])
    );
    assert_eq!(
        plugin.trigger(&set_chord, &ctx).expect("trigger set"),
        Some(vec![Action::SetKeyboardLayoutIndex(2)])
    );

    for (chord_str, reason) in [
        ("Mod+Ctrl+2", "negative layout index"),
        ("Mod+Ctrl+3", "fractional delta"),
        ("Mod+Ctrl+4", "NaN (0/0) delta"),
        ("Mod+Ctrl+5", "+inf (math.huge) delta"),
        ("Mod+Ctrl+6", "-inf (-math.huge) delta"),
        ("Mod+Ctrl+7", "out-of-range i32 (2^31) delta"),
        ("Mod+Ctrl+8", "out-of-range u32 (2^32) index"),
        ("Mod+Ctrl+9", "NaN (0/0) index"),
        ("Mod+Ctrl+0", "+inf (math.huge) index"),
    ] {
        let chord = KeyChord::parse(chord_str).expect("parse invalid test chord");
        assert!(
            plugin.trigger(&chord, &ctx).is_err(),
            "{reason} must be rejected"
        );
    }
}

const RESTRICTED_SCRIPT: &str = r#"
local M = {}
function M.setup(kylver)
    kylver.bind("XF86AudioMute", function(_ctx)
        return { kylver.action.audio_toggle_mute() }
    end)
    kylver.bind("Mod+Shift+B", function(_ctx)
        return { kylver.action.toggle_bar() }
    end)
    kylver.bind("Mod+Shift+P", function(_ctx)
        return { kylver.action.open_power_menu() }
    end)
    kylver.bind("Mod+Ctrl+1", function(_ctx)
        return { kylver.action.audio_volume_step(150) }
    end)
    kylver.bind("Mod+Ctrl+2", function(_ctx)
        return { kylver.action.brightness_step(0 / 0) }
    end)
    kylver.bind("Mod+Ctrl+3", function(_ctx)
        return { kylver.action.kbd_brightness_step(1.5) }
    end)
    kylver.bind("Mod+Ctrl+4", function(_ctx)
        return { kylver.action.open_shell_modal("   ") }
    end)
    kylver.bind("Mod+Ctrl+5", function(_ctx)
        return { kylver.action.open_shell_modal("menu.confirm", { bad = 0 / 0 }) }
    end)
end
return M
"#;

#[test]
fn hardware_and_shell_actions_enforce_capabilities_and_validate_arguments() {
    let ctx = test_ctx();
    let tmp = tempfile::tempdir().expect("tempdir");
    write_init_plugin(
        tmp.path(),
        r#"
id = "test.restricted"
name = "Restricted"
version = "0.1.0"
kind = "workflow"
entry = "init.luau"
capabilities = ["window.manage"]
"#,
        RESTRICTED_SCRIPT,
    );

    let plugin = LuauWorkflowPlugin::load_dir(tmp.path()).expect("load restricted plugin");

    assert_capability_errors(&plugin, &ctx);

    for chord_str in [
        "Mod+Ctrl+1",
        "Mod+Ctrl+2",
        "Mod+Ctrl+3",
        "Mod+Ctrl+4",
        "Mod+Ctrl+5",
    ] {
        let chord = KeyChord::parse(chord_str).expect("parse invalid arg chord");
        assert!(
            plugin.trigger(&chord, &ctx).is_err(),
            "{chord_str} must reject invalid argument"
        );
    }
}

fn assert_capability_errors(plugin: &LuauWorkflowPlugin, ctx: &WorkflowContext) {
    let err_hw = plugin
        .trigger(&KeyChord::parse("XF86AudioMute").expect("parse"), ctx)
        .expect_err("hardware action must require hardware.control");
    assert!(matches!(
        err_hw,
        LuauError::CapabilityDenied {
            capability: "hardware.control",
            ..
        }
    ));

    let err_shell = plugin
        .trigger(&KeyChord::parse("Mod+Shift+B").expect("parse"), ctx)
        .expect_err("toggle_bar must require shell.control");
    assert!(matches!(
        err_shell,
        LuauError::CapabilityDenied {
            capability: "shell.control",
            ..
        }
    ));

    let err_session = plugin
        .trigger(&KeyChord::parse("Mod+Shift+P").expect("parse"), ctx)
        .expect_err("open_power_menu must require session.control");
    assert!(matches!(
        err_session,
        LuauError::CapabilityDenied {
            capability: "session.control",
            ..
        }
    ));
}

const MODAL_SCRIPT: &str = r#"
local M = {}
function M.setup(kylver)
    kylver.bind("Mod+Ctrl+1", function(_ctx)
        -- Shared-reference DAG of depth 7 (within depth limit 8) with 2^8 = 256 leaf tables
        -- and 6 entries per leaf = 1536+ nodes, exceeding MAX_MODAL_ARGS_NODES (1024).
        local t: any = { a = 1, b = 2, c = 3, d = 4, e = 5, f = 6 }
        for _ = 1, 7 do
            t = { l = t, r = t }
        end
        return { kylver.action.open_shell_modal("menu.confirm", t) }
    end)
    kylver.bind("Mod+Ctrl+2", function(_ctx)
        local wide: { [string]: number } = {}
        for i = 1, 2000 do
            wide["k" .. tostring(i)] = i
        end
        return { kylver.action.open_shell_modal("menu.confirm", wide) }
    end)
    kylver.bind("Mod+Ctrl+3", function(_ctx)
        return { kylver.action.open_shell_modal("menu.confirm", { big = 2 ^ 63, neg = -(2 ^ 63) }) }
    end)
end
return M
"#;

#[test]
fn modal_args_json_enforces_dag_node_budget_and_preserves_two_pow_63_float() {
    let ctx = test_ctx();
    let tmp = tempfile::tempdir().expect("tempdir");
    write_init_plugin(
        tmp.path(),
        r#"
id = "test.modal_args_bounds"
name = "Modal Args Bounds"
version = "0.1.0"
kind = "workflow"
entry = "init.luau"
capabilities = ["shell.control"]
"#,
        MODAL_SCRIPT,
    );

    let plugin = LuauWorkflowPlugin::load_dir(tmp.path()).expect("load modal args test plugin");

    let dag_err = plugin
        .trigger(&KeyChord::parse("Mod+Ctrl+1").expect("parse"), &ctx)
        .expect_err("shared-reference DAG exceeding node budget must fail fast");
    assert!(
        dag_err.to_string().contains("budget"),
        "unexpected DAG error: {dag_err}"
    );

    let wide_err = plugin
        .trigger(&KeyChord::parse("Mod+Ctrl+2").expect("parse"), &ctx)
        .expect_err("wide flat table exceeding node budget must fail fast");
    assert!(
        wide_err.to_string().contains("budget"),
        "unexpected wide table error: {wide_err}"
    );

    assert_integer_boundaries(&plugin, &ctx);
}

fn assert_integer_boundaries(plugin: &LuauWorkflowPlugin, ctx: &WorkflowContext) {
    let big_actions = plugin
        .trigger(&KeyChord::parse("Mod+Ctrl+3").expect("parse"), ctx)
        .expect("trigger 2^63 args")
        .expect("action list");
    let Some(Action::OpenShellModal {
        modal_id,
        args_json: Some(json_str),
    }) = big_actions.first()
    else {
        panic!("expected OpenShellModal with args_json, got {big_actions:?}");
    };
    assert_eq!(modal_id, "menu.confirm");
    let parsed: serde_json::Value =
        serde_json::from_str(json_str).expect("parse encoded modal args JSON");
    assert_eq!(
        parsed["big"].as_f64(),
        Some(9_223_372_036_854_775_808.0_f64),
        "2^63 must remain exact float 2^63, NOT saturate to i64::MAX (json={json_str})"
    );
    assert_ne!(
        parsed["big"].as_i64(),
        Some(i64::MAX),
        "2^63 must NOT saturate to i64::MAX"
    );
    assert_eq!(parsed["neg"].as_i64(), Some(i64::MIN));
}
