// SPDX-License-Identifier: MIT

use super::*;

fn lua_with_ui() -> mlua::Lua {
    let lua = mlua::Lua::new();
    let ui = register_ui_module(&lua).expect("register ui");
    lua.globals().set("ui", ui).expect("set ui");

    lua
}

#[test]
fn view_node_lowering_rejects_invalid_slider_and_canvas_payloads() {
    let lua = lua_with_ui();
    let bad_slider: mlua::Value = lua
        .load("return ui.slider({ min = 10, max = 5, value = 7 })")
        .eval()
        .expect("eval bad slider");
    assert!(matches!(
        ViewNode::from_lua_value(&lua, bad_slider),
        Err(LuauError::ViewNodeLowering { .. })
    ));

    let bad_pixels: mlua::Value = lua
            .load("return ui.canvas({ width = 4, height = 4, ops = { ui.draw.pixels({ width = 2, height = 2, rgba = 'short' }) } })")
            .eval()
            .expect("eval bad pixels");
    assert!(matches!(
        ViewNode::from_lua_value(&lua, bad_pixels),
        Err(LuauError::ViewNodeLowering { .. })
    ));
}

#[test]
fn cyclic_deep_and_dag_view_node_tables_fail_cleanly_without_crash() {
    let lua = lua_with_ui();
    // Cyclic table: t.children = { t }
    let cyclic: mlua::Value = lua
        .load(
            r#"
local t = ui.box({})
t.children = { t }
return t
"#,
        )
        .eval()
        .expect("eval cyclic");
    let err = ViewNode::from_lua_value(&lua, cyclic).expect_err("cyclic table must fail");
    assert!(
        matches!(&err, LuauError::ViewNodeLowering { message, .. } if message.contains("depth")),
        "expected depth lowering error, got {err:?}"
    );

    // Over-deep linear chain (> MAX_VIEW_NODE_DEPTH)
    let deep: mlua::Value = lua
        .load(format!(
            r#"
local node = ui.text("leaf")
for _ = 1, {} do
    node = ui.box({{}}, {{ node }})
end
return node
"#,
            MAX_VIEW_NODE_DEPTH + 2
        ))
        .eval()
        .expect("eval deep");
    let err = ViewNode::from_lua_value(&lua, deep).expect_err("over-deep tree must fail");
    assert!(
        matches!(&err, LuauError::ViewNodeLowering { message, .. } if message.contains("depth")),
        "expected depth lowering error, got {err:?}"
    );

    // Exponential DAG bomb: depth 18 (< 64) but 2^18 - 1 > MAX_VIEW_NODES
    let dag: mlua::Value = lua
        .load(
            r#"
local node = ui.text("leaf")
for _ = 1, 18 do
    node = ui.row({}, { node, node })
end
return node
"#,
        )
        .eval()
        .expect("eval dag");
    let err = ViewNode::from_lua_value(&lua, dag).expect_err("DAG bomb must fail");
    assert!(
        matches!(&err, LuauError::ViewNodeLowering { message, .. } if message.contains("node count")),
        "expected node count lowering error, got {err:?}"
    );

    assert_cyclic_extension_isolated();
}

fn assert_cyclic_extension_isolated() {
    // Inside ExtensionManager::render_bar, a cyclic table is isolated into an error badge.
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("cyclic_ext");
    write_ext(
        &ext_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.cyclic"
name = "Cyclic"
version = "0.1.0"
kinds = ["bar"]
"#,
            init_luau: r#"
local M = {}
function M.render_bar()
    local t = ui.box({})
    t.children = { t }
    return t
end
return M
"#,
        },
    );
    let mut mgr = load_extension(Arc::new(NoopHostBridge), &ext_dir, ManifestSource::User);
    let badge = mgr
        .render_bar("kylver.cyclic", &MonitorCtx::default())
        .expect("isolated error badge");

    assert_error_badge(badge);
    assert!(matches!(
        mgr.extension_status("kylver.cyclic"),
        Some(ExtensionStatus::Error { .. })
    ));
}
