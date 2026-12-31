// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use kylver_luau::{ManifestSource, NormalizedPredicate, SearchProviderPlugin};
use kylver_services::launcher::{
    ConflictFallback, DisplayRow, FileIndex, FileIndexLimits, LauncherActionKind, LauncherSnapshot,
    LuauSearchProvider, MenuKind, OpenWindowEntry, ProviderRegistry, RowSection, SearchContext,
    SearchFeatures, SearchProvider, build_kylver_menu_tree, build_provider_registry_from_dirs,
};
use kylver_services::{DesktopApp, LauncherConfig, RecentFile};

struct CountingProvider {
    id: &'static str,
    priority: u16,
    predicates: Vec<NormalizedPredicate>,
    built_in: bool,
    exclusive: bool,
    label: &'static str,
    calls: Arc<AtomicUsize>,
    fail: Option<&'static str>,
}

impl CountingProvider {
    fn new(id: &'static str, priority: u16, label: &'static str) -> Self {
        Self {
            id,
            priority,
            predicates: Vec::new(),
            built_in: false,
            exclusive: false,
            label,
            calls: Arc::new(AtomicUsize::new(0)),
            fail: None,
        }
    }

    fn with_prefix(mut self, prefix: &str) -> Self {
        self.predicates
            .push(NormalizedPredicate::prefix(prefix).expect("valid prefix"));
        self
    }

    fn with_named(mut self, name: &str) -> Self {
        self.predicates
            .push(NormalizedPredicate::named(name).expect("valid named"));
        self
    }

    fn exclusive(mut self) -> Self {
        self.exclusive = true;
        self
    }

    fn failing(mut self, msg: &'static str) -> Self {
        self.fail = Some(msg);
        self
    }
}

impl SearchProvider for CountingProvider {
    fn id(&self) -> &str {
        self.id
    }

    fn priority(&self) -> u16 {
        self.priority
    }

    fn is_built_in(&self) -> bool {
        self.built_in
    }

    fn predicates(&self) -> Vec<NormalizedPredicate> {
        self.predicates.clone()
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        if self.predicates.is_empty() {
            return true;
        }
        self.predicates.iter().any(|p| match p.kind {
            kylver_luau::PredicateKind::Prefix => ctx.trimmed_query.starts_with(p.value.as_str()),
            kylver_luau::PredicateKind::Named => ctx.trimmed_query.contains(p.value.as_str()),
        })
    }

    fn is_exclusive(&self, ctx: &SearchContext<'_>) -> bool {
        self.exclusive && self.handles_query(ctx)
    }

    fn query(&self, _ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        vec![DisplayRow {
            provider_id: self.id.to_owned(),
            item_id: format!("row.{}", self.id),
            kind: MenuKind::Action,
            badge: kylver_services::AppBadge::None,
            icon: "search".to_owned(),
            app_icon: String::new(),
            icon_path: None,
            app_id: String::new(),
            label: self.label.to_owned(),
            original_label: self.label.to_owned(),
            icon_override: None,
            color_override: None,
            target: String::new(),
            detail: String::new(),
            path: String::new(),
            child_count: 0,
            action_kind: LauncherActionKind::None,
            pinned: false,
            score: 0,
            section: RowSection::Extension,
            match_ranges: Vec::new(),
            detail_match_ranges: Vec::new(),
            last_launched: None,
        }]
    }

    fn query_checked(
        &self,
        ctx: &SearchContext<'_>,
        predicate: Option<&NormalizedPredicate>,
    ) -> Result<Vec<DisplayRow>, String> {
        if let Some(msg) = self.fail {
            self.calls.fetch_add(1, Ordering::Relaxed);
            return Err(msg.to_owned());
        }
        Ok(self.query_with_predicate(ctx, predicate))
    }
}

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

fn assert_conflict_unrelated_queries(registry: &ProviderRegistry, snap: &LauncherSnapshot) {
    let features = SearchFeatures::default();
    let calc = registry.search(&SearchContext::new(snap, "root", "= 2+2", features));
    let cmd = registry.search(&SearchContext::new(snap, "root", "> echo hi", features));
    let files = registry.search(&SearchContext::new(snap, "root", "/readme", features));
    let general = registry.search(&SearchContext::new(snap, "root", "foot", features));
    assert_eq!(
        (
            calc[0].label.as_str(),
            cmd.iter().any(|r| r.item_id == "cmd.run"),
            files.iter().any(|r| r.label == "readme.md"),
            general.iter().any(|r| r.item_id == "apps.foot"),
        ),
        ("4", true, true, true)
    );
}

