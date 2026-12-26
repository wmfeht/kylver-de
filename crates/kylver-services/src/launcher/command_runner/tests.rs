// SPDX-License-Identifier: MIT

use super::*;
use crate::launcher::LauncherSnapshot;
use crate::launcher::model::{AppBadge, LauncherActionKind, MenuKind, RowSection};
use crate::launcher::provider::ProviderRegistry;

struct DummyNormalProvider;

impl SearchProvider for DummyNormalProvider {
    fn id(&self) -> &str {
        "test.normal"
    }

    fn priority(&self) -> u16 {
        50
    }

    fn handles_query(&self, _ctx: &SearchContext<'_>) -> bool {
        true
    }

    fn query(&self, _ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        vec![DisplayRow {
            provider_id: String::new(),
            item_id: "apps.firefox".to_owned(),
            kind: MenuKind::App,
            badge: AppBadge::None,
            icon: "app-window".to_owned(),
            app_icon: String::new(),
            icon_path: None,
            app_id: "firefox".to_owned(),
            label: "Firefox".to_owned(),
            original_label: String::new(),
            icon_override: None,
            color_override: None,
            target: String::new(),
            detail: String::new(),
            path: String::new(),
            child_count: 0,
            action_kind: LauncherActionKind::default(),
            pinned: false,
            score: -100,
            section: RowSection::Apps,
            match_ranges: Vec::new(),
            detail_match_ranges: Vec::new(),
            last_launched: None,
        }]
    }
}

#[test]
fn parses_command_runner_prefix_queries() {
    for (query, expected) in [
        (">", Some("")),
        (">   ", Some("")),
        ("   >  htop", Some("htop")),
        ("> notify-send 'hi'", Some("notify-send 'hi'")),
        (">>", Some(">")),
        ("", None),
        ("firefox", None),
        ("2 > 1", None),
    ] {
        assert_eq!(parse_command_runner_query(query), expected, "{query}");
    }
}

#[test]
fn command_history_store_deduplicates_caps_and_round_trips_atomically() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("nested/state/command-history.json");

    // Missing file loads cleanly as empty store.
    let mut store = CommandHistoryStore::load_from_path(&path);
    assert!(store.is_empty());

    assert_blank_commands_ignored(&mut store, &path);

    // Record, deduplicate, promote to front, and update terminal/run_count/last_used_unix.
    assert!(store.record("  htop  ", true, 1_000));
    assert!(store.record("notify-send 'hi'", false, 1_005));
    assert!(store.record("htop", false, 1_010));
    assert_promoted_history(&store);

    // Saturation check on run_count.
    store.entries[0].run_count = u32::MAX;
    assert!(store.record("htop", true, 1_020));
    assert_eq!(store.entries[0].run_count, u32::MAX);
    assert!(store.entries[0].terminal);

    // Atomic JSON round-trip creating parent directories.
    store.save_to_path(&path).expect("save history");
    let reloaded = CommandHistoryStore::load_from_path(&path);
    assert_eq!(reloaded, store);

    // Cap at MAX_COMMAND_HISTORY (100), evicting oldest entries.
    let mut capped = CommandHistoryStore::default();
    for i in 0..(MAX_COMMAND_HISTORY + 25) {
        assert!(capped.record(&format!("cmd-{i}"), i % 2 == 0, i as u64));
    }
    assert_eq!(capped.len(), MAX_COMMAND_HISTORY);
    assert_eq!(
        capped.entries[0].command,
        format!("cmd-{}", MAX_COMMAND_HISTORY + 24)
    );
    assert_eq!(capped.entries[MAX_COMMAND_HISTORY - 1].command, "cmd-25");

    // Clear and persist.
    capped
        .clear_and_save_to_path(&path)
        .expect("clear and save history");
    assert!(capped.is_empty());
    assert!(CommandHistoryStore::load_from_path(&path).is_empty());
}

