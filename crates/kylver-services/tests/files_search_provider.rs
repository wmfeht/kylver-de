// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use kylver_luau::ManifestSource;
use kylver_services::launcher::file_index::{index_paths, refresh_search_indexes_for_directory};
use kylver_services::launcher::{
    FileIndex, FileIndexLimits, Frecency, LauncherSnapshot, RowSection, SearchContext,
    SearchFeatures, build_kylver_menu_tree, build_provider_registry_from_dirs,
};
use kylver_services::{
    DesktopApp, LauncherConfig, RecentFile, RecentFilesStatus, SearchEvent, SearchLimits,
};

fn fixture_snapshot() -> LauncherSnapshot {
    let app = DesktopApp {
        id: "apps.foot".to_owned(),
        desktop_id: "foot".to_owned(),
        name: "Foot".to_owned(),
        generic_name: "Terminal".to_owned(),
        comment: "Fast terminal".to_owned(),
        exec: "foot".to_owned(),
        raw_exec: "foot".to_owned(),
        icon_name: "foot".to_owned(),
        icon_path: None,
        keywords: vec!["shell".to_owned()],
        categories: vec!["System".to_owned()],
        terminal: false,
        prefers_non_default_gpu: false,
        startup_wm_class: None,
        badge: kylver_services::AppBadge::None,
        desktop_file: PathBuf::from("/usr/share/applications/foot.desktop"),
    };
    let mut snap = LauncherSnapshot::offline();
    snap.menu_tree = build_kylver_menu_tree(
        std::slice::from_ref(&app),
        kylver_services::bundled_preset_names(),
    );
    snap.apps = vec![app];
    snap.recent_files = vec![RecentFile {
        path: PathBuf::from("/tmp/readme.md"),
        name: "readme.md".to_owned(),
        parent_display: "/tmp".to_owned(),
        is_dir: false,
        modified_unix: 100,
        relative_time: "just now".to_owned(),
    }];
    snap
}

fn slice_first<'a>(text: &'a str, ranges: &[(usize, usize)]) -> &'a str {
    let &(s, e) = ranges.first().expect("expected non-empty highlight ranges");
    &text[s..e]
}

fn wait_for_file(
    rx: &std::sync::mpsc::Receiver<SearchEvent>,
    needle: &str,
) -> Vec<kylver_services::SearchItem> {
    while let Ok(SearchEvent::Results {
        items, indexing, ..
    }) = rx.recv_timeout(Duration::from_secs(5))
    {
        if !indexing && items.iter().any(|i| i.name == needle) {
            return items;
        }
    }
    panic!("timed out waiting for indexed file `{needle}`");
}

#[test]
fn native_files_provider_streams_and_refreshes_with_exact_highlights() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let root = tmp.path();
    let docs = root.join("trading");
    std::fs::create_dir_all(&docs).expect("mkdir");
    std::fs::write(docs.join("README.md"), "ok").expect("write");

    let registry = build_provider_registry_from_dirs(&[], BTreeSet::new());
    let (handle, rx) = index_paths(
        root.to_path_buf(),
        false,
        Frecency::default(),
        SearchLimits::default(),
    );
    let live_index = FileIndex::from_shared(
        Arc::clone(handle.shared_index()),
        Some(root.to_path_buf()),
        Frecency::default(),
    );

    let mut snap = fixture_snapshot();
    snap.recent_files.clear();
    snap.file_index = live_index;
    let cfg = LauncherConfig::default();

    handle.query("trading readme");
    let _ = wait_for_file(&rx, "README.md");
    let expected = snap.file_index.search("trading readme", 32);
    let rows = snap.search_with_registry(&registry, "root", "/trading readme", &cfg);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (
            rows[0].provider_id.as_str(),
            rows[0].label.as_str(),
            rows[0].score,
            slice_first(&rows[0].label, &rows[0].match_ranges),
            slice_first(&rows[0].detail, &rows[0].detail_match_ranges),
        ),
        (
            "kylver.files",
            "README.md",
            expected[0].score,
            "README",
            "trading"
        )
    );

    std::fs::write(docs.join("roadmap.md"), "next").expect("write refreshed file");
    refresh_search_indexes_for_directory(root);
    handle.query("trading roadmap");
    let _ = wait_for_file(&rx, "roadmap.md");

    let refreshed = snap.search_with_registry(&registry, "root", "/trading roadmap", &cfg);
    assert_eq!(refreshed.len(), 1);
    assert_eq!(
        (
            refreshed[0].provider_id.as_str(),
            refreshed[0].label.as_str(),
            slice_first(&refreshed[0].label, &refreshed[0].match_ranges),
            slice_first(&refreshed[0].detail, &refreshed[0].detail_match_ranges),
        ),
        ("kylver.files", "roadmap.md", "roadmap", "trading")
    );
}

