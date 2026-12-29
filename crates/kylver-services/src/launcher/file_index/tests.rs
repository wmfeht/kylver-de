// SPDX-License-Identifier: MIT

use std::{
    fs,
    os::unix::fs::symlink,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use super::{
    FileIndex, FileIndexLimits, Frecency, SearchCoverage, SearchEvent, SearchExclusions,
    SearchItem, SearchLimits, index_paths, refresh_search_indexes_for_directory,
    scoring::{PARALLEL_SCORE_THRESHOLD, SearchScorer, score_index_with_limit},
};

fn recv_until(
    rx: &std::sync::mpsc::Receiver<SearchEvent>,
    predicate: impl Fn(&[SearchItem], bool, SearchCoverage) -> bool,
) -> (Vec<SearchItem>, bool, SearchCoverage) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for search event");
        let SearchEvent::Results {
            items,
            indexing,
            coverage,
            ..
        } = rx.recv_timeout(remaining).expect("search event");
        if predicate(&items, indexing, coverage) {
            return (items, indexing, coverage);
        }
    }
}

#[test]
fn walker_applies_generated_tree_globs_ignore_files_and_skips_symlink_dirs() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let root = tmp.path();
    let outside = tempfile::TempDir::new().expect("outside tempdir");
    fs::write(outside.path().join("escaped.txt"), "no").expect("write");

    fs::create_dir_all(root.join("app/node_modules/pkg")).expect("mkdir");
    fs::write(root.join("app/node_modules/pkg/index.js"), "skip").expect("write");
    fs::create_dir_all(root.join("app/target/debug")).expect("mkdir");
    fs::write(root.join("app/target/debug/bin"), "skip").expect("write");
    fs::create_dir_all(root.join("app/__pycache__")).expect("mkdir");
    fs::write(root.join("app/__pycache__/m.pyc"), "skip").expect("write");
    fs::create_dir_all(root.join("app/.venv/lib")).expect("mkdir");
    fs::write(root.join("app/.venv/lib/x.py"), "skip").expect("write");
    fs::create_dir_all(root.join(".cache/foo")).expect("mkdir");
    fs::write(root.join(".cache/foo/bar"), "skip").expect("write");

    fs::create_dir_all(root.join("proj")).expect("mkdir");
    fs::write(root.join("proj/.gitignore"), "git_ignored.log\n").expect("write");
    fs::write(root.join("proj/.ignore"), "dot_ignored.tmp\n").expect("write");
    fs::write(root.join("proj/.fdignore"), "fd_ignored.bak\n").expect("write");
    fs::write(root.join("proj/git_ignored.log"), "skip").expect("write");
    fs::write(root.join("proj/dot_ignored.tmp"), "skip").expect("write");
    fs::write(root.join("proj/fd_ignored.bak"), "skip").expect("write");
    fs::write(root.join("proj/keep.rs"), "ok").expect("write");
    fs::write(root.join("proj/.secret"), "hidden").expect("write");
    fs::create_dir_all(root.join("excluded_dir")).expect("mkdir");
    fs::write(root.join("excluded_dir/inside.txt"), "skip").expect("write");
    symlink(outside.path(), root.join("sym_dir")).expect("symlink");

    let exclusions = SearchExclusions::from_strings(&["excluded_dir".to_owned()]);
    let index = FileIndex::scan_roots_with_exclusions(
        &[root.to_path_buf()],
        Some(root),
        &FileIndexLimits::default(),
        &exclusions,
    );
    let names: Vec<String> = index.entries().into_iter().map(|e| e.name).collect();
    assert!(names.contains(&"keep.rs".to_owned()), "got {names:?}");
    for forbidden in [
        "index.js",
        "bin",
        "m.pyc",
        "x.py",
        "bar",
        "git_ignored.log",
        "dot_ignored.tmp",
        "fd_ignored.bak",
        ".secret",
        "inside.txt",
        "escaped.txt",
    ] {
        assert!(
            !names.iter().any(|n| n == forbidden),
            "unexpected {forbidden} in {names:?}"
        );
    }
}

