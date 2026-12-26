// SPDX-License-Identifier: MIT

use std::sync::{Arc, Barrier};
use std::thread;

use super::*;

const ISSUE_437_USER_TOML: &str = r#"[stash]
enable_freeze = false
freeze_grace_ms = 1200
never_suspend = ["example.player"]
never_freeze = ["example.editor"]
[overview]
cell_size = 190.0
max_ghost_cards = 0
[launcher]
backdrop_dim = 36
"#;

fn assert_contains_all(raw: &str, snippets: &[&str]) {
    for snippet in snippets {
        assert!(raw.contains(snippet), "missing `{snippet}` in:\n{raw}");
    }
}

fn assert_omits_all(raw: &str, snippets: &[&str]) {
    for snippet in snippets {
        assert!(!raw.contains(snippet), "unexpected `{snippet}` in:\n{raw}");
    }
}

fn assert_issue_437_policies_preserved(path: &Path) {
    let raw = fs::read_to_string(path).expect("read shell.toml");
    let doc: toml::Table = toml::from_str(&raw).expect("parse shell.toml");
    let stash = doc
        .get("stash")
        .and_then(toml::Value::as_table)
        .expect("[stash] preserved");
    let overview = doc
        .get("overview")
        .and_then(toml::Value::as_table)
        .expect("[overview] preserved");
    assert_eq!(
        (
            stash.get("enable_freeze").and_then(toml::Value::as_bool),
            stash
                .get("freeze_grace_ms")
                .and_then(toml::Value::as_integer),
            stash
                .get("never_suspend")
                .and_then(toml::Value::as_array)
                .map(|items| items
                    .iter()
                    .filter_map(toml::Value::as_str)
                    .collect::<Vec<_>>()),
            stash
                .get("never_freeze")
                .and_then(toml::Value::as_array)
                .map(|items| items
                    .iter()
                    .filter_map(toml::Value::as_str)
                    .collect::<Vec<_>>()),
            overview.get("cell_size").and_then(toml::Value::as_float),
            overview
                .get("max_ghost_cards")
                .and_then(toml::Value::as_integer),
        ),
        (
            Some(false),
            Some(1200),
            Some(vec!["example.player"]),
            Some(vec!["example.editor"]),
            Some(190.0),
            Some(0),
        )
    );
}

#[test]
fn save_atomic_preserves_stash_overview_and_unrelated_keys_for_issue_437() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("shell.toml");
    fs::write(&path, ISSUE_437_USER_TOML).expect("seed shell.toml");

    let mut cfg = ShellConfig::load_from_path(&path).expect("load shell.toml");
    assert_eq!(cfg.launcher.backdrop_dim, 36);
    cfg.launcher.backdrop_dim = 45;
    cfg.save_atomic(&path).expect("save_atomic");

    assert_issue_437_policies_preserved(&path);
    let reloaded = ShellConfig::load_from_path(&path).expect("reload shell.toml");
    assert_eq!(reloaded.launcher.backdrop_dim, 45);
    assert_eq!(
        fs::read_to_string(&path).expect("read saved shell.toml"),
        ISSUE_437_USER_TOML.replace("36", "45")
    );
}

#[test]
fn save_diff_atomic_keeps_system_layer_values_inherited() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sys_path = dir.path().join("system/shell.toml");
    let user_path = dir.path().join("config/shell.toml");
    fs::create_dir_all(sys_path.parent().expect("sys parent")).expect("mkdir sys");
    fs::create_dir_all(user_path.parent().expect("user parent")).expect("mkdir user");

    fs::write(
        &sys_path,
        "[bar]\nfloating = true\nposition = \"bottom\"\n[idle]\nlock_secs = 600\n[launcher]\nmax_recent = 20\n",
    )
    .expect("write system layer");
    let user_initial = format!("# user header\n{ISSUE_437_USER_TOML}\nfuture_flag = true\n");
    fs::write(&user_path, &user_initial).expect("write user layer");

    let base = ShellConfig::load_layered(&[sys_path.clone(), user_path.clone()])
        .expect("load layered base");
    let mut next = base.clone();
    next.launcher.backdrop_dim = 45;
    ShellConfig::save_diff_atomic(&user_path, &base, &next).expect("save_diff_atomic");

    assert_issue_437_policies_preserved(&user_path);
    let written = fs::read_to_string(&user_path).expect("read user file");
    assert_contains_all(&written, &["# user header", "future_flag = true"]);
    assert_omits_all(&written, &["[bar]", "[idle]", "max_recent"]);

    fs::write(
        &sys_path,
        "[bar]\nfloating = false\nposition = \"right\"\n[idle]\nlock_secs = 900\n[launcher]\nmax_recent = 12\n",
    )
    .expect("update system layer");

    let reloaded = ShellConfig::load_layered(&[sys_path, user_path]).expect("reload layered");
    assert_eq!(
        (
            reloaded.bar.floating,
            reloaded.bar.position,
            reloaded.idle.lock_secs,
            reloaded.launcher.max_recent,
            reloaded.launcher.backdrop_dim,
        ),
        (false, BarPosition::Right, 900, 12, 45)
    );
}