#[test]
fn two_plugins_claiming_at_prefix_fail_deterministically_regardless_of_priority_or_order() {
    let snap = fixture_snapshot();
    for (first_prio, second_prio, reverse) in [(1, 900, false), (900, 1, true)] {
        let mut registry = ProviderRegistry::default_built_in();
        let a = CountingProvider::new("user.alpha", first_prio, "Alpha").with_prefix("@");
        let b = CountingProvider::new("user.beta", second_prio, "Beta").with_prefix("@");
        let a_calls = Arc::clone(&a.calls);
        let b_calls = Arc::clone(&b.calls);
        if reverse {
            registry.register(Arc::new(b));
            registry.register(Arc::new(a));
        } else {
            registry.register(Arc::new(a));
            registry.register(Arc::new(b));
        }
        let conflict = &registry.diagnostics().conflicts[0];
        assert_eq!(
            (
                &conflict.predicate[..],
                &conflict.provider_ids,
                &conflict.fallback
            ),
            (
                "prefix:@",
                &vec!["user.alpha".to_owned(), "user.beta".to_owned()],
                &ConflictFallback::BuiltIn {
                    provider_id: "kylver.open-windows".to_owned()
                }
            )
        );
        let rows = registry.search(&SearchContext::new(
            &snap,
            "root",
            "@Docs",
            SearchFeatures::default(),
        ));
        assert_eq!(
            rows.iter().map(|r| r.item_id.as_str()).collect::<Vec<_>>(),
            vec!["window.7"]
        );
        assert_eq!(
            (
                a_calls.load(Ordering::Relaxed),
                b_calls.load(Ordering::Relaxed)
            ),
            (0, 0)
        );
        assert_conflict_unrelated_queries(&registry, &snap);
    }
}

