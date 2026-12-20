// SPDX-License-Identifier: MIT

//! Sibling bar widgets for the Luau fault-isolation test.

use std::fs;
use std::path::Path;

use tempfile::TempDir;

pub(super) fn mixed_extensions() -> TempDir {
    let tmp = TempDir::new().expect("tempdir");
    write_widget(tmp.path(), "good", HEALTHY_MANIFEST, HEALTHY_SCRIPT);
    write_widget(tmp.path(), "hostile", HOSTILE_MANIFEST, HOSTILE_SCRIPT);
    write_widget(tmp.path(), "thrower", THROWER_MANIFEST, THROWER_SCRIPT);
    tmp
}

fn write_widget(root: &Path, name: &str, manifest: &str, script: &str) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap_or_else(|err| panic!("mkdir {name}: {err:?}"));
    fs::write(dir.join("manifest.toml"), manifest)
        .unwrap_or_else(|err| panic!("write {name} manifest: {err:?}"));
    fs::write(dir.join("init.luau"), script)
        .unwrap_or_else(|err| panic!("write {name} script: {err:?}"));
}

const HEALTHY_MANIFEST: &str = r#"
id = "test.healthy"
name = "Healthy"
version = "0.1.0"
kinds = ["bar"]
[defaults]
section = "right"
priority = 10
"#;

const HEALTHY_SCRIPT: &str = r#"
local M = {}
function M.render_bar()
    return ui.text("HEALTHY_WIDGET_OK")
end
return M
"#;

const HOSTILE_MANIFEST: &str = r#"
id = "test.hostile"
name = "Hostile"
version = "0.1.0"
kinds = ["bar", "panel"]
[defaults]
section = "right"
priority = 20
"#;

const HOSTILE_SCRIPT: &str = r#"
local M = {}
function M.render_bar()
    local nan = 0 / 0
    local inf = 1 / 0
    return ui.row({
        gap = nan,
        padding = { top = nan, right = inf, bottom = -inf, left = -5 },
        margin = { top = nan, right = inf, bottom = nan, left = -inf },
        opacity = nan,
        translate_x = nan,
        translate_y = inf,
        on_press = "crash_me",
    }, {
        ui.text("HOSTILE", { font_size = nan }),
    })
end
function M.on_action()
    error("intentional widget runtime crash")
end
return M
"#;

const THROWER_MANIFEST: &str = r#"
id = "test.thrower"
name = "Thrower"
version = "0.1.0"
kinds = ["bar"]
[defaults]
section = "right"
priority = 30
"#;

const THROWER_SCRIPT: &str = r#"
local M = {}
function M.render_bar()
    error("render_bar exploded")
end
return M
"#;