#[test]
fn fair_scheduling_visits_siblings_before_large_folder_exhausts_budget() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("aaa_huge")).expect("mkdir");
    for i in 0..120 {
        fs::write(root.join(format!("aaa_huge/f{i:03}.txt")), "x").expect("write");
    }
    fs::create_dir_all(root.join("zzz_notes")).expect("mkdir");
    fs::write(root.join("zzz_notes/readme.md"), "ok").expect("write");

    let index = FileIndex::scan_roots(
        &[root.to_path_buf()],
        Some(root),
        &FileIndexLimits {
            max_entries: 40,
            max_depth: 8,
            budget: Duration::from_secs(5),
        },
    );
    assert!(index.coverage().entry_limit);
    assert!(index.is_truncated());
    assert!(index.coverage().summary().contains("entry limit reached"));
    let paths: Vec<PathBuf> = index.entries().into_iter().map(|e| e.path).collect();
    assert!(
        paths.iter().any(|p| p.ends_with("zzz_notes/readme.md")),
        "sibling starved: {paths:?}"
    );
}

#[test]
fn coverage_reports_depth_and_time_limits() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("a/b/c/d")).expect("mkdir");
    fs::write(root.join("a/b/c/d/deep.txt"), "x").expect("write");

    let depth_limited = FileIndex::scan_roots(
        &[root.to_path_buf()],
        Some(root),
        &FileIndexLimits {
            max_entries: 100,
            max_depth: 2,
            budget: Duration::from_secs(5),
        },
    );
    assert!(depth_limited.coverage().depth_limit);
    assert!(
        depth_limited
            .coverage()
            .summary()
            .contains("depth limit reached")
    );

    let time_limited = FileIndex::scan_roots(
        &[root.to_path_buf()],
        Some(root),
        &FileIndexLimits {
            max_entries: 100,
            max_depth: 10,
            budget: Duration::ZERO,
        },
    );
    assert!(time_limited.coverage().time_limit);
    assert!(
        time_limited
            .coverage()
            .summary()
            .contains("indexing time limit reached")
    );
}

#[test]
fn streaming_session_filters_deleted_preserves_dangling_symlink_and_refreshes() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let root = tmp.path();
    let keep = root.join("report.md");
    let doomed = root.join("report-old.md");
    let dangling = root.join("report-link.md");
    fs::write(&keep, "ok").expect("write");
    fs::write(&doomed, "bye").expect("write");
    symlink(root.join("missing-target.md"), &dangling).expect("symlink");

    let (handle, rx) = index_paths(
        root.to_path_buf(),
        false,
        Frecency::default(),
        SearchLimits::default(),
    );
    handle.query("report");
    let (items, _, _) = recv_until(&rx, |items, indexing, _| !indexing && items.len() == 3);
    assert_eq!(items.len(), 3);

    fs::remove_file(&doomed).expect("remove");
    handle.query("report");
    let (after_delete, _, _) = recv_until(&rx, |items, _, _| items.len() == 2);
    let names: Vec<&str> = after_delete.iter().map(|i| i.name.as_str()).collect();
    assert!(names.contains(&"report.md"));
    assert!(names.contains(&"report-link.md"));
    assert!(!names.contains(&"report-old.md"));

    let added = root.join("report-new.md");
    fs::write(&added, "new").expect("write");
    refresh_search_indexes_for_directory(root);
    let (after_refresh, _, _) = recv_until(&rx, |items, _, _| {
        items.iter().any(|i| i.name == "report-new.md")
    });
    assert!(after_refresh.iter().any(|i| i.name == "report-new.md"));
    drop(handle);
}

#[test]
fn parallel_scoring_matches_top_k_ranking_above_threshold() {
    let root = PathBuf::from("/home/u");
    let mut items = Vec::with_capacity(PARALLEL_SCORE_THRESHOLD + 5);
    for i in 0..PARALLEL_SCORE_THRESHOLD {
        items.push(SearchItem::new(
            root.join(format!("dir{}/file_{i}.txt", i % 100)),
            &root,
            false,
        ));
    }
    items.push(SearchItem::new(root.join("docs/alpha.rs"), &root, false));
    items.push(SearchItem::new(root.join("alpha/notes.txt"), &root, false));

    let scorer = SearchScorer::paths(Arc::new(Frecency::default()));
    let hits = score_index_with_limit(&items, "alpha", &scorer, 5);
    assert!(!hits.is_empty());
    assert_eq!(hits[0].1.name, "alpha.rs");
    assert!(hits[0].0 > hits[1].0);
}