#[test]
fn command_history_store_handles_corrupt_json_and_sanitizes_duplicates() {
    let dir = tempfile::tempdir().expect("tempdir");
    let corrupt = dir.path().join("corrupt.json");
    fs::write(&corrupt, "{ not valid json !!!").expect("write corrupt");
    assert!(CommandHistoryStore::load_from_path(&corrupt).is_empty());

    let dirty = dir.path().join("dirty.json");
    let payload = serde_json::json!({
        "entries": [
            { "command": "  ", "terminal": false, "run_count": 1, "last_used_unix": 1 },
            { "command": " htop ", "terminal": true, "run_count": 0, "last_used_unix": 10 },
            { "command": "htop", "terminal": false, "run_count": 9, "last_used_unix": 5 },
            { "command": "btop", "terminal": true, "run_count": 3, "last_used_unix": 9 }
        ]
    });
    fs::write(&dirty, payload.to_string()).expect("write dirty");
    let loaded = CommandHistoryStore::load_from_path(&dirty);
    assert_eq!(loaded.len(), 2);
    assert_sanitized_newest(&loaded.entries[0]);
    assert_eq!(loaded.entries[1].command, "btop");
}

#[cfg(unix)]
#[test]
fn scans_path_executables_respecting_mode_bits_symlinks_and_deduplication() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = tempfile::tempdir().expect("tempdir");
    let bin_a = dir.path().join("bin_a");
    let bin_b = dir.path().join("bin_b");
    let targets = dir.path().join("targets");
    let missing = dir.path().join("does_not_exist");
    fs::create_dir_all(&bin_a).expect("mkdir bin_a");
    fs::create_dir_all(&bin_b).expect("mkdir bin_b");
    fs::create_dir_all(&targets).expect("mkdir targets");

    // Executable regular file
    let exe_foot = bin_a.join("foot");
    fs::write(&exe_foot, "#!/bin/sh\n").expect("write foot");
    fs::set_permissions(&exe_foot, fs::Permissions::from_mode(0o755)).expect("chmod foot");

    // Non-executable file (must be ignored)
    let non_exe = bin_a.join("readme.txt");
    fs::write(&non_exe, "not executable").expect("write readme");
    fs::set_permissions(&non_exe, fs::Permissions::from_mode(0o644)).expect("chmod readme");

    // Subdirectory with +x bits (must be ignored)
    let sub_dir = bin_a.join("subdir");
    fs::create_dir(&sub_dir).expect("mkdir subdir");
    fs::set_permissions(&sub_dir, fs::Permissions::from_mode(0o755)).expect("chmod subdir");

    // Duplicate executable in second dir + another unique executable
    let dup_foot = bin_b.join("foot");
    fs::write(&dup_foot, "#!/bin/sh\n").expect("write dup foot");
    fs::set_permissions(&dup_foot, fs::Permissions::from_mode(0o755)).expect("chmod dup foot");

    let exe_alpha = bin_b.join("alpha-tool");
    fs::write(&exe_alpha, "#!/bin/sh\n").expect("write alpha");
    fs::set_permissions(&exe_alpha, fs::Permissions::from_mode(0o711)).expect("chmod alpha");

    // Symlink to executable target (must be included)
    let real_sh = targets.join("dash");
    fs::write(&real_sh, "#!/bin/sh\n").expect("write dash");
    fs::set_permissions(&real_sh, fs::Permissions::from_mode(0o755)).expect("chmod dash");
    symlink(&real_sh, bin_a.join("sh")).expect("symlink sh");

    // Symlink to non-executable target (must be ignored)
    let real_doc = targets.join("doc");
    fs::write(&real_doc, "plain").expect("write doc");
    fs::set_permissions(&real_doc, fs::Permissions::from_mode(0o644)).expect("chmod doc");
    symlink(&real_doc, bin_a.join("doc-link")).expect("symlink doc-link");

    // Broken symlink (must be ignored cleanly)
    symlink(targets.join("missing-bin"), bin_b.join("broken-link")).expect("symlink broken");

    let found = scan_path_executables_from(&[bin_a.clone(), missing, bin_b.clone()]);
    assert_eq!(found, vec!["alpha-tool", "foot", "sh"]);

    let idx = PathExecutableIndex::scan_from(&[bin_a, bin_b]);
    assert_eq!(idx.len(), 3);
    assert!(!idx.is_empty());
    assert_eq!(idx.executables(), &["alpha-tool", "foot", "sh"]);
}

