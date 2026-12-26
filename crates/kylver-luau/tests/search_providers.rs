// SPDX-License-Identifier: MIT

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use kylver_luau::{
    FzfMatchOutput, LuauError, ManifestSource, NormalizedPredicate, SearchActionOutput,
    SearchCalcEvalOutput, SearchCapability, SearchCommandHistoryInput, SearchFeaturesInput,
    SearchHostData, SearchIndexedFileInput, SearchMatchSpan, SearchMenuItemInput,
    SearchProviderManifest, SearchProviderPlugin, SearchQueryInput, SearchRecentFileInput,
    SearchWindowInput, discover_search_plugins_with_sources,
};

struct StubHost;

impl SearchHostData for StubHost {
    fn fzf_score(&self, query: &str, text: &str) -> Option<FzfMatchOutput> {
        let lower_q = query.to_lowercase();
        let lower_t = text.to_lowercase();
        let pos = lower_t.find(&lower_q)?;
        Some(FzfMatchOutput {
            score: 100 - pos as i32,
            ranges: vec![SearchMatchSpan {
                start: pos,
                end: pos + query.len().min(text.len() - pos),
            }],
        })
    }

    fn normalize_phrase(&self, value: &str) -> String {
        value.trim().to_lowercase()
    }

    fn searchable_token(&self, value: &str) -> String {
        value.replace(['.', '-', '_'], " ")
    }

    fn relative_time(&self, _unix_ts: i64, _now_unix: u64) -> String {
        "just now".to_owned()
    }

    fn frecency_boost(&self, _app_id: &str, _now_unix: u64) -> f64 {
        0.0
    }

    fn last_launched(&self, _app_id: &str) -> Option<u64> {
        None
    }

    fn apps(&self) -> Vec<SearchMenuItemInput> {
        vec![SearchMenuItemInput {
            id: "apps.foot".to_owned(),
            parent: "apps".to_owned(),
            kind: "app".to_owned(),
            badge: "tui".to_owned(),
            icon: "app-window".to_owned(),
            app_icon: "foot".to_owned(),
            icon_path: None,
            app_id: "foot".to_owned(),
            label: "Terminal".to_owned(),
            original_label: "Foot".to_owned(),
            icon_override: None,
            color_override: None,
            title: "Terminal".to_owned(),
            target: String::new(),
            path: "Apps / Terminal".to_owned(),
            parent_path: "Apps".to_owned(),
            description: "Fast Wayland terminal".to_owned(),
            child_count: 0,
            aliases: vec!["shell".to_owned()],
            search_terms: vec!["System".to_owned()],
            order: 0,
            pinned: false,
            action: SearchActionOutput::LaunchApp {
                app_id: "foot".to_owned(),
                exec: "foot".to_owned(),
                terminal: false,
            },
        }]
    }

    fn menu_items(&self, _scope: &str) -> Vec<SearchMenuItemInput> {
        vec![SearchMenuItemInput {
            id: "settings.launcher".to_owned(),
            parent: "settings".to_owned(),
            kind: "action".to_owned(),
            badge: "none".to_owned(),
            icon: "settings".to_owned(),
            app_icon: String::new(),
            icon_path: None,
            app_id: String::new(),
            label: "Launcher Settings".to_owned(),
            original_label: "Launcher Settings".to_owned(),
            icon_override: None,
            color_override: None,
            title: "Launcher Settings".to_owned(),
            target: String::new(),
            path: "Settings / Launcher".to_owned(),
            parent_path: "Settings".to_owned(),
            description: "Configure providers and pins".to_owned(),
            child_count: 0,
            aliases: vec![],
            search_terms: vec![],
            order: 0,
            pinned: false,
            action: SearchActionOutput::OpenSettings {
                page: Some("launcher".to_owned()),
            },
        }]
    }

    fn windows(&self) -> Vec<SearchWindowInput> {
        vec![SearchWindowInput {
            window_id: 42,
            item_id: "window.42".to_owned(),
            app_id: "firefox".to_owned(),
            title: "Kylver Docs".to_owned(),
            label: "Kylver Docs".to_owned(),
            detail: "Workspace 1 · firefox".to_owned(),
            workspace_id: 1,
            focused: true,
            floating: false,
            fullscreen: false,
        }]
    }

    fn recent_files(&self) -> Vec<SearchRecentFileInput> {
        vec![SearchRecentFileInput {
            path: "/tmp/notes.md".to_owned(),
            name: "notes.md".to_owned(),
            parent_display: "/tmp".to_owned(),
            is_dir: false,
            modified_unix: 100,
            detail: "/tmp".to_owned(),
        }]
    }

    fn search_files(&self, query: &str, _limit: usize) -> Vec<SearchIndexedFileInput> {
        if query.is_empty() || "report.pdf".contains(&query.to_lowercase()) {
            vec![SearchIndexedFileInput {
                path: "/home/user/report.pdf".to_owned(),
                name: "report.pdf".to_owned(),
                parent_display: "~/".to_owned(),
                is_dir: false,
                score: -80_000,
                match_ranges: vec![],
                detail_match_ranges: vec![],
            }]
        } else {
            vec![]
        }
    }