#[test]
fn save_atomic_preserves_comments_future_keys_inline_tables_dotted_keys_and_aliases() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("shell.toml");
    fs::write(
        &path,
        r#"# global header
bar.position = "bottom"
bar.future_bar_key = 42

[future_section]
enabled = true

[launcher]
# keep this comment
backdrop_dim = 36 # inline note
future_launcher_key = "keep"

[idle]
dim_secs = 90 # legacy alias kept untouched
dpms_off_secs = 180

[notifications]
max_visible = 6
"#,
    )
    .expect("write rich shell.toml");

    let mut cfg = ShellConfig::load_from_path(&path).expect("load");
    cfg.launcher.backdrop_dim = 50;
    cfg.idle.dpms_secs = 240;
    cfg.notifications.max_visible = 5;
    cfg.bar.position = BarPosition::Right;
    cfg.workspace_count = 8;
    cfg.save_atomic(&path).expect("save_atomic");

    let written = fs::read_to_string(&path).expect("read");
    assert_contains_all(
        &written,
        &[
            "# global header",
            "[future_section]",
            "# keep this comment",
            "backdrop_dim = 50 # inline note",
            "future_launcher_key = \"keep\"",
            "dim_secs = 90 # legacy alias kept untouched",
            "dpms_off_secs = 240",
            "max_visible = 5",
            "bar.position = \"right\"",
            "bar.future_bar_key = 42",
            "workspace_count = 8",
        ],
    );
    assert_omits_all(&written, &["dpms_secs =", "maxVisible ="]);

    let reloaded = ShellConfig::load_from_path(&path).expect("reload");
    assert_eq!(
        (
            reloaded.launcher.backdrop_dim,
            reloaded.idle.screensaver_secs,
            reloaded.idle.dpms_secs,
            reloaded.notifications.max_visible,
            reloaded.bar.position,
            reloaded.workspace_count,
        ),
        (50, 90, 240, 5, BarPosition::Right, 8)
    );
}

#[test]
fn save_atomic_supports_inline_table_and_removes_cleared_optional_sections() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("shell.toml");
    fs::write(
        &path,
        r#"launcher = { backdrop_dim = 36, future_key = 7 }

[general]
# editor note
editor = "nvim"

[bar.layout]
left = ["kylver.workspaces"]

[theme_variants]
nord = "contrast"
"#,
    )
    .expect("write shell.toml");

    let mut cfg = ShellConfig::load_from_path(&path).expect("load");
    cfg.launcher.backdrop_dim = 42;
    cfg.general.editor = None;
    cfg.bar.layout = None;
    cfg.theme_variants.clear();
    cfg.save_atomic(&path).expect("save_atomic");

    let written = fs::read_to_string(&path).expect("read");
    assert_contains_all(
        &written,
        &["backdrop_dim = 42", "future_key = 7", "# editor note"],
    );
    assert_omits_all(&written, &["editor =", "[bar.layout]", "[theme_variants]"]);
}

#[test]
fn remove_commented_root_key_before_implicit_subtable_and_dotted_key_preserves_comments() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("shell.toml");
    fs::write(
        &path,
        r#"# theme note
theme_variants = { nord = "contrast" }

# layout note
[bar.layout]
left = ["kylver.workspaces"]
"#,
    )
    .expect("write shell.toml");

    let mut cfg = ShellConfig::load_from_path(&path).expect("load");
    cfg.theme_variants.clear();
    cfg.save_atomic(&path).expect("save_atomic");

    let written = fs::read_to_string(&path).expect("read");
    assert_contains_all(
        &written,
        &[
            "# theme note",
            "# layout note",
            "[bar.layout]",
            "left = [\"kylver.workspaces\"]",
        ],
    );
    assert_omits_all(&written, &["theme_variants"]);
    let theme_note = written.find("# theme note").expect("# theme note");
    let layout_note = written.find("# layout note").expect("# layout note");
    let layout_header = written.find("[bar.layout]").expect("[bar.layout]");
    assert!(
        theme_note < layout_note && layout_note < layout_header,
        "unexpected comment order in:\n{written}"
    );
    let reloaded = ShellConfig::load_from_path(&path).expect("reload");
    assert!(reloaded.theme_variants.is_empty());
    assert!(reloaded.bar.layout.is_some());

    fs::write(
        &path,
        r#"# theme note
theme_variants = { nord = "contrast" }
bar.position = "bottom"
"#,
    )
    .expect("write dotted shell.toml");
    let mut cfg = ShellConfig::load_from_path(&path).expect("load dotted");
    cfg.theme_variants.clear();
    cfg.save_atomic(&path).expect("save dotted");
    let written = fs::read_to_string(&path).expect("read dotted");
    assert_contains_all(&written, &["# theme note", "bar.position = \"bottom\""]);
    assert_omits_all(&written, &["theme_variants"]);
    assert!(
        written.find("# theme note").expect("note")
            < written.find("bar.position").expect("bar.position")
    );
}