#[test]
fn empty_command_runner_query_lists_up_to_15_mru_history_rows() {
    let mut history = CommandHistoryStore::default();
    for i in 0..20 {
        history.record(&format!("tool-{i:02}"), i == 19, 1_000 + i as u64);
    }
    // Increment run count on newest item to verify run-count + terminal formatting.
    history.record("tool-19", true, 2_000);

    let provider = CommandRunnerProvider::new(history, PathExecutableIndex::default());
    let snapshot = LauncherSnapshot::offline();
    let ctx = SearchContext::new(
        &snapshot,
        "root",
        ">",
        crate::launcher::SearchFeatures::new(true, true, true),
    );

    assert!(provider.handles_query(&ctx));
    assert!(provider.is_exclusive(&ctx));

    let rows = provider.query(&ctx);
    assert_eq!(rows.len(), 15);
    assert_newest_command(&rows[0]);
    assert_eq!(rows[1].label, "tool-18");
    assert_eq!(
        rows[1].detail,
        "History completion · Run 1× · Tab inserts · Enter runs"
    );
    assert_run_action(&rows[1], "tool-18", false);
    assert_eq!(rows[14].label, "tool-05");
}

#[test]
fn non_empty_query_ranks_direct_run_history_and_deduplicated_path_completions() {
    let mut history = CommandHistoryStore::default();
    history.record("htop -d 10", true, 1_000);
    history.record("htop", true, 1_005);
    history.record("htop", true, 1_010);
    history.record("notify-send 'hi'", false, 1_020);

    let mut path_bins: Vec<String> = (0..15).map(|i| format!("ht-tool-{i:02}")).collect();
    path_bins.push("htop".to_owned());
    path_bins.push("htop-legacy".to_owned());
    path_bins.push("firefox".to_owned());
    path_bins.push("foot".to_owned());
    let provider = CommandRunnerProvider::from_executables(history, path_bins);

    let snapshot = LauncherSnapshot::offline();
    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(DummyNormalProvider));
    registry.register(Arc::new(provider.clone()));

    // Exclusive `> ht` suppresses DummyNormalProvider and ranks direct run -> history -> $PATH.
    let ctx = SearchContext::new(
        &snapshot,
        "root",
        "> ht",
        crate::launcher::SearchFeatures::new(true, true, true),
    );
    let rows = registry.search(&ctx);
    assert!(rows.iter().all(|r| r.kind == MenuKind::Command));
    assert!(rows.iter().all(|r| r.section == RowSection::Command));

    assert_direct_run(&rows[0]);
    // Matching history rows follow, with more recent/frequent `htop` ahead of `htop -d 10`.
    assert_eq!(rows[1].label, "htop");
    assert_eq!(
        rows[1].detail,
        "History completion · Run 2× · Terminal · Tab inserts · Enter runs"
    );
    assert_eq!(rows[2].label, "htop -d 10");

    assert_path_completions(&rows);

    // Fuzzy `$PATH` completion (`> ffx` -> `firefox`).
    let fuzzy_ctx = SearchContext::new(
        &snapshot,
        "root",
        "> ffx",
        crate::launcher::SearchFeatures::new(true, true, true),
    );
    let fuzzy_rows = registry.search(&fuzzy_ctx);
    assert_eq!(fuzzy_rows[0].item_id, "cmd.run");
    assert!(
        fuzzy_rows
            .iter()
            .any(|r| r.item_id == "cmd.path.firefox" && r.label == "firefox")
    );

    // Multi-token query suppresses `$PATH` completions while still showing direct run & history.
    let multi_ctx = SearchContext::new(
        &snapshot,
        "root",
        "> notify-send 'hi'",
        crate::launcher::SearchFeatures::new(true, true, true),
    );
    let multi_rows = registry.search(&multi_ctx);
    assert_eq!(multi_rows[0].item_id, "cmd.run");
    assert_eq!(multi_rows[0].label, "Run `notify-send 'hi'`");
    assert_quoted_history_without_completions(&multi_rows);

    // Disabled command runner leaves `>` unserved and returns empty rows.
    let disabled_ctx = SearchContext::new(
        &snapshot,
        "root",
        "> ht",
        crate::launcher::SearchFeatures::new(true, true, false),
    );
    assert!(!provider.handles_query(&disabled_ctx));
    assert!(!provider.is_exclusive(&disabled_ctx));
    let fallback_rows = registry.search(&disabled_ctx);
    assert!(fallback_rows.is_empty());
}

fn assert_promoted_history(store: &CommandHistoryStore) {
    assert_eq!(store.len(), 2);
    assert_eq!(
        store.entries[0],
        CommandHistoryEntry {
            command: "htop".to_owned(),
            terminal: false,
            run_count: 2,
            last_used_unix: 1_010,
        }
    );
    assert_eq!(store.entries[1].command, "notify-send 'hi'");
}