fn assert_luau_alias_collision(snap: &LauncherSnapshot) {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let markers = [
        ("user.one", r#"predicates = ["prefix:bm:"]"#),
        ("user.two", r#"predicates = ["prefix:bm:"]"#),
        (
            "user.three",
            r#"predicates = [{ prefix = "other:", aliases = ["bm:"] }]"#,
        ),
    ];
    for (id, preds) in markers {
        let dir = tmp.path().join(id);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("manifest.toml"),
            format!("id = \"{id}\"\nname = \"{id}\"\n{preds}\n"),
        )
        .expect("manifest");
        std::fs::write(
            dir.join("init.luau"),
            format!("return {{ query = function() error('must not execute {id}') end }}\n"),
        )
        .expect("script");
    }

    let alias_registry = build_provider_registry_from_dirs(
        &[(tmp.path().to_path_buf(), ManifestSource::User)],
        BTreeSet::new(),
    );
    let alias_conflict = alias_registry
        .diagnostics()
        .conflicts
        .iter()
        .find(|c| c.predicate == "prefix:bm:")
        .expect("alias collision conflict on prefix:bm:");
    assert_eq!(
        (&alias_conflict.provider_ids, &alias_conflict.fallback),
        (
            &vec![
                "user.one".to_owned(),
                "user.three".to_owned(),
                "user.two".to_owned(),
            ],
            &ConflictFallback::LiteralSearch,
        )
    );
    let (alias_rows, alias_diag) = alias_registry.search_with_diagnostics(&SearchContext::new(
        snap,
        "root",
        "bm:foot",
        SearchFeatures::default(),
    ));
    assert!(
        alias_diag.errors.is_empty(),
        "conflicting alias claimants must not execute: {:?}",
        alias_diag.errors
    );
    assert!(
        !alias_rows
            .iter()
            .any(|r| r.provider_id.starts_with("user."))
    );
    assert!(!alias_conflict.summary.contains("bm:foot"));
}

#[test]
fn three_claimants_alias_collisions_custom_only_and_resolution_recovery() {
    let snap = fixture_snapshot();
    assert_luau_alias_collision(&snap);

    let mut registry = ProviderRegistry::default_built_in();
    let p1 = CountingProvider::new("user.one", 10, "One").with_prefix("bm:");
    let p2 = CountingProvider::new("user.two", 20, "Two").with_prefix("bm:");
    let p3 = CountingProvider::new("user.three", 5, "Three").with_prefix("bm:");
    let c1 = Arc::clone(&p1.calls);
    let c2 = Arc::clone(&p2.calls);
    let c3 = Arc::clone(&p3.calls);

    registry.register(Arc::new(p1));
    registry.register(Arc::new(p2));
    registry.register(Arc::new(p3));

    let conflict = &registry.diagnostics().conflicts[0];
    assert_eq!(
        (
            &conflict.predicate[..],
            &conflict.provider_ids,
            &conflict.fallback
        ),
        (
            "prefix:bm:",
            &vec![
                "user.one".to_owned(),
                "user.three".to_owned(),
                "user.two".to_owned()
            ],
            &ConflictFallback::LiteralSearch
        )
    );

    let rows = registry.search(&SearchContext::new(
        &snap,
        "root",
        "bm:foot",
        SearchFeatures::default(),
    ));
    assert_eq!(
        (
            !rows.iter().any(|r| r.item_id.starts_with("row.user.")),
            c1.load(Ordering::Relaxed),
            c2.load(Ordering::Relaxed),
            c3.load(Ordering::Relaxed),
            !conflict.summary.contains("bm:foot"),
        ),
        (true, 0, 0, 0, true)
    );

    assert!(registry.unregister("user.one") && registry.unregister("user.three"));
    assert!(registry.diagnostics().conflicts.is_empty());
    let survivor_rows = registry.search(&SearchContext::new(
        &snap,
        "root",
        "bm:docs",
        SearchFeatures::default(),
    ));
    assert_eq!(
        survivor_rows
            .iter()
            .map(|r| r.item_id.as_str())
            .collect::<Vec<_>>(),
        vec!["row.user.two"]
    );
    assert_eq!(c2.load(Ordering::Relaxed), 1);
}

#[test]
fn disabled_default_stays_disabled_and_dynamic_ambiguity_falls_back() {
    let snap = fixture_snapshot();
    let mut disabled = BTreeSet::new();
    disabled.insert("kylver.open-windows".to_owned());

    let mut registry = ProviderRegistry::default_built_in();
    registry.set_disabled_ids(disabled);
    registry.register(Arc::new(
        CountingProvider::new("user.win-a", 1, "Win A").with_prefix("@"),
    ));
    registry.register(Arc::new(
        CountingProvider::new("user.win-b", 2, "Win B").with_prefix("@"),
    ));

    let conflict = &registry.diagnostics().conflicts[0];
    assert_eq!(conflict.fallback, ConflictFallback::Disabled);
    let rows = registry.search(&SearchContext::new(
        &snap,
        "root",
        "@Docs",
        SearchFeatures::default(),
    ));
    assert!(rows.is_empty(), "disabled built-in must stay disabled");

    // Dynamic exclusive ambiguity (no shared static prefix)
    let mut dyn_reg = ProviderRegistry::default_built_in();
    let d1 = CountingProvider::new("user.dyn-a", 1, "Dyn A")
        .with_named("dyn.a")
        .exclusive();
    let d2 = CountingProvider::new("user.dyn-b", 2, "Dyn B")
        .with_named("dyn.b")
        .exclusive();
    let d1_calls = Arc::clone(&d1.calls);
    let d2_calls = Arc::clone(&d2.calls);
    dyn_reg.register(Arc::new(d1));
    dyn_reg.register(Arc::new(d2));
    let ctx = SearchContext::new(&snap, "root", "dyn.a dyn.b foot", SearchFeatures::default());
    let (rows, diag) = dyn_reg.search_with_diagnostics(&ctx);
    assert!(!diag.conflicts.is_empty() && !rows.iter().any(|r| r.item_id.starts_with("row.user.")));
    assert_eq!(
        (
            d1_calls.load(Ordering::Relaxed),
            d2_calls.load(Ordering::Relaxed)
        ),
        (0, 0)
    );
}

#[test]
fn failing_override_isolates_error_and_falls_back_to_built_in_default() {
    let snap = fixture_snapshot();
    let mut registry = ProviderRegistry::default_built_in();
    let bad = CountingProvider::new("user.bad-win", 5, "Bad")
        .with_prefix("@")
        .failing("boom secret-query");
    registry.register(Arc::new(bad));

    let ctx = SearchContext::new(&snap, "root", "@secret-query", SearchFeatures::default());
    let (rows, diag) = registry.search_with_diagnostics(&ctx);
    assert_eq!(
        (
            diag.errors.len(),
            diag.errors[0].provider_id.as_str(),
            !diag.errors[0].message.contains("secret-query"),
            rows.is_empty() || rows.iter().all(|r| r.provider_id == "kylver.open-windows"),
        ),
        (1, "user.bad-win", true, true)
    );

    let ctx_match = SearchContext::new(&snap, "root", "@Docs", SearchFeatures::default());
    let (match_rows, _) = registry.search_with_diagnostics(&ctx_match);
    assert_eq!(match_rows.len(), 1);
    assert_eq!(match_rows[0].item_id, "window.7");
}

#[test]
fn bundled_luau_providers_replace_defaults_without_conflict() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let bundled = repo_root.join("search_providers");
    let registry =
        build_provider_registry_from_dirs(&[(bundled, ManifestSource::Bundled)], BTreeSet::new());
    assert!(registry.diagnostics().conflicts.is_empty());
    let effective_ids: Vec<&str> = registry.providers().iter().map(|p| p.id()).collect();
    assert!(!effective_ids.contains(&"kylver.open-windows"));
    assert!(!effective_ids.contains(&"kylver.recent-files"));
    assert_eq!(effective_ids.len(), 6);

    let snap = fixture_snapshot();
    let cfg = LauncherConfig::default();

    for q in ["foot", "Docs", "readme", "Launcher"] {
        let rows = snap.search_with_registry(&registry, "root", q, &cfg);
        let mut seen = BTreeSet::new();
        for row in &rows {
            assert!(
                seen.insert(row.item_id.clone()),
                "duplicate item_id `{}` returned for general search `{q}`: {rows:?}",
                row.item_id
            );
        }
    }

    let win = snap.search_with_registry(&registry, "root", "@Docs", &cfg);
    assert_eq!(win.len(), 1);
    assert_eq!(win[0].provider_id, "kylver.windows");
    assert_eq!(win[0].item_id, "window.7");

    let calc = snap.search_with_registry(&registry, "root", "= 2+2", &cfg);
    assert_eq!(calc.len(), 1);
    assert_eq!(calc[0].provider_id, "kylver.calculator");
    assert_eq!(calc[0].label, "4");

    let cmd = snap.search_with_registry(&registry, "root", "> ls", &cfg);
    assert!(cmd.iter().any(|r| r.provider_id == "kylver.command-runner"));

    let files = snap.search_with_registry(&registry, "root", "/readme", &cfg);
    assert!(files.iter().any(|r| r.provider_id == "kylver.files"));
    let files_provider = registry
        .providers()
        .iter()
        .find(|p| p.id() == "kylver.files")
        .expect("native rust kylver.files provider");
    assert!(
        !files_provider.is_async(),
        "kylver.files must run natively in Rust without the async Luau worker"
    );
}