#[test]
fn file_index_search_returns_ascending_scores_and_split_highlights() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("trading")).expect("mkdir");
    fs::create_dir_all(root.join("trading/readme_notes")).expect("mkdir");
    fs::write(root.join("trading/README.md"), "ok").expect("write");
    fs::write(root.join("trading/readme_notes/plan.txt"), "ok").expect("write");

    let index = FileIndex::scan_roots(
        &[root.to_path_buf()],
        Some(root),
        &FileIndexLimits::default(),
    );
    let hits = index.search("trading readme", 10);
    assert_eq!(hits.len(), 3);
    assert_eq!(hits[0].file.name, "README.md");
    assert_eq!(hits[1].file.name, "readme_notes");
    assert_eq!(hits[2].file.name, "plan.txt");
    assert!(hits[0].score <= hits[1].score);
    assert!(hits[1].score < hits[2].score);
    assert!(!hits[0].match_ranges.is_empty());
    assert!(!hits[0].detail_match_ranges.is_empty());
    for (s, e) in &hits[0].match_ranges {
        assert!(*s < *e && *e <= hits[0].file.name.len());
    }
    for (s, e) in &hits[0].detail_match_ranges {
        assert!(*s < *e && *e <= hits[0].file.parent_display.len());
    }

    let rows = index.search_rows("kylver.recent-files", "trading readme", 10);
    assert_eq!(rows[0].label, "README.md");
    assert_eq!(rows[0].match_ranges, hits[0].match_ranges);
    assert_eq!(rows[0].detail_match_ranges, hits[0].detail_match_ranges);
    assert_eq!(rows[0].score, hits[0].score);
}

#[test]
fn non_utf8_root_and_mismatched_parent_display_never_panic() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let root = PathBuf::from(OsString::from_vec(b"/tmp/nonutf8-\xff-root".to_vec()));
    let path = root.join("sub/file.txt");
    let item = SearchItem::new(path, &root, false);
    assert_eq!(item.relative_display(), "sub/file.txt");

    let mismatched = super::IndexedFile {
        path: PathBuf::from("/tmp/é/é/file.txt"),
        name: "file.txt".to_owned(),
        parent_display: "~/different".to_owned(),
        is_dir: false,
    };
    let from_entry = SearchItem::from_indexed_file(&mismatched);
    assert!(!from_entry.relative_display().is_empty());
}

#[test]
fn refresh_search_indexes_coalesces_within_min_refresh_interval() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let root = tmp.path();
    fs::write(root.join("note-a.txt"), "a").expect("write");

    let (handle, rx) = index_paths(
        root.to_path_buf(),
        false,
        Frecency::default(),
        SearchLimits::default(),
    );
    handle.query("note");
    let _ = recv_until(&rx, |items, indexing, _| !indexing && items.len() == 1);

    let start = Instant::now();
    fs::write(root.join("note-b.txt"), "b").expect("write");
    refresh_search_indexes_for_directory(root);
    let _ = recv_until(&rx, |items, _, _| {
        items.iter().any(|i| i.name == "note-b.txt")
    });

    fs::write(root.join("note-c.txt"), "c").expect("write");
    refresh_search_indexes_for_directory(root);
    refresh_search_indexes_for_directory(root);
    let (items, _, _) = recv_until(&rx, |items, _, _| {
        items.iter().any(|i| i.name == "note-c.txt")
    });
    assert!(items.iter().any(|i| i.name == "note-a.txt"));
    assert!(items.iter().any(|i| i.name == "note-b.txt"));
    assert!(items.iter().any(|i| i.name == "note-c.txt"));
    assert!(
        start.elapsed() >= super::MIN_REFRESH_INTERVAL - Duration::from_millis(50),
        "expected coalesced refresh to honor MIN_REFRESH_INTERVAL, elapsed {:?}",
        start.elapsed()
    );
    drop(handle);
}
