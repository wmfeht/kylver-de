// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use kylver_luau::ManifestSource;
use kylver_services::launcher::{
    FileIndex, FileIndexLimits, LauncherSnapshot, OpenWindowEntry, ProviderRegistry, RowSection,
    SearchContext, SearchFeatures, build_kylver_menu_tree, build_provider_registry_from_dirs,
};
use kylver_services::{DesktopApp, LauncherConfig, RecentFile, RecentFilesStatus};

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
    snap.open_windows = vec![OpenWindowEntry {
        window_id: 7,
        app_id: "firefox".to_owned(),
        title: "Docs Window".to_owned(),
        workspace_id: 1,
        focused: true,
        floating: false,
        fullscreen: false,
        icon_name: None,
        icon_path: None,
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
    let got: Vec<(&str, &str)> = rows
        .iter()
        .map(|r| (r.provider_id.as_str(), r.item_id.as_str()))
        .collect();
    assert_eq!(got, vec![("kylver.open-windows", "window.7")]);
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

#[test]
fn scope_restricted_prefix_plugin_does_not_execute_outside_declared_scopes() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let scoped = tmp.path().join("user.apps-only");
    std::fs::create_dir_all(&scoped).expect("mkdir");
    std::fs::write(
        scoped.join("manifest.toml"),
        "id = \"user.apps-only\"\nname = \"Apps Only\"\ngeneral_search = false\nscopes = [\"apps\"]\npredicates = [\"prefix:foo:\"]\n",
    )
    .expect("manifest");
    std::fs::write(
        scoped.join("init.luau"),
        "return {\n  query = function(req)\n    if req.scope ~= \"apps\" then\n      error(\"must not run outside apps scope\")\n    end\n    return {\n      rows = {{\n        id = \"apps-only.hit\",\n        kind = \"action\",\n        badge = \"none\",\n        icon = \"search\",\n        label = \"Scoped Hit: \" .. req.query,\n        detail = req.scope,\n        path = \"\",\n        score = 0,\n        section = \"extension\",\n        action = { kind = \"none\" },\n      }}\n    }\n  end\n}\n",
    )
    .expect("script");

    let registry = build_provider_registry_from_dirs(
        &[(tmp.path().to_path_buf(), ManifestSource::User)],
        BTreeSet::new(),
    );
    let snap = fixture_snapshot();

    for scope in ["root", "windows", "recent"] {
        let (rows, diag) = registry.search_with_diagnostics(&SearchContext::new(
            &snap,
            scope,
            "foo:bar",
            SearchFeatures::default(),
        ));
        assert!(
            diag.is_empty(),
            "plugin must not execute in out-of-scope `{scope}`: {diag:?}"
        );
        assert!(
            rows.is_empty(),
            "expected no rows in out-of-scope `{scope}`, got {rows:?}"
        );
    }

    let (rows, diag) = registry.search_with_diagnostics(&SearchContext::new(
        &snap,
        "apps",
        "foo:bar",
        SearchFeatures::default(),
    ));
    assert!(diag.is_empty(), "unexpected diagnostics: {diag:?}");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].item_id, "apps-only.hit");
}