#[test]
fn disabling_bundled_luau_provider_suppresses_replaced_rust_default() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let bundled = repo_root.join("search_providers");
    let mut disabled = BTreeSet::new();
    disabled.insert("kylver.windows".to_owned());
    let registry =
        build_provider_registry_from_dirs(&[(bundled, ManifestSource::Bundled)], disabled);
    let snap = fixture_snapshot();
    let cfg = LauncherConfig::default();
    assert!(
        snap.search_with_registry(&registry, "root", "@Docs", &cfg)
            .is_empty()
    );
    let general = snap.search_with_registry(&registry, "root", "Docs", &cfg);
    assert!(
        !general
            .iter()
            .any(|r| r.item_id == "window.7" || r.provider_id == "kylver.open-windows"),
        "replaced window default must stay suppressed when kylver.windows is disabled: {general:?}"
    );
}

#[test]
fn general_search_respects_feature_flags_and_disabled_error_fallback() {
    let snap = fixture_snapshot();
    let mut registry = ProviderRegistry::default_built_in();
    let replacement = CountingProvider::new("user.win-repl", 20, "Win").failing("boom secret-body");
    registry.register(Arc::new(replacement));

    let ctx_disabled = SearchContext::new(
        &snap,
        "root",
        "Docs",
        SearchFeatures::new(false, true, true),
    );
    let (rows, _) = registry.search_with_diagnostics(&ctx_disabled);
    assert!(!rows.iter().any(|r| r.item_id == "window.7"));

    let mut disabled_reg = ProviderRegistry::default_built_in();
    let mut disabled = BTreeSet::new();
    disabled.insert("kylver.open-windows".to_owned());
    disabled_reg.set_disabled_ids(disabled);
    let (rows_fallback, _) = disabled_reg.search_with_diagnostics(&SearchContext::new(
        &snap,
        "root",
        "Docs",
        SearchFeatures::new(true, true, true),
    ));
    assert!(!rows_fallback.iter().any(|r| r.item_id == "window.7"));
}

#[test]
fn luau_dynamic_predicate_conflicts_detected_before_execution() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    for (id, pred) in [
        ("user.dyn-luau-a", "named:calculator.implicit"),
        ("user.dyn-luau-b", "named:calculator.implicit"),
    ] {
        let dir = tmp.path().join(id);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("manifest.toml"),
            format!("id = \"{id}\"\nname = \"{id}\"\ngeneral_search = true\nscopes = [\"*\"]\n"),
        )
        .expect("manifest");
        std::fs::write(
            dir.join("init.luau"),
            format!(
                "return {{\n  matches = function(req)\n    if string.find(req.query, 'MAGIC') ~= nil then return '{pred}' end\n    return nil\n  end,\n  query = function()\n    error('must not execute conflicting dynamic claimant')\n  end\n}}\n"
            ),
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
        "MAGIC",
        SearchFeatures::default(),
    ));
    assert!(
        diag.errors.is_empty(),
        "conflicting claimants must not run: {:?}",
        diag.errors
    );
    assert_eq!(diag.conflicts.len(), 1);
    let conflict = &diag.conflicts[0];
    assert_eq!(
        (
            conflict.predicate.as_str(),
            &conflict.provider_ids,
            rows.iter()
                .any(|r| r.provider_id.starts_with("user.dyn-luau-")),
        ),
        (
            "named:calculator.implicit",
            &vec!["user.dyn-luau-a".to_owned(), "user.dyn-luau-b".to_owned()],
            false,
        )
    );
}

