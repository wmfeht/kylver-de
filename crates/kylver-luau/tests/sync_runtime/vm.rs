// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn memory_limit(tmp: &TempDir) {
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
}

pub(super) fn shared_table_dag(tmp: &TempDir) {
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
}

pub(super) fn invalid_output(tmp: &TempDir) {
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
}

pub(super) fn frozen_context(tmp: &TempDir) {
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

pub(super) fn write_infinite_loop(dir: &Path) {
    write_plugin(
        dir,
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
}

pub(super) fn write_bad_placement(bad_placement_dir: &Path) {
    write_plugin(
        bad_placement_dir,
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
}

pub(super) fn write_undeclared_path(dir: &Path) {
    write_plugin(
        dir,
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
}