#[test]
fn max_recent_zero_and_disabled_status_suppress_recents_but_keep_indexed_files() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::write(tmp.path().join("quarterly-report.txt"), "q4").expect("write");
    let indexed = FileIndex::scan_roots(
        &[tmp.path().to_path_buf()],
        Some(tmp.path()),
        &FileIndexLimits::default(),
    );
    let registry = build_provider_registry_from_dirs(&[], BTreeSet::new());

    let cases = [
        (RecentFilesStatus::Disabled, SearchFeatures::default()),
        (
            RecentFilesStatus::Loaded,
            SearchFeatures::default().with_max_recent(0),
        ),
    ];
    for (status, features) in cases {
        let mut empty_snap = fixture_snapshot();
        empty_snap.recent_files_status = status;
        empty_snap.file_index = FileIndex::empty();

        let general = registry.search(&SearchContext::new(&empty_snap, "root", "readme", features));
        let slash_fallback = registry.search(&SearchContext::new(
            &empty_snap,
            "root",
            "/readme",
            features,
        ));
        assert!(
            general.iter().all(|r| r.section != RowSection::Recent) && slash_fallback.is_empty()
        );

        let mut indexed_snap = empty_snap;
        indexed_snap.file_index = indexed.clone();
        let slash_indexed = registry.search(&SearchContext::new(
            &indexed_snap,
            "root",
            "/quarterly",
            features,
        ));
        assert!(
            slash_indexed
                .iter()
                .any(|r| r.provider_id == "kylver.files" && r.label == "quarterly-report.txt")
        );
    }
}

#[test]
fn disabling_files_provider_suppresses_slash_and_recent_search_and_allows_user_override() {
    let snap = fixture_snapshot();
    let cfg = LauncherConfig::default();
    let disabled = BTreeSet::from(["kylver.files".to_owned()]);
    let disabled_registry = build_provider_registry_from_dirs(&[], disabled);
    assert!(
        snap.search_with_registry(&disabled_registry, "root", "/readme", &cfg)
            .is_empty()
    );
    assert!(
        snap.search_with_registry(&disabled_registry, "root", "readme", &cfg)
            .iter()
            .all(|r| r.section != RowSection::Recent)
    );

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let user_files = tmp.path().join("kylver.files");
    std::fs::create_dir_all(&user_files).expect("mkdir");
    std::fs::write(
        user_files.join("manifest.toml"),
        "id = \"kylver.files\"\nname = \"Custom Files\"\npredicates = [\"prefix:/\"]\nreplaces = [\"kylver.recent-files\"]\ncapabilities = [\"files\"]\n",
    )
    .expect("manifest");
    std::fs::write(
        user_files.join("init.luau"),
        "return { query = function() return { rows = { { id = 'custom.file', label = 'Override File', score = 0, action = { kind = 'none' } } } } end }\n",
    )
    .expect("script");

    let override_registry = build_provider_registry_from_dirs(
        &[(tmp.path().to_path_buf(), ManifestSource::User)],
        BTreeSet::new(),
    );
    assert!(override_registry.diagnostics().conflicts.is_empty());
    let rows = snap.search_with_registry(&override_registry, "root", "/anything", &cfg);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].provider_id.as_str(), rows[0].item_id.as_str()),
        ("kylver.files", "custom.file")
    );
}

#[test]
fn conflicting_user_plugins_on_slash_prefix_fall_back_to_builtin_recent_files() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    for id in ["user.files-a", "user.files-b"] {
        let dir = tmp.path().join(id);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("manifest.toml"),
            format!("id = \"{id}\"\nname = \"{id}\"\npredicates = [\"prefix:/\"]\n"),
        )
        .expect("manifest");
        std::fs::write(
            dir.join("init.luau"),
            format!("return {{ query = function() error('must not execute {id}') end }}\n"),
        )
        .expect("script");
    }

    let registry = build_provider_registry_from_dirs(
        &[(tmp.path().to_path_buf(), ManifestSource::User)],
        BTreeSet::new(),
    );
    assert_eq!(registry.diagnostics().conflicts.len(), 1);
    let snap = fixture_snapshot();
    let (rows, diag) = registry.search_with_diagnostics(&SearchContext::new(
        &snap,
        "root",
        "/readme",
        SearchFeatures::default(),
    ));
    assert!(diag.errors.is_empty(), "claimants must not run: {diag:?}");
    assert!(rows.iter().any(|r| r.label == "readme.md"));
}