#[test]
fn same_id_user_override_replaces_bundled_without_conflict() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let user_win = tmp.path().join("kylver.windows");
    std::fs::create_dir_all(&user_win).expect("mkdir");
    std::fs::write(
        user_win.join("manifest.toml"),
        "id = \"kylver.windows\"\nname = \"Custom Windows\"\npredicates = [\"prefix:@\"]\ncapabilities = [\"windows\"]\n",
    )
    .expect("manifest");
    std::fs::write(
        user_win.join("init.luau"),
        "return { query = function() return { rows = { { id = 'custom.win', label = 'Override Window', score = 0, action = { kind = 'none' } } } } end }\n",
    )
    .expect("script");

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let registry = build_provider_registry_from_dirs(
        &[
            (repo_root.join("search_providers"), ManifestSource::Bundled),
            (tmp.path().to_path_buf(), ManifestSource::User),
        ],
        BTreeSet::new(),
    );
    assert!(registry.diagnostics().conflicts.is_empty());

    let snap = fixture_snapshot();
    let rows =
        snap.search_with_registry(&registry, "root", "@anything", &LauncherConfig::default());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].item_id, "custom.win");

    // Verify plugin can also be loaded standalone as LuauSearchProvider
    let plugin =
        SearchProviderPlugin::load_from_dir(&user_win, ManifestSource::User).expect("load");
    let _ = LuauSearchProvider::new(plugin);
}

#[test]
fn bounded_file_index_skips_hidden_symlinks_and_respects_limits() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let root = tmp.path();
    let outside = tempfile::TempDir::new().expect("outside tempdir");
    std::fs::write(outside.path().join("escaped.txt"), "skip").expect("write");
    std::fs::write(root.join("visible.txt"), "ok").expect("write");
    std::fs::write(root.join(".hidden.txt"), "skip").expect("write");
    std::fs::create_dir_all(root.join(".git")).expect("mkdir");
    std::fs::write(root.join(".git/config"), "skip").expect("write");
    std::os::unix::fs::symlink(outside.path(), root.join("sym_dir")).expect("symlink");

    let index = FileIndex::scan_roots(
        &[root.to_path_buf()],
        Some(root),
        &FileIndexLimits {
            max_entries: 10,
            max_depth: 3,
            budget: Duration::from_secs(2),
        },
    );
    let entries = index.entries();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"visible.txt"), "got {names:?}");
    assert!(!names.contains(&".hidden.txt"), "got {names:?}");
    assert!(!names.contains(&"config"), "got {names:?}");
    assert!(!names.contains(&"escaped.txt"), "got {names:?}");

    let hits = index.search("vis", 8);
    assert_eq!(
        hits.iter()
            .map(|h| h.file.name.as_str())
            .collect::<Vec<_>>(),
        vec!["visible.txt"]
    );
}

#[test]
fn bundled_luau_implicit_calculator_ranks_first_without_suppressing_general_search() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let bundled = repo_root.join("search_providers");
    let registry =
        build_provider_registry_from_dirs(&[(bundled, ManifestSource::Bundled)], BTreeSet::new());

    let mut snap = fixture_snapshot();
    let math_app = DesktopApp {
        id: "apps.math".to_owned(),
        desktop_id: "math".to_owned(),
        name: "Notes 2+2".to_owned(),
        generic_name: "Calculator 2^10 + 48".to_owned(),
        comment: String::new(),
        exec: "math".to_owned(),
        raw_exec: "math".to_owned(),
        icon_name: "math".to_owned(),
        icon_path: None,
        keywords: Vec::new(),
        categories: Vec::new(),
        terminal: false,
        prefers_non_default_gpu: false,
        startup_wm_class: None,
        badge: kylver_services::AppBadge::None,
        desktop_file: PathBuf::from("/usr/share/applications/math.desktop"),
    };
    snap.apps.push(math_app);
    snap.menu_tree = build_kylver_menu_tree(&snap.apps, kylver_services::bundled_preset_names());
    let cfg = LauncherConfig::default();

    let rows_simple = snap.search_with_registry(&registry, "root", "2+2", &cfg);
    assert_eq!(rows_simple[0].provider_id, "kylver.calculator");
    assert_eq!(rows_simple[0].label, "4");
    assert!(
        rows_simple.iter().any(|r| r.item_id == "apps.math"),
        "implicit calculator query must not suppress matching apps: {rows_simple:?}"
    );

    let rows_power = snap.search_with_registry(&registry, "root", "2^10 + 48", &cfg);
    assert_eq!(rows_power[0].provider_id, "kylver.calculator");
    assert_eq!(rows_power[0].label, "1072");
    assert!(
        rows_power.iter().any(|r| r.item_id == "apps.math"),
        "implicit power query must not suppress matching general results: {rows_power:?}"
    );
}