#[test]
fn remove_last_commented_key_preserves_comment_in_root_and_subtable() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("shell.toml");

    fs::write(
        &path,
        "# root note\ntheme_variants = { nord = \"contrast\" }\n# trailing footer\n",
    )
    .expect("write root-only shell.toml");
    let mut cfg = ShellConfig::load_from_path(&path).expect("load root-only");
    cfg.theme_variants.clear();
    cfg.save_atomic(&path).expect("save root-only");
    let written = fs::read_to_string(&path).expect("read root-only");
    assert_contains_all(&written, &["# root note", "# trailing footer"]);
    assert_omits_all(&written, &["theme_variants"]);
    assert!(
        written.find("# root note").expect("root note")
            < written.find("# trailing footer").expect("footer")
    );

    fs::write(
        &path,
        r#"[general] # header note
# editor note
editor = "nvim"
"#,
    )
    .expect("write subtable shell.toml");
    let mut cfg = ShellConfig::load_from_path(&path).expect("load subtable");
    cfg.general.editor = None;
    cfg.save_atomic(&path).expect("save subtable");
    let written = fs::read_to_string(&path).expect("read subtable");
    assert_contains_all(&written, &["[general] # header note", "# editor note"]);
    assert_omits_all(&written, &["editor ="]);

    fs::write(
        &path,
        r#"[general]
terminal = "foot" # terminal note
# editor note
editor = "nvim"
"#,
    )
    .expect("write multi-key subtable");
    let mut cfg = ShellConfig::load_from_path(&path).expect("load multi-key");
    cfg.general.editor = None;
    cfg.save_atomic(&path).expect("save multi-key");
    let written = fs::read_to_string(&path).expect("read multi-key");
    assert_contains_all(
        &written,
        &["terminal = \"foot\" # terminal note", "# editor note"],
    );
    assert_omits_all(&written, &["editor ="]);
    assert!(
        written.find("terminal = \"foot\"").expect("terminal")
            < written.find("# editor note").expect("editor note")
    );
}

#[test]
fn remove_commented_key_before_standard_subtable_preserves_comments() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("shell.toml");
    fs::write(
        &path,
        r#"[bar]
# output note
display_output = "DP-1"

# layout note
[bar.layout]
left = ["kylver.workspaces"]
"#,
    )
    .expect("write shell.toml");

    let mut cfg = ShellConfig::load_from_path(&path).expect("load");
    assert_eq!(cfg.bar.display_output.as_deref(), Some("DP-1"));
    cfg.bar.display_output = None;
    cfg.save_atomic(&path).expect("save_atomic");

    let written = fs::read_to_string(&path).expect("read");
    assert_contains_all(
        &written,
        &[
            "# output note",
            "# layout note",
            "[bar.layout]",
            "left = [\"kylver.workspaces\"]",
        ],
    );
    assert_omits_all(&written, &["display_output ="]);
    let output_note = written.find("# output note").expect("# output note");
    let layout_note = written.find("# layout note").expect("# layout note");
    let layout_header = written.find("[bar.layout]").expect("[bar.layout]");
    assert!(
        output_note < layout_note && layout_note < layout_header,
        "unexpected comment order in:\n{written}"
    );
    let reloaded = ShellConfig::load_from_path(&path).expect("reload");
    assert_eq!(reloaded.bar.display_output, None);
    assert!(reloaded.bar.layout.is_some());
}

#[test]
fn writers_refuse_malformed_or_schema_invalid_files_without_overwriting() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("shell.toml");
    let base = ShellConfig::default();
    let mut next = base.clone();
    next.launcher.backdrop_dim = 45;

    for bad in [
        "[bar\nfloating = true\n",
        "[bar]\nposition = \"diagonal\"\n",
    ] {
        fs::write(&path, bad).expect("write bad file");
        let results = [
            next.save_atomic(&path).is_err(),
            ShellConfig::save_diff_atomic(&path, &base, &next).is_err(),
            ShellConfig::save_theme_variant(&path, "nord", ThemeTone::Contrast).is_err(),
        ];
        assert_eq!(results, [true, true, true]);
        assert_eq!(fs::read_to_string(&path).expect("read bad file"), bad);
    }
}

