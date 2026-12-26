// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use kylver_luau::ManifestSource;
use kylver_services::launcher::{
    FileIndex, FileIndexLimits, LauncherSnapshot, OpenWindowEntry, ProviderRegistry, RowSection,
    SearchContext, SearchFeatures, build_kylver_menu_tree, build_provider_registry_from_dirs,
};
use kylver_services::{DesktopApp, RecentFile, RecentFilesStatus};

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
    snap.open_windows = vec![OpenWindowEntry {
        window_id: 7,
        app_id: "firefox".to_owned(),
        title: "Docs Window".to_owned(),
        workspace_id: 1,
        focused: true,
        floating: false,
        fullscreen: false,
    }];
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

#[test]
fn disabling_user_replacement_plugin_leaves_builtin_default_enabled() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let user_win = tmp.path().join("user.custom-windows");
    std::fs::create_dir_all(&user_win).expect("mkdir");
    std::fs::write(
        user_win.join("manifest.toml"),
        "id = \"user.custom-windows\"\nname = \"User Windows\"\nreplaces = [\"kylver.open-windows\"]\npredicates = [\"prefix:@\"]\ncapabilities = [\"windows\"]\n",
    )
    .expect("manifest");
    std::fs::write(
        user_win.join("init.luau"),
        "return { query = function() error(\"disabled user plugin must not run\") end }\n",
    )
    .expect("script");

    let disabled = BTreeSet::from(["user.custom-windows".to_owned()]);
    let registry = build_provider_registry_from_dirs(
        &[(tmp.path().to_path_buf(), ManifestSource::User)],
        disabled,
    );
    let snap = fixture_snapshot();
    let (rows, diag) = registry.search_with_diagnostics(&SearchContext::new(
        &snap,
        "root",
        "@Docs",
        SearchFeatures::default(),
    ));
    assert!(diag.is_empty(), "unexpected diagnostics: {diag:?}");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].provider_id, "kylver.open-windows");
    assert_eq!(rows[0].item_id, "window.7");
}

#[test]
fn disabled_recent_files_keeps_slash_file_index_search_in_luau_and_builtin() {
    let index_tmp = tempfile::TempDir::new().expect("tempdir");
    let target_file = index_tmp.path().join("quarterly-report.txt");
    std::fs::write(&target_file, "report").expect("write indexed file");
    let file_index = FileIndex::scan_roots(
        std::slice::from_ref(&index_tmp.path().to_path_buf()),
        None,
        &FileIndexLimits::default(),
    );

    let mut snap = fixture_snapshot();
    snap.recent_files_status = RecentFilesStatus::Disabled;
    snap.file_index = file_index;

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let luau_registry = build_provider_registry_from_dirs(
        &[(repo_root.join("search_providers"), ManifestSource::Bundled)],
        BTreeSet::new(),
    );
    let builtin_registry = ProviderRegistry::default_built_in();

    for (label, registry) in [("luau", &luau_registry), ("builtin", &builtin_registry)] {
        let indexed_rows = registry.search(&SearchContext::new(
            &snap,
            "root",
            "/quarterly",
            SearchFeatures::default(),
        ));
        assert!(
            indexed_rows
                .iter()
                .any(|r| r.label.contains("quarterly-report.txt")),
            "{label}: expected `/` indexed file match when recent files are disabled: {indexed_rows:?}"
        );

        let recent_rows = registry.search(&SearchContext::new(
            &snap,
            "root",
            "readme",
            SearchFeatures::default(),
        ));
        assert!(
            recent_rows.iter().all(|r| r.section != RowSection::Recent),
            "{label}: expected recent files suppressed when disabled: {recent_rows:?}"
        );
    }
}

#[test]
fn plugin_load_errors_are_recorded_sanitized_in_registry_diagnostics() {
    let tmp = tempfile::TempDir::new().expect("tempdir");

    let bad_toml = tmp.path().join("broken-toml-plugin");
    std::fs::create_dir_all(&bad_toml).expect("mkdir");
    std::fs::write(bad_toml.join("manifest.toml"), "id = [not valid toml").expect("manifest");

    let dup_a = tmp.path().join("dup-a");
    let dup_b = tmp.path().join("dup-b");
    for dir in [&dup_a, &dup_b] {
        std::fs::create_dir_all(dir).expect("mkdir");
        std::fs::write(
            dir.join("manifest.toml"),
            "id = \"user.dup\"\nname = \"Dup\"\npredicates = [\"prefix:dp:\"]\n",
        )
        .expect("manifest");
        std::fs::write(
            dir.join("init.luau"),
            "return { query = function() return { rows = {} } end }\n",
        )
        .expect("script");
    }

    let tmp_path_str = tmp.path().to_string_lossy().into_owned();
    let mut registry = build_provider_registry_from_dirs(
        &[(tmp.path().to_path_buf(), ManifestSource::User)],
        BTreeSet::new(),
    );

    let errors = &registry.diagnostics().errors;
    assert!(
        errors.iter().any(|e| e.provider_id == "broken-toml-plugin"),
        "expected invalid manifest.toml error keyed by dir name: {errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|e| e.provider_id == "user.dup" && e.message.contains("duplicate")),
        "expected duplicate provider id error keyed by plugin id: {errors:?}"
    );
    for err in errors {
        assert!(
            !err.provider_id.contains(&tmp_path_str) && !err.message.contains(&tmp_path_str),
            "load error diagnostic must not leak absolute directory path: {err:?}"
        );
    }

    registry.set_disabled_ids(BTreeSet::from(["user.unrelated".to_owned()]));
    assert_eq!(
        registry.diagnostics().errors.len(),
        2,
        "load errors must survive registry re-resolution"
    );
}