#[test]
fn opt_in_plugin_disabled_by_default_does_not_disable_replaced_built_in() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let dir = tmp.path().join("user.opt-in-win");
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(
        dir.join("manifest.toml"),
        "id = \"user.opt-in-win\"\nname = \"Opt-in Windows\"\nenabled_by_default = false\nreplaces = [\"kylver.open-windows\"]\npredicates = [\"prefix:@\"]\ncapabilities = [\"windows\"]\n",
    )
    .expect("manifest");
    std::fs::write(
        dir.join("init.luau"),
        "return { query = function() error('disabled opt-in plugin must not execute') end }\n",
    )
    .expect("script");

    let registry = build_provider_registry_from_dirs(
        &[(tmp.path().to_path_buf(), ManifestSource::User)],
        BTreeSet::new(),
    );
    assert!(registry.diagnostics().conflicts.is_empty());

    let snap = fixture_snapshot();
    let cfg = LauncherConfig::default();
    let rows = snap.search_with_registry(&registry, "root", "@Docs", &cfg);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].provider_id, "kylver.open-windows");
    assert_eq!(rows[0].item_id, "window.7");
}

#[test]
fn luau_provider_receives_context_query_generation() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let dir = tmp.path().join("user.gen-echo");
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(
        dir.join("manifest.toml"),
        "id = \"user.gen-echo\"\nname = \"Gen Echo\"\npredicates = [\"prefix:gen:\"]\n",
    )
    .expect("manifest");
    std::fs::write(
        dir.join("init.luau"),
        "return { query = function(req) return { rows = { { id = 'gen.row', label = tostring(req.generation), score = 0, action = { kind = 'none' } } } } end }\n",
    )
    .expect("script");

    let registry = build_provider_registry_from_dirs(
        &[(tmp.path().to_path_buf(), ManifestSource::User)],
        BTreeSet::new(),
    );
    let snap = fixture_snapshot();
    let ctx = SearchContext::new(&snap, "root", "gen:test", SearchFeatures::default())
        .with_generation(42);
    let rows = registry.search(&ctx);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].label, "42");
}

#[test]
fn bundled_providers_allow_single_different_id_user_override_for_at_prefix() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let user_win = tmp.path().join("user.custom-windows");
    std::fs::create_dir_all(&user_win).expect("mkdir");
    std::fs::write(
        user_win.join("manifest.toml"),
        "id = \"user.custom-windows\"\nname = \"User Windows\"\npredicates = [\"prefix:@\"]\ncapabilities = [\"windows\"]\n",
    )
    .expect("manifest");
    std::fs::write(
        user_win.join("init.luau"),
        "return { query = function() return { rows = { { id = 'user.win.row', label = 'User Window', score = 0, action = { kind = 'none' } } } } end }\n",
    )
    .expect("script");

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let registry = build_provider_registry_from_dirs(
        &[
            (repo_root.join("search_providers"), ManifestSource::Bundled),
            (tmp.path().to_path_buf(), ManifestSource::User),
        ],
        BTreeSet::new(),
    );
    assert!(
        registry.diagnostics().conflicts.is_empty(),
        "bundled provider must not conflict with single user override: {:?}",
        registry.diagnostics().conflicts
    );

    let snap = fixture_snapshot();
    let rows = snap.search_with_registry(&registry, "root", "@Docs", &LauncherConfig::default());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].provider_id, "user.custom-windows");
    assert_eq!(rows[0].item_id, "user.win.row");
}