#[test]
fn save_diff_atomic_inserts_minimal_missing_section_and_serializes_concurrent_writes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("shell.toml");
    fs::write(
        &path,
        "[stash]\nenable_freeze = false\n[overview]\nmax_ghost_cards = 0\n",
    )
    .expect("seed file");

    let base = ShellConfig::load_from_path(&path).expect("load");
    let mut next = base.clone();
    next.launcher.backdrop_dim = 45;
    ShellConfig::save_diff_atomic(&path, &base, &next).expect("insert minimal launcher section");
    let written = fs::read_to_string(&path).expect("read");
    assert_contains_all(&written, &["backdrop_dim = 45"]);
    assert_omits_all(&written, &["max_recent", "enable_calculator"]);

    let barrier = Arc::new(Barrier::new(3));
    let mut handles = Vec::new();
    for worker in 0..3 {
        let path = path.clone();
        let base = ShellConfig::load_from_path(&path).expect("load base");
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            barrier.wait();
            match worker {
                0 => {
                    let mut edited = base.clone();
                    edited.launcher.backdrop_dim = 77;
                    ShellConfig::save_diff_atomic(&path, &base, &edited).expect("worker 0");
                }
                1 => {
                    let mut edited = base.clone();
                    edited.bar.floating = true;
                    ShellConfig::save_diff_atomic(&path, &base, &edited).expect("worker 1");
                }
                _ => {
                    ShellConfig::save_theme_variant(&path, "nord", ThemeTone::Contrast)
                        .expect("worker 2");
                }
            }
        }));
    }
    for handle in handles {
        handle.join().expect("thread join");
    }

    let final_cfg = ShellConfig::load_from_path(&path).expect("reload after concurrent writes");
    assert_eq!(
        (
            final_cfg.launcher.backdrop_dim,
            final_cfg.bar.floating,
            final_cfg.theme_variant("nord"),
        ),
        (77, true, ThemeTone::Contrast)
    );
    let final_raw = fs::read_to_string(&path).expect("read final");
    assert_contains_all(
        &final_raw,
        &["enable_freeze = false", "max_ghost_cards = 0"],
    );
}

#[test]
fn remove_commented_dotted_table_preserves_comment() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("shell.toml");

    fs::write(
        &path,
        r#"[bar]
# layout note
layout.left = ["kylver.workspaces"]
"#,
    )
    .expect("write solo dotted shell.toml");
    let mut cfg = ShellConfig::load_from_path(&path).expect("load solo dotted");
    assert!(cfg.bar.layout.is_some());
    cfg.bar.layout = None;
    cfg.save_atomic(&path).expect("save solo dotted");
    let written = fs::read_to_string(&path).expect("read solo dotted");
    assert_contains_all(&written, &["[bar]", "# layout note"]);
    assert_omits_all(&written, &["layout.left", "kylver.workspaces"]);
    let reloaded = ShellConfig::load_from_path(&path).expect("reload solo dotted");
    assert!(reloaded.bar.layout.is_none());

    fs::write(
        &path,
        r#"[bar]
# layout note
layout.left = ["kylver.workspaces"]
floating = true
"#,
    )
    .expect("write dotted with neighbor shell.toml");
    let mut cfg = ShellConfig::load_from_path(&path).expect("load dotted with neighbor");
    cfg.bar.layout = None;
    cfg.save_atomic(&path).expect("save dotted with neighbor");
    let written = fs::read_to_string(&path).expect("read dotted with neighbor");
    assert_contains_all(&written, &["[bar]", "# layout note", "floating = true"]);
    assert_omits_all(&written, &["layout.left", "kylver.workspaces"]);
    assert!(
        written.find("# layout note").expect("layout note")
            < written.find("floating = true").expect("floating")
    );
}

fn assert_in_order(raw: &str, snippets: &[&str]) {
    let mut prev = 0;
    for snippet in snippets {
        let offset = raw[prev..]
            .find(snippet)
            .unwrap_or_else(|| panic!("missing `{snippet}` in order in:\n{raw}"));
        prev += offset + snippet.len();
    }
}