#[test]
fn bundled_prefix_providers_work_from_non_root_scopes_without_leaking_general_search() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let registry = build_provider_registry_from_dirs(
        &[(repo_root.join("search_providers"), ManifestSource::Bundled)],
        BTreeSet::new(),
    );
    let mut snap = fixture_snapshot();
    snap.recent_files_status = RecentFilesStatus::Loaded;

    let win_rows = registry.search(&SearchContext::new(
        &snap,
        "apps",
        "@Docs",
        SearchFeatures::default(),
    ));
    assert!(
        win_rows.iter().any(|r| r.item_id == "window.7"),
        "expected `@` to find windows from `apps` scope: {win_rows:?}"
    );

    let file_rows = registry.search(&SearchContext::new(
        &snap,
        "apps",
        "/readme",
        SearchFeatures::default(),
    ));
    assert!(
        file_rows.iter().any(|r| r.label == "readme.md"),
        "expected `/` to search files from `apps` scope: {file_rows:?}"
    );

    let general_rows = registry.search(&SearchContext::new(
        &snap,
        "apps",
        "readme",
        SearchFeatures::default(),
    ));
    assert!(
        general_rows.iter().all(|r| r.section != RowSection::Recent),
        "unprefixed recent files must stay scoped to root/recent: {general_rows:?}"
    );
    let general_win_rows = registry.search(&SearchContext::new(
        &snap,
        "apps",
        "Docs",
        SearchFeatures::default(),
    ));
    assert!(
        general_win_rows
            .iter()
            .all(|r| r.section != RowSection::Windows),
        "unprefixed windows must stay scoped to root/windows: {general_win_rows:?}"
    );
}

#[test]
fn zero_max_recent_config_propagates_to_luau_and_suppresses_recent_rows() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let luau_registry = build_provider_registry_from_dirs(
        &[(repo_root.join("search_providers"), ManifestSource::Bundled)],
        BTreeSet::new(),
    );
    let builtin_registry = ProviderRegistry::default_built_in();

    let mut snap = fixture_snapshot();
    snap.recent_files_status = RecentFilesStatus::Loaded;
    let cfg = LauncherConfig {
        max_recent: 0,
        ..LauncherConfig::default()
    };

    for (label, registry) in [("luau", &luau_registry), ("builtin", &builtin_registry)] {
        let general = snap.search_with_registry(registry, "root", "readme", &cfg);
        assert!(
            general.iter().all(|r| r.section != RowSection::Recent),
            "{label}: expected no recent rows when cfg.max_recent == 0: {general:?}"
        );
        let slash = snap.search_with_registry(registry, "root", "/readme", &cfg);
        assert!(
            slash.iter().all(|r| r.section != RowSection::Recent),
            "{label}: expected no `/` recent fallback rows when cfg.max_recent == 0: {slash:?}"
        );
    }

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let probe = tmp.path().join("user.max-recent-probe");
    std::fs::create_dir_all(&probe).expect("mkdir");
    std::fs::write(
        probe.join("manifest.toml"),
        "id = \"user.max-recent-probe\"\nname = \"Probe\"\ngeneral_search = false\npredicates = [\"prefix:mr:\"]\n",
    )
    .expect("manifest");
    std::fs::write(
        probe.join("init.luau"),
        "return {\n  query = function(req)\n    return {\n      rows = {{\n        id = \"probe.mr\",\n        kind = \"action\",\n        badge = \"none\",\n        icon = \"search\",\n        label = tostring(req.features.max_recent),\n        detail = \"\",\n        path = \"\",\n        score = 0,\n        section = \"extension\",\n        action = { kind = \"none\" },\n      }}\n    }\n  end\n}\n",
    )
    .expect("script");

    let probe_registry = build_provider_registry_from_dirs(
        &[(tmp.path().to_path_buf(), ManifestSource::User)],
        BTreeSet::new(),
    );
    let rows = snap.search_with_registry(&probe_registry, "root", "mr:check", &cfg);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].label, "0");

    let mut disabled_snap = snap;
    disabled_snap.recent_files_status = RecentFilesStatus::Disabled;
    let nonzero_cfg = LauncherConfig {
        max_recent: 5,
        ..LauncherConfig::default()
    };
    let rows_disabled =
        disabled_snap.search_with_registry(&probe_registry, "root", "mr:check", &nonzero_cfg);
    assert_eq!(rows_disabled.len(), 1);
    assert_eq!(rows_disabled[0].label, "0");
}