#[test]
fn bundled_providers_conflict_with_two_user_plugins_on_at_prefix_excludes_bundled() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let snap = fixture_snapshot();
    let cfg = LauncherConfig::default();

    for (prio_a, prio_b) in [(1, 900), (900, 1)] {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        for (id, prio) in [("user.win-alpha", prio_a), ("user.win-beta", prio_b)] {
            let dir = tmp.path().join(id);
            std::fs::create_dir_all(&dir).expect("mkdir");
            std::fs::write(
                dir.join("manifest.toml"),
                format!(
                    "id = \"{id}\"\nname = \"{id}\"\npriority = {prio}\npredicates = [\"prefix:@\"]\ncapabilities = [\"windows\"]\n"
                ),
            )
            .expect("manifest");
            std::fs::write(
                dir.join("init.luau"),
                format!("return {{ query = function() error('must not execute {id}') end }}\n"),
            )
            .expect("script");
        }

        let registry = build_provider_registry_from_dirs(
            &[
                (repo_root.join("search_providers"), ManifestSource::Bundled),
                (tmp.path().to_path_buf(), ManifestSource::User),
            ],
            BTreeSet::new(),
        );
        assert_eq!(registry.diagnostics().conflicts.len(), 1);
        let conflict = &registry.diagnostics().conflicts[0];
        assert_eq!(
            (
                conflict.predicate.as_str(),
                &conflict.provider_ids,
                &conflict.fallback,
            ),
            (
                "prefix:@",
                &vec!["user.win-alpha".to_owned(), "user.win-beta".to_owned()],
                &ConflictFallback::BuiltIn {
                    provider_id: "kylver.open-windows".to_owned(),
                },
            )
        );
        let (rows, diag) = registry.search_with_diagnostics(&SearchContext::new(
            &snap,
            "root",
            "@Docs",
            SearchFeatures::default(),
        ));
        assert!(diag.errors.is_empty(), "claimants must not run: {diag:?}");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].provider_id, "kylver.open-windows");
        assert_eq!(rows[0].item_id, "window.7");
        assert!(
            snap.search_with_registry(&registry, "root", "= 2+2", &cfg)
                .iter()
                .any(|r| r.label == "4")
        );
    }
}

#[test]
fn bundled_providers_allow_single_different_id_user_override_for_implicit_calc() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let user_calc = tmp.path().join("user.custom-calc");
    std::fs::create_dir_all(&user_calc).expect("mkdir");
    std::fs::write(
        user_calc.join("manifest.toml"),
        "id = \"user.custom-calc\"\nname = \"User Calc\"\ngeneral_search = true\nscopes = [\"*\"]\npredicates = [\"prefix:=\", \"named:calculator.implicit\"]\ncapabilities = [\"calculator\"]\n",
    )
    .expect("manifest");
    std::fs::write(
        user_calc.join("init.luau"),
        "return {\n  matches = function(req)\n    if req.query == '2+2' then return 'named:calculator.implicit' end\n    return nil\n  end,\n  query = function()\n    return { rows = { { id = 'user.calc.row', label = 'FOUR', score = -100000, section = 'calculator', action = { kind = 'none' } } } }\n  end\n}\n",
    )
    .expect("script");

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let registry = build_provider_registry_from_dirs(
        &[
            (repo_root.join("search_providers"), ManifestSource::Bundled),
            (tmp.path().to_path_buf(), ManifestSource::User),
        ],
        BTreeSet::new(),
    );
    assert!(
        registry.diagnostics().conflicts.is_empty(),
        "bundled calculator must not conflict with single user override: {:?}",
        registry.diagnostics().conflicts
    );

    let snap = fixture_snapshot();
    let cfg = LauncherConfig::default();
    let explicit = snap.search_with_registry(&registry, "root", "= 2+2", &cfg);
    assert_eq!(explicit.len(), 1);
    assert_eq!(explicit[0].provider_id, "user.custom-calc");
    assert_eq!(explicit[0].label, "FOUR");

    let implicit = snap.search_with_registry(&registry, "root", "2+2", &cfg);
    assert_eq!(implicit[0].provider_id, "user.custom-calc");
    assert_eq!(implicit[0].label, "FOUR");
    assert!(
        !implicit
            .iter()
            .any(|r| r.provider_id == "kylver.calculator"),
        "bundled calculator must not emit duplicate rows when overridden: {implicit:?}"
    );
}

#[test]
fn bundled_luau_command_runner_supports_fuzzy_path_and_history_matching() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let registry = build_provider_registry_from_dirs(
        &[(repo_root.join("search_providers"), ManifestSource::Bundled)],
        BTreeSet::new(),
    );

    let mut snap = fixture_snapshot();
    snap.path_executables = vec!["firefox".to_owned(), "foot".to_owned(), "fzf".to_owned()];
    snap.command_history.record("git commit -m fix", false, 100);
    snap.command_history
        .record("cargo test --workspace", false, 200);
    let cfg = LauncherConfig::default();

    let fuzzy_path = snap.search_with_registry(&registry, "root", "> ffx", &cfg);
    assert!(
        fuzzy_path.iter().any(|r| r.item_id == "cmd.path.firefox"),
        "expected fuzzy $PATH completion for `> ffx`: {fuzzy_path:?}"
    );

    let word_prefix = snap.search_with_registry(&registry, "root", "> commit", &cfg);
    assert!(
        word_prefix
            .iter()
            .any(|r| r.label == "git commit -m fix" && r.item_id.starts_with("cmd.history.")),
        "expected word-prefix history match for `> commit`: {word_prefix:?}"
    );

    let multi_token = snap.search_with_registry(&registry, "root", "> git fix", &cfg);
    assert!(
        multi_token
            .iter()
            .any(|r| r.label == "git commit -m fix" && r.item_id.starts_with("cmd.history.")),
        "expected multi-token history match for `> git fix`: {multi_token:?}"
    );

    let fuzzy_hist = snap.search_with_registry(&registry, "root", "> cgtw", &cfg);
    assert!(
        fuzzy_hist
            .iter()
            .any(|r| r.label == "cargo test --workspace" && r.item_id.starts_with("cmd.history.")),
        "expected fuzzy history match for `> cgtw`: {fuzzy_hist:?}"
    );
}