    fn is_calc_expression(&self, query: &str) -> bool {
        query.contains('+')
    }

    fn eval_calc(&self, query: &str) -> Option<SearchCalcEvalOutput> {
        let body = query
            .trim()
            .strip_prefix('=')
            .unwrap_or(query.trim())
            .trim();
        if body == "2+2" {
            Some(SearchCalcEvalOutput {
                ok: true,
                display: Some("4".to_owned()),
                raw_value: Some("4".to_owned()),
                expression: "2+2".to_owned(),
                is_conversion: false,
                error_message: None,
                error_hint: None,
            })
        } else {
            None
        }
    }

    fn parse_command(&self, query: &str) -> Option<String> {
        query.trim().strip_prefix('>').map(|s| s.trim().to_owned())
    }

    fn command_history(&self) -> Vec<SearchCommandHistoryInput> {
        vec![SearchCommandHistoryInput {
            command: "htop".to_owned(),
            terminal: true,
            run_count: 3,
            last_used_unix: 100,
        }]
    }

    fn path_executables(&self, prefix: &str, _limit: usize) -> Vec<String> {
        ["htop", "ls", "rg"]
            .into_iter()
            .filter(|e| e.starts_with(prefix))
            .map(str::to_owned)
            .collect()
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn req(query: &str, predicate: Option<&str>) -> SearchQueryInput {
    SearchQueryInput {
        query: query.to_owned(),
        raw_query: query.to_owned(),
        scope: "root".to_owned(),
        generation: 1,
        limit: 16,
        predicate: predicate.map(str::to_owned),
        now_unix: 200,
        features: SearchFeaturesInput {
            show_open_windows: true,
            enable_calculator: true,
            enable_command_runner: true,
            max_recent: 10,
        },
        settings: serde_json::Map::new(),
    }
}

#[test]
fn all_bundled_search_providers_load_and_execute_strict_contracts() {
    let dir = repo_root().join("search_providers");
    let (plugins, errors) = discover_search_plugins_with_sources(&[(dir, ManifestSource::Bundled)]);
    assert!(errors.is_empty(), "unexpected load errors: {errors:?}");
    for expected in [
        "kylver.apps",
        "kylver.menu",
        "kylver.windows",
        "kylver.files",
        "kylver.calculator",
        "kylver.command-runner",
    ] {
        assert!(plugins.contains_key(expected), "missing {expected}");
    }

    let host: Arc<dyn SearchHostData> = Arc::new(StubHost);

    // Apps provider honors effective renamed label and original label (#586)
    let apps_res = plugins["kylver.apps"]
        .query(&req("Foot", None), Arc::clone(&host))
        .expect("apps query");
    assert_eq!(apps_res.rows.len(), 1);
    assert_eq!(apps_res.rows[0].label, "Terminal");

    // Menu provider returns settings destinations
    let menu_res = plugins["kylver.menu"]
        .query(&req("launcher", None), Arc::clone(&host))
        .expect("menu query");
    assert_eq!(menu_res.rows.len(), 1);
    assert_eq!(menu_res.rows[0].id, "settings.launcher");

    // Windows provider handles @ prefix
    let win_res = plugins["kylver.windows"]
        .query(&req("", Some("prefix:@")), Arc::clone(&host))
        .expect("windows query");
    assert_eq!(win_res.rows.len(), 1);
    assert_eq!(win_res.rows[0].id, "window.42");

    // Files provider handles / prefix via host index
    let files_res = plugins["kylver.files"]
        .query(&req("report", Some("prefix:/")), Arc::clone(&host))
        .expect("files query");
    assert_eq!(files_res.rows.len(), 1);
    assert_eq!(files_res.rows[0].label, "report.pdf");

    // Calculator handles implicit & explicit =
    let calc_match = plugins["kylver.calculator"]
        .check_dynamic_match(&req("2+2", None), Arc::clone(&host))
        .expect("calc dynamic match");
    assert_eq!(calc_match.as_deref(), Some("named:calculator.implicit"));
    let calc_res = plugins["kylver.calculator"]
        .query(&req("=2+2", Some("prefix:=")), Arc::clone(&host))
        .expect("calc query");
    assert_eq!(calc_res.rows[0].label, "4");

    // Command runner handles > mode with history & completions
    let cmd_res = plugins["kylver.command-runner"]
        .query(&req("ht", Some("prefix:>")), Arc::clone(&host))
        .expect("command query");
    assert!(cmd_res.rows.iter().any(|r| r.id == "cmd.run"));
    assert!(cmd_res.rows.iter().any(|r| r.label == "htop"));
}

#[test]
fn custom_prefix_fixture_loads_and_declares_normalized_alias() {
    let dir = repo_root().join("tests/fixtures/search_providers/user.bookmarks");
    let plugin = SearchProviderPlugin::load_from_dir(&dir, ManifestSource::User).expect("fixture");
    let preds: Vec<&str> = plugin
        .predicates()
        .iter()
        .map(|p| p.canonical.as_str())
        .collect();
    assert_eq!(preds, vec!["prefix:bm:", "prefix:b:"]);

    let host: Arc<dyn SearchHostData> = Arc::new(StubHost);
    let res = plugin
        .query(&req("docs", Some("prefix:bm:")), host)
        .expect("bookmark query");
    assert_eq!(res.rows.len(), 1);
    assert_eq!(res.rows[0].id, "bm.docs");
}

#[test]
fn rejects_duplicate_aliases_and_symlinks() {
    let manifest_err = SearchProviderManifest::from_toml_str(
        r#"
id = "user.dup"
name = "Dup"
predicates = [{ prefix = "x:", aliases = ["x:"] }]
"#,
        Path::new("manifest.toml"),
    );
    assert!(matches!(
        manifest_err,
        Err(LuauError::InvalidManifest { .. })
    ));

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let p_dir = tmp.path().join("user.src");
    std::fs::create_dir_all(&p_dir).expect("mkdir");
    std::fs::write(
        p_dir.join("init.luau"),
        "return { query = function() return {} end }\n",
    )
    .expect("script");
    let sym_dir = tmp.path().join("user.sym");
    std::fs::create_dir_all(&sym_dir).expect("mkdir");
    std::fs::write(
        sym_dir.join("manifest.toml"),
        "id = \"user.sym\"\nname = \"Sym\"\n",
    )
    .expect("manifest");
    std::os::unix::fs::symlink(p_dir.join("init.luau"), sym_dir.join("init.luau"))
        .expect("symlink");
    assert!(SearchProviderPlugin::load_from_dir(&sym_dir, ManifestSource::User).is_err());
}

#[test]
fn rejects_timeouts_malformed_output_and_enforces_capabilities() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let p_dir = tmp.path().join("user.loop");
    std::fs::create_dir_all(&p_dir).expect("mkdir");
    std::fs::write(
        p_dir.join("manifest.toml"),
        "id = \"user.loop\"\nname = \"Loop\"\npredicates = [\"!\"]\n",
    )
    .expect("manifest");
    std::fs::write(
        p_dir.join("init.luau"),
        "return { query = function() while true do end end }\n",
    )
    .expect("script");
    let loop_plugin = SearchProviderPlugin::load_from_dir_with_budget(
        &p_dir,
        ManifestSource::User,
        Duration::from_millis(10),
    )
    .expect("load loop");
    let err = loop_plugin
        .query(&req("test", Some("prefix:!")), Arc::new(StubHost))
        .expect_err("timeout expected");
    assert!(matches!(err, LuauError::BudgetExceeded { .. }));

    std::fs::write(
        p_dir.join("init.luau"),
        "return { query = function() return 'bad' end }\n",
    )
    .expect("malformed");
    let bad_plugin =
        SearchProviderPlugin::load_from_dir(&p_dir, ManifestSource::User).expect("load bad");
    let err = bad_plugin
        .query(&req("test", Some("prefix:!")), Arc::new(StubHost))
        .expect_err("invalid output expected");
    assert!(matches!(err, LuauError::InvalidOutput { .. }));

    let cap_dir = tmp.path().join("user.nocap");
    std::fs::create_dir_all(&cap_dir).expect("mkdir");
    std::fs::write(
        cap_dir.join("manifest.toml"),
        "id = \"user.nocap\"\nname = \"NoCap\"\n",
    )
    .expect("manifest");
    std::fs::write(
        cap_dir.join("init.luau"),
        "return { query = function() assert(kylver.search.apps == nil) return { rows = {} } end }\n",
    )
    .expect("script");
    let cap_plugin =
        SearchProviderPlugin::load_from_dir(&cap_dir, ManifestSource::User).expect("load nocap");
    assert!(!cap_plugin.manifest().has_capability(SearchCapability::Apps));
    let _ = NormalizedPredicate::parse_spec("prefix:@").expect("pred");
    let cap_res = cap_plugin
        .query(&req("x", None), Arc::new(StubHost))
        .expect("capability assertion passes");
    assert!(cap_res.rows.is_empty());
}

#[test]
fn duplicate_provider_ids_in_same_layer_emit_error_and_keep_first() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    for (folder, name) in [("a-first", "First"), ("b-second", "Second")] {
        let dir = tmp.path().join(folder);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("manifest.toml"),
            format!("id = \"user.dup\"\nname = \"{name}\"\npredicates = [\"!\"]\n"),
        )
        .expect("manifest");
        std::fs::write(
            dir.join("init.luau"),
            "return { query = function() return { rows = {} } end }\n",
        )
        .expect("script");
    }

    let (loaded, errors) =
        discover_search_plugins_with_sources(&[(tmp.path().to_path_buf(), ManifestSource::User)]);
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded["user.dup"].manifest().name, "First");
    assert_eq!(errors.len(), 1);
    assert!(matches!(errors[0].1, LuauError::InvalidManifest { .. }));
}