fn assert_newest_command(row: &DisplayRow) {
    assert_eq!(row.label, "tool-19");
    assert_eq!(
        row.detail,
        "History completion · Run 2× · Terminal · Tab inserts · Enter runs"
    );
    assert_command_style(row);
    assert_run_action(row, "tool-19", true);
}

fn assert_command_style(row: &DisplayRow) {
    assert_eq!(row.kind, MenuKind::Command);
    assert_eq!(row.section, RowSection::Command);
    assert_eq!(row.icon, "terminal");
}

fn assert_direct_run(row: &DisplayRow) {
    // Primary direct-run row always first at score -90_000.
    assert_eq!(row.item_id, "cmd.run");
    assert_eq!(row.score, -90_000);
    assert_direct_run_content(row);
}

fn assert_direct_run_content(row: &DisplayRow) {
    assert_eq!(row.label, "Run `ht`");
    assert_eq!(row.detail, "Direct launch: ht · No shell");
    assert_eq!(row.path, "Run a program");
    assert_run_action(row, "ht", false);
}

fn assert_run_action(row: &DisplayRow, command: &str, terminal: bool) {
    assert_eq!(
        row.action_kind,
        LauncherActionKind::RunCommand {
            command: command.to_owned(),
            terminal
        }
    );
}

fn assert_path_completions(rows: &[DisplayRow]) {
    // `$PATH` completions deduplicate `htop` and cap at 12 rows.
    let path_rows: Vec<&DisplayRow> = rows
        .iter()
        .filter(|r| r.item_id.starts_with("cmd.path."))
        .collect();
    assert_eq!(path_rows.len(), 12);
    assert!(
        !path_rows.iter().any(|r| r.label == "htop"),
        "exact history match must not be duplicated in $PATH completions"
    );
    assert!(
        path_rows
            .iter()
            .all(|r| r.detail == "$PATH completion · Tab inserts · Enter runs")
    );
}

#[test]
fn direct_run_preview_shows_parsed_arguments_without_implicit_shell() {
    let history = CommandHistoryStore::default();
    let provider =
        CommandRunnerProvider::from_executables(history, vec!["edit".into(), "editor".into()]);
    let snapshot = LauncherSnapshot::offline();

    let quoted_ctx = SearchContext::new(
        &snapshot,
        "root",
        "> notify-send 'hi world' --urgency=low",
        crate::launcher::SearchFeatures::new(true, true, true),
    );
    let quoted_rows = provider.query(&quoted_ctx);
    assert_eq!(quoted_rows.len(), 1);
    assert_eq!(
        quoted_rows[0].label,
        "Run `notify-send 'hi world' --urgency=low`"
    );
    assert_eq!(
        quoted_rows[0].detail,
        r#"Direct launch: notify-send · args: ["hi world", "--urgency=low"] · No shell"#
    );

    let pipe_ctx = SearchContext::new(
        &snapshot,
        "root",
        "> echo a | cat $HOME",
        crate::launcher::SearchFeatures::new(true, true, true),
    );
    let pipe_rows = provider.query(&pipe_ctx);
    assert_eq!(
        pipe_rows[0].detail,
        r#"Direct launch: echo · args: ["a", "|", "cat", "$HOME"] · No shell"#
    );

    let blank_ctx = SearchContext::new(
        &snapshot,
        "root",
        r#"> "" --flag"#,
        crate::launcher::SearchFeatures::new(true, true, true),
    );
    let blank_rows = provider.query(&blank_ctx);
    assert_eq!(
        blank_rows[0].detail,
        "Direct launch · program name is empty · No shell"
    );
}

fn assert_blank_commands_ignored(store: &mut CommandHistoryStore, path: &Path) {
    assert!(!store.record("   ", false, 100));
    assert!(
        !store
            .record_and_save_to_path(path, " \t ", false, 100)
            .expect("record blank")
    );
    assert!(!path.exists());
}

fn assert_sanitized_newest(newest: &CommandHistoryEntry) {
    assert_eq!(newest.command, "htop");
    assert_eq!(newest.run_count, 1);
    assert!(newest.terminal);
}

fn assert_quoted_history_without_completions(multi_rows: &[DisplayRow]) {
    assert!(multi_rows.iter().any(|r| r.label == "notify-send 'hi'"));
    assert!(
        !multi_rows
            .iter()
            .any(|r| r.item_id.starts_with("cmd.path."))
    );
}