#[test]
fn bundled_luau_menu_provider_resolves_power_scope_to_session() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let registry = build_provider_registry_from_dirs(
        &[(repo_root.join("search_providers"), ManifestSource::Bundled)],
        BTreeSet::new(),
    );
    let snap = fixture_snapshot();
    let cfg = LauncherConfig::default();

    let rows = snap.search_with_registry(&registry, "power", "reboot", &cfg);
    assert!(
        rows.iter().any(|r| {
            r.provider_id == "kylver.menu"
                && r.label.to_lowercase().contains("reboot")
                && r.section == RowSection::Main
        }),
        "expected power scope to resolve direct session menu items into Main: {rows:?}"
    );
}

#[test]
fn conflicting_named_predicate_with_replaces_keeps_builtin_calculator_fallback() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    for (id, prio) in [("user.calc-a", 10), ("user.calc-b", 20)] {
        let dir = tmp.path().join(id);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("manifest.toml"),
            format!(
                "id = \"{id}\"\nname = \"{id}\"\npriority = {prio}\nreplaces = [\"kylver.calculator\"]\npredicates = [\"named:calculator.implicit\"]\n"
            ),
        )
        .expect("manifest");
        std::fs::write(
            dir.join("init.luau"),
            "return { query = function() error(\"must not execute\") end }\n",
        )
        .expect("script");
    }
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let registry = build_provider_registry_from_dirs(
        &[
            (repo_root.join("search_providers"), ManifestSource::Bundled),
            (tmp.path().to_path_buf(), ManifestSource::User),
        ],
        BTreeSet::new(),
    );
    assert!(
        registry.diagnostics().conflicts.iter().any(|c| {
            c.predicate == "named:calculator.implicit"
                && c.fallback
                    == kylver_services::ConflictFallback::BuiltIn {
                        provider_id: "kylver.calculator".to_owned(),
                    }
        }),
        "expected calculator conflict diagnostic: {:?}",
        registry.diagnostics()
    );

    let snap = fixture_snapshot();
    let cfg = LauncherConfig::default();
    let rows = snap.search_with_registry(&registry, "root", "2+2", &cfg);
    assert!(
        rows.iter()
            .any(|r| r.provider_id == "kylver.calculator" && r.label == "4"),
        "expected built-in calculator fallback for `2+2`: {rows:?}"
    );
}

fn write_settings_echo_plugin(root: &Path) {
    let dir = root.join("user.settings-echo");
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(
        dir.join("manifest.toml"),
        "id = \"user.settings-echo\"\nname = \"Settings Echo\"\npredicates = [\"prefix:se:\"]\ngeneral_search = false\n\n[defaults]\nlabel = \"default-label\"\n\n[[settings_schema]]\nkey = \"label\"\nlabel = \"Label\"\ntype = \"string\"\n",
    )
    .expect("manifest");
    std::fs::write(
        dir.join("init.luau"),
        "return {\n    query = function(req)\n        local v = tostring(req.settings.label)\n        return { rows = { { id = \"echo.1\", kind = \"action\", label = v, detail = \"\", icon = \"info\", score = 1, section = \"extension\", action = { kind = \"copy-text\", value = v, feedback = \"copied\" } } } }\n    end\n}\n",
    )
    .expect("script");
}

#[test]
fn provider_registry_plumbs_settings_overrides_to_luau() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    write_settings_echo_plugin(tmp.path());

    let mut overrides = std::collections::BTreeMap::new();
    let mut map = serde_json::Map::new();
    map.insert(
        "label".to_owned(),
        serde_json::Value::String("custom-label".to_owned()),
    );
    overrides.insert("user.settings-echo".to_owned(), map);

    let registry = kylver_services::build_provider_registry_from_dirs_with_settings(
        &[(tmp.path().to_path_buf(), ManifestSource::User)],
        BTreeSet::new(),
        &overrides,
    );
    assert!(
        registry.diagnostics().is_empty(),
        "unexpected registry diagnostics: {:?}",
        registry.diagnostics()
    );
    let snap = fixture_snapshot();
    let (rows, diag) = registry.search_with_diagnostics(&SearchContext::new(
        &snap,
        "root",
        "se:test",
        SearchFeatures::new(true, true, true),
    ));
    assert!(diag.is_empty(), "unexpected query diagnostics: {diag:?}");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].label, "custom-label");
}
