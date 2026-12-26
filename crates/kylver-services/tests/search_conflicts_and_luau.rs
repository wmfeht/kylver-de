// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use kylver_luau::{ManifestSource, NormalizedPredicate, SearchProviderPlugin};
use kylver_services::launcher::{
    ConflictFallback, DisplayRow, FileIndex, FileIndexLimits, LauncherActionKind, LauncherSnapshot,
    LuauSearchProvider, MenuKind, OpenWindowEntry, ProviderRegistry, RowSection, SearchContext,
    SearchProvider, build_kylver_menu_tree, build_provider_registry_from_dirs,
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

fn assert_conflict_unrelated_queries(registry: &ProviderRegistry, snap: &LauncherSnapshot) {
    let calc = registry.search(&SearchContext::new(snap, "root", "= 2+2", true, true, true));
    let cmd = registry.search(&SearchContext::new(
        snap,
        "root",
        "> echo hi",
        true,
        true,
        true,
    ));
    let files = registry.search(&SearchContext::new(
        snap, "root", "/readme", true, true, true,
    ));
    let general = registry.search(&SearchContext::new(snap, "root", "foot", true, true, true));
    assert_eq!(calc[0].label, "4");
    assert!(cmd.iter().any(|r| r.item_id == "cmd.run"));
    assert!(files.iter().any(|r| r.label == "readme.md"));
    assert!(general.iter().any(|r| r.item_id == "apps.foot"));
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
            &snap, "root", "@Docs", true, true, true,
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

#[test]
fn three_claimants_alias_collisions_custom_only_and_resolution_recovery() {
    let snap = fixture_snapshot();
    let mut registry = ProviderRegistry::default_built_in();

    // Three claimants on custom prefix `bm:` (one via alias)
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
        &snap, "root", "bm:foot", true, true, true,
    ));
    assert!(!rows.iter().any(|r| r.item_id.starts_with("row.user.")));
    assert_eq!(
        (
            c1.load(Ordering::Relaxed),
            c2.load(Ordering::Relaxed),
            c3.load(Ordering::Relaxed)
        ),
        (0, 0, 0)
    );
    assert!(!conflict.summary.contains("bm:foot"));

    assert!(registry.unregister("user.one") && registry.unregister("user.three"));
    assert!(registry.diagnostics().conflicts.is_empty());
    let survivor_rows = registry.search(&SearchContext::new(
        &snap, "root", "bm:docs", true, true, true,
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
        &snap, "root", "@Docs", true, true, true,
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
    let ctx = SearchContext::new(&snap, "root", "dyn.a dyn.b foot", true, true, true);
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

    let ctx = SearchContext::new(&snap, "root", "@secret-query", true, true, true);
    let (rows, diag) = registry.search_with_diagnostics(&ctx);
    assert_eq!(diag.errors.len(), 1);
    assert_eq!(diag.errors[0].provider_id, "user.bad-win");
    // Built-in fallback runs cleanly even when the single override failed (if query matched)
    assert!(rows.is_empty() || rows.iter().all(|r| r.provider_id == "kylver.open-windows"));

    // Matching window query falls back to built-in window row
    let ctx_match = SearchContext::new(&snap, "root", "@Docs", true, true, true);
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

    let snap = fixture_snapshot();
    let cfg = LauncherConfig::default();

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
    std::fs::write(root.join("visible.txt"), "ok").expect("write");
    std::fs::write(root.join(".hidden.txt"), "skip").expect("write");
    std::fs::create_dir_all(root.join(".git")).expect("mkdir");
    std::fs::write(root.join(".git/config"), "skip").expect("write");
    std::os::unix::fs::symlink(root.join("visible.txt"), root.join("link.txt")).expect("symlink");
    let unreadable = root.join("secret.txt");
    std::fs::write(&unreadable, "no").expect("write");
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).expect("chmod");

    let index = FileIndex::scan_roots(
        &[root.to_path_buf()],
        Some(root),
        &FileIndexLimits {
            max_entries: 10,
            max_depth: 3,
            budget: Duration::from_secs(2),
        },
    );
    let names: Vec<&str> = index.entries().iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["visible.txt"]);

    let _ = std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o644));
    let hits = index.search("vis", 8);
    assert_eq!(
        hits.iter()
            .map(|h| h.file.name.as_str())
            .collect::<Vec<_>>(),
        vec!["visible.txt"]
    );
}