fn clear_bar_layout_and_reload(path: &Path, input: &str) -> (String, ShellConfig) {
    fs::write(path, input).expect("write shell.toml");
    let mut cfg = ShellConfig::load_from_path(path).expect("load shell.toml");
    assert!(cfg.bar.layout.is_some());
    cfg.bar.layout = None;
    cfg.save_atomic(path).expect("save_atomic");
    let written = fs::read_to_string(path).expect("read shell.toml");
    assert_omits_all(&written, &["[bar.layout]", "left ="]);
    let reloaded = ShellConfig::load_from_path(path).expect("reload shell.toml");
    assert!(reloaded.bar.layout.is_none());
    (written, reloaded)
}

#[test]
fn remove_commented_standard_table_solo_preserves_comments() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("shell.toml");
    let (written, _) = clear_bar_layout_and_reload(
        &path,
        r#"# layout note
[bar.layout] # note
# left note
left = ["kylver.workspaces"]
"#,
    );
    assert_in_order(&written, &["# layout note", "# note", "# left note"]);
}

#[test]
fn remove_commented_standard_table_with_siblings_preserves_comments() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("shell.toml");
    let (written, reloaded) = clear_bar_layout_and_reload(
        &path,
        r#"[bar]
floating = true

# layout note
[bar.layout] # note
left = ["kylver.workspaces"]

[launcher]
backdrop_dim = 45
"#,
    );
    assert_in_order(
        &written,
        &[
            "[bar]",
            "floating = true",
            "# layout note",
            "# note",
            "[launcher]",
            "backdrop_dim = 45",
        ],
    );
    assert!(reloaded.bar.floating);
    assert_eq!(reloaded.launcher.backdrop_dim, 45);
}

#[test]
fn remove_commented_standard_table_with_implicit_parent_preserves_comments() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("shell.toml");
    let (written, reloaded) = clear_bar_layout_and_reload(
        &path,
        r#"# layout note
[bar.layout] # note
left = ["kylver.workspaces"]

[launcher]
backdrop_dim = 45
"#,
    );
    assert_in_order(
        &written,
        &["# layout note", "# note", "[launcher]", "backdrop_dim = 45"],
    );
    assert_eq!(reloaded.launcher.backdrop_dim, 45);
}

#[test]
fn remove_already_empty_commented_standard_table_reloads_none() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("shell.toml");
    let (written, reloaded) = clear_bar_layout_and_reload(
        &path,
        r#"# layout note
[bar.layout] # note

[launcher]
backdrop_dim = 45
"#,
    );
    assert_in_order(
        &written,
        &["# layout note", "# note", "[launcher]", "backdrop_dim = 45"],
    );
    assert_eq!(reloaded.launcher.backdrop_dim, 45);
}

#[test]
fn replace_array_of_tables_preserves_header_comment() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("shell.toml");

    fs::write(
        &path,
        r#"[notifications]
max_visible = 5

# custom rules note
[[notifications.rules]] # inline rules note
app_name = "foo"
mute = true
"#,
    )
    .expect("write explicit rules shell.toml");

    let mut cfg = ShellConfig::load_from_path(&path).expect("load explicit rules");
    assert_eq!(cfg.notifications.rules.len(), 1);
    cfg.notifications.rules.clear();
    cfg.save_atomic(&path).expect("save cleared rules");

    let written = fs::read_to_string(&path).expect("read cleared rules");
    assert_contains_all(
        &written,
        &[
            "max_visible = 5",
            "# custom rules note",
            "# inline rules note",
        ],
    );
    assert_omits_all(&written, &["[[notifications.rules]]", "app_name = \"foo\""]);
    let reloaded = ShellConfig::load_from_path(&path).expect("reload cleared rules");
    assert!(reloaded.notifications.rules.is_empty());
    assert_eq!(reloaded.notifications.max_visible, 5);

    fs::write(
        &path,
        r#"# implicit rules note
[[notifications.rules]] # implicit inline note
app_name = "foo"
mute = true
"#,
    )
    .expect("write implicit rules shell.toml");

    let mut cfg = ShellConfig::load_from_path(&path).expect("load implicit rules");
    cfg.notifications.rules.push(crate::NotificationRule {
        app_name: Some("bar".to_owned()),
        mute: true,
        ..crate::NotificationRule::default()
    });
    cfg.save_atomic(&path).expect("save updated implicit rules");

    let written = fs::read_to_string(&path).expect("read updated implicit rules");
    assert_contains_all(
        &written,
        &["# implicit rules note", "# implicit inline note", "bar"],
    );
    assert_omits_all(&written, &["[[notifications.rules]]"]);
    let reloaded = ShellConfig::load_from_path(&path).expect("reload updated implicit rules");
    assert_eq!(reloaded.notifications.rules.len(), 2);
}