#[test]
fn disabled_builtin_default_prefix_routes_return_empty_rows() {
    let registry = ProviderRegistry::default_built_in();
    let mut snap = fixture_snapshot();
    snap.apps.push(DesktopApp {
        id: "apps.docs".to_owned(),
        desktop_id: "docs".to_owned(),
        name: "Docs 2+2".to_owned(),
        generic_name: String::new(),
        comment: "Docs and math".to_owned(),
        exec: "docs".to_owned(),
        raw_exec: "docs".to_owned(),
        icon_name: "docs".to_owned(),
        icon_path: None,
        keywords: Vec::new(),
        categories: Vec::new(),
        terminal: false,
        prefers_non_default_gpu: false,
        startup_wm_class: None,
        badge: kylver_services::AppBadge::None,
        desktop_file: PathBuf::from("/usr/share/applications/docs.desktop"),
    });
    snap.menu_tree = build_kylver_menu_tree(&snap.apps, kylver_services::bundled_preset_names());

    let cases = [
        ("> foot", SearchFeatures::new(true, true, false)),
        ("@Docs", SearchFeatures::new(false, true, true)),
        ("= 2+2", SearchFeatures::new(true, false, true)),
    ];
    for (query, disabled_features) in cases {
        let enabled_rows = registry.search(&SearchContext::new(
            &snap,
            "root",
            query,
            SearchFeatures::new(true, true, true),
        ));
        assert!(
            !enabled_rows.is_empty(),
            "expected built-in rows when `{query}` feature is enabled"
        );

        let disabled_rows =
            registry.search(&SearchContext::new(&snap, "root", query, disabled_features));
        assert!(
            disabled_rows.is_empty(),
            "expected empty rows when `{query}` feature is disabled, got {disabled_rows:?}"
        );
    }
}

#[test]
fn dynamic_conflict_reports_disabled_when_builtin_feature_flag_is_off() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    for id in ["user.dyn-calc-a", "user.dyn-calc-b"] {
        let dir = tmp.path().join(id);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("manifest.toml"),
            format!("id = \"{id}\"\nname = \"{id}\"\ngeneral_search = true\nscopes = [\"*\"]\n"),
        )
        .expect("manifest");
        std::fs::write(
            dir.join("init.luau"),
            "return {\n  matches = function(req)\n    if req.query == '2+2' then return 'named:calculator.implicit' end\n    return nil\n  end,\n  query = function()\n    error('conflicting dynamic claimant must not execute')\n  end\n}\n",
        )
        .expect("script");
    }

    let registry = build_provider_registry_from_dirs(
        &[(tmp.path().to_path_buf(), ManifestSource::User)],
        BTreeSet::new(),
    );
    let snap = fixture_snapshot();
    let (rows, diag) = registry.search_with_diagnostics(&SearchContext::new(
        &snap,
        "root",
        "2+2",
        SearchFeatures::new(true, false, true),
    ));
    assert!(
        rows.is_empty() && diag.errors.is_empty(),
        "expected empty rows and no errors, got rows={rows:?}, errors={:?}",
        diag.errors
    );
    let summary: Vec<(&str, &kylver_services::ConflictFallback)> = diag
        .conflicts
        .iter()
        .map(|c| (c.predicate.as_str(), &c.fallback))
        .collect();
    assert_eq!(
        summary,
        vec![(
            "named:calculator.implicit",
            &kylver_services::ConflictFallback::Disabled
        )]
    );
}

fn fixture_snapshot_with_calc_app() -> LauncherSnapshot {
    let mut snap = fixture_snapshot();
    snap.apps.push(DesktopApp {
        id: "apps.calc22".to_owned(),
        desktop_id: "calc22".to_owned(),
        name: "Notes 2+2".to_owned(),
        generic_name: String::new(),
        comment: String::new(),
        exec: "true".to_owned(),
        raw_exec: "true".to_owned(),
        icon_name: "notes".to_owned(),
        icon_path: None,
        keywords: Vec::new(),
        categories: Vec::new(),
        terminal: false,
        prefers_non_default_gpu: false,
        startup_wm_class: None,
        badge: kylver_services::AppBadge::None,
        desktop_file: PathBuf::from("/usr/share/applications/calc22.desktop"),
    });
    snap.menu_tree = build_kylver_menu_tree(&snap.apps, kylver_services::bundled_preset_names());
    snap
}

#[test]
fn failing_additive_calculator_override_without_replaces_falls_back_to_builtin() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let dir = tmp.path().join("user.calc-broken");
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(
        dir.join("manifest.toml"),
        "id = \"user.calc-broken\"\nname = \"Broken Calc\"\ngeneral_search = true\nscopes = [\"*\"]\npredicates = [\"named:calculator.implicit\"]\n",
    )
    .expect("manifest");
    std::fs::write(
        dir.join("init.luau"),
        "return {\n  matches = function(req)\n    if req.query == '2+2' then return 'named:calculator.implicit' end\n    return nil\n  end,\n  query = function()\n    error('boom')\n  end\n}\n",
    )
    .expect("script");

    let registry = build_provider_registry_from_dirs(
        &[(tmp.path().to_path_buf(), ManifestSource::User)],
        BTreeSet::new(),
    );
    let snap = fixture_snapshot_with_calc_app();
    let (rows, diag) = registry.search_with_diagnostics(&SearchContext::new(
        &snap,
        "root",
        "2+2",
        SearchFeatures::default(),
    ));
    let calc_labels: Vec<&str> = rows
        .iter()
        .filter(|r| r.provider_id == "kylver.calculator")
        .map(|r| r.label.as_str())
        .collect();
    let error_ids: Vec<&str> = diag.errors.iter().map(|e| e.provider_id.as_str()).collect();
    assert_eq!(
        (
            calc_labels,
            rows.iter().any(|r| r.item_id == "apps.calc22"),
            error_ids,
        ),
        (vec!["4"], true, vec!["user.calc-broken"]),
        "unexpected rows={rows:?}"
    );
}

#[test]
fn dynamic_conflict_on_additive_calculator_merges_builtin_with_general_search() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    for id in ["user.dyn-calc-a", "user.dyn-calc-b"] {
        let dir = tmp.path().join(id);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("manifest.toml"),
            format!("id = \"{id}\"\nname = \"{id}\"\ngeneral_search = true\nscopes = [\"*\"]\n"),
        )
        .expect("manifest");
        std::fs::write(
            dir.join("init.luau"),
            "return {\n  matches = function(req)\n    if req.query == '2+2' then return 'named:calculator.implicit' end\n    return nil\n  end,\n  query = function()\n    error('conflicting dynamic claimant must not execute')\n  end\n}\n",
        )
        .expect("script");
    }

    let registry = build_provider_registry_from_dirs(
        &[(tmp.path().to_path_buf(), ManifestSource::User)],
        BTreeSet::new(),
    );
    let snap = fixture_snapshot_with_calc_app();
    let (rows, diag) = registry.search_with_diagnostics(&SearchContext::new(
        &snap,
        "root",
        "2+2",
        SearchFeatures::default(),
    ));
    let conflict_preds: Vec<&str> = diag
        .conflicts
        .iter()
        .map(|c| c.predicate.as_str())
        .collect();
    let has_calc = rows
        .iter()
        .any(|r| r.provider_id == "kylver.calculator" && r.label == "4");
    let has_app = rows.iter().any(|r| r.item_id == "apps.calc22");
    let has_claimant = rows
        .iter()
        .any(|r| r.provider_id.starts_with("user.dyn-calc-"));
    assert_eq!(
        (
            diag.errors.is_empty(),
            conflict_preds,
            has_calc,
            has_app,
            has_claimant,
        ),
        (true, vec!["named:calculator.implicit"], true, true, false),
        "unexpected rows={rows:?}, errors={:?}",
        diag.errors
    );
}
