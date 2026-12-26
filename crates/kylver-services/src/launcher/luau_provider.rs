// SPDX-License-Identifier: MIT

mod convert;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kylver_luau::{
    FzfMatchOutput, LuauError, ManifestSource, NormalizedPredicate, PredicateKind,
    SearchCalcEvalOutput, SearchCommandHistoryInput, SearchFeaturesInput, SearchHostData,
    SearchIndexedFileInput, SearchMatchSpan, SearchMenuItemInput, SearchProviderPlugin,
    SearchQueryInput, SearchRecentFileInput, SearchWindowInput,
    discover_search_plugins_with_sources,
};

use self::convert::{convert_menu_item, convert_row};
use crate::launcher::LauncherSnapshot;
use crate::launcher::calculator::{evaluate_query, is_implicit_calc_query};
use crate::launcher::command_runner::{parse_command_runner_query, score_path_executable};
use crate::launcher::fzf::fzf_score;
use crate::launcher::model::{DisplayRow, MenuKind};
use crate::launcher::provider::{ProviderRegistry, SearchContext, SearchProvider};
use crate::launcher::recent::format_relative_time;
use crate::launcher::search::{normalize_phrase_public, resolve_active_menu, searchable_token};

pub const SEARCH_PROVIDERS_DIR_ENV_VAR: &str = "KYLVER_SEARCH_PROVIDERS_DIR";
pub const DEFAULT_SEARCH_RESULT_LIMIT: usize = 32;

pub struct LuauSearchProvider {
    plugin: SearchProviderPlugin,
    result_limit: usize,
}

impl LuauSearchProvider {
    #[must_use]
    pub fn new(plugin: SearchProviderPlugin) -> Self {
        Self {
            plugin,
            result_limit: DEFAULT_SEARCH_RESULT_LIMIT,
        }
    }

    #[must_use]
    pub const fn with_result_limit(mut self, limit: usize) -> Self {
        self.result_limit = limit;
        self
    }

    #[must_use]
    pub const fn plugin(&self) -> &SearchProviderPlugin {
        &self.plugin
    }

    #[must_use]
    pub const fn source(&self) -> ManifestSource {
        self.plugin.source()
    }

    fn build_request(
        &self,
        ctx: &SearchContext<'_>,
        predicate: Option<&NormalizedPredicate>,
    ) -> SearchQueryInput {
        let query = match predicate {
            Some(pred) if pred.kind == PredicateKind::Prefix => ctx
                .trimmed_query
                .strip_prefix(pred.value.as_str())
                .map_or(ctx.trimmed_query, str::trim)
                .to_owned(),
            _ => ctx.trimmed_query.to_owned(),
        };
        let max_recent =
            if ctx.snapshot.recent_files_status == crate::launcher::RecentFilesStatus::Disabled {
                0
            } else {
                ctx.snapshot.recent_files.len().max(1)
            };
        SearchQueryInput {
            query,
            raw_query: ctx.raw_query.to_owned(),
            scope: ctx.active_menu.to_owned(),
            generation: ctx.generation,
            limit: self.result_limit,
            predicate: predicate.map(|p| p.canonical.clone()),
            now_unix: ctx.now_unix,
            features: SearchFeaturesInput {
                show_open_windows: ctx.show_open_windows,
                enable_calculator: ctx.enable_calculator,
                enable_command_runner: ctx.enable_command_runner,
                max_recent,
            },
            settings: serde_json::Map::new(),
        }
    }
}

impl SearchProvider for LuauSearchProvider {
    fn id(&self) -> &str {
        &self.plugin.manifest().id
    }

    fn priority(&self) -> u16 {
        self.plugin.manifest().priority
    }

    fn is_built_in(&self) -> bool {
        false
    }

    fn is_bundled(&self) -> bool {
        self.source() == ManifestSource::Bundled
    }

    fn is_async(&self) -> bool {
        true
    }

    fn enabled_by_default(&self) -> bool {
        self.plugin.manifest().enabled_by_default
    }

    fn replaces(&self) -> Vec<String> {
        self.plugin.manifest().replaces.clone()
    }

    fn participates_in_general_search(&self) -> bool {
        self.plugin.manifest().general_search
    }

    fn predicates(&self) -> Vec<NormalizedPredicate> {
        self.plugin.predicates().to_vec()
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        if ctx.trimmed_query.is_empty() || !self.plugin.manifest().supports_scope(ctx.active_menu) {
            return false;
        }
        let has_prefix =
            self.plugin.predicates().iter().any(|p| {
                p.kind == PredicateKind::Prefix && ctx.trimmed_query.starts_with(&p.value)
            });
        has_prefix || self.plugin.manifest().general_search
    }

    fn check_dynamic_claim(
        &self,
        ctx: &SearchContext<'_>,
    ) -> Result<Option<NormalizedPredicate>, String> {
        if self.plugin.has_matches_fn() == Some(false) || !self.handles_query(ctx) {
            return Ok(None);
        }
        let req = self.build_request(ctx, None);
        let host = Arc::new(SnapshotHostData {
            snapshot: snapshot_arc(ctx),
        });
        let matched = self
            .plugin
            .check_dynamic_match(&req, host)
            .map_err(categorize_luau_error)?;
        Ok(matched.and_then(|raw| {
            NormalizedPredicate::parse_spec(&raw)
                .or_else(|_| NormalizedPredicate::named(&format!("dynamic.{}", self.id())))
                .ok()
        }))
    }

    fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        self.query_checked(ctx, None).unwrap_or_default()
    }

    fn query_with_predicate(
        &self,
        ctx: &SearchContext<'_>,
        predicate: Option<&NormalizedPredicate>,
    ) -> Vec<DisplayRow> {
        self.query_checked(ctx, predicate).unwrap_or_default()
    }

    fn query_checked(
        &self,
        ctx: &SearchContext<'_>,
        predicate: Option<&NormalizedPredicate>,
    ) -> Result<Vec<DisplayRow>, String> {
        let req = self.build_request(ctx, predicate);
        let host = Arc::new(SnapshotHostData {
            snapshot: snapshot_arc(ctx),
        });
        let response = self
            .plugin
            .query(&req, host)
            .map_err(categorize_luau_error)?;
        Ok(response
            .rows
            .into_iter()
            .map(|row| convert_row(self.id(), row))
            .collect())
    }
}

fn snapshot_arc(ctx: &SearchContext<'_>) -> Arc<LauncherSnapshot> {
    ctx.snapshot_arc
        .as_ref()
        .map_or_else(|| Arc::new(ctx.snapshot.clone()), Arc::clone)
}

fn categorize_luau_error(err: LuauError) -> String {
    match err {
        LuauError::BudgetExceeded { .. } | LuauError::InterruptTimeout { .. } => {
            "budget exceeded".to_owned()
        }
        LuauError::InvalidOutput { .. } => "invalid output".to_owned(),
        LuauError::InvalidManifest { .. } | LuauError::ManifestParse { .. } => {
            "invalid manifest".to_owned()
        }
        LuauError::Io { .. } => "io error".to_owned(),
        _ => "runtime error".to_owned(),
    }
}

struct SnapshotHostData {
    snapshot: Arc<LauncherSnapshot>,
}

impl SearchHostData for SnapshotHostData {
    fn fzf_score(&self, query: &str, text: &str) -> Option<FzfMatchOutput> {
        let hit = fzf_score(query, text)?;
        let ranges = hit
            .byte_ranges(text)
            .into_iter()
            .map(|(start, end)| SearchMatchSpan { start, end })
            .collect();
        Some(FzfMatchOutput {
            score: hit.score,
            ranges,
        })
    }

    fn normalize_phrase(&self, value: &str) -> String {
        normalize_phrase_public(value)
    }

    fn searchable_token(&self, value: &str) -> String {
        searchable_token(value)
    }

    fn relative_time(&self, unix_ts: i64, now_unix: u64) -> String {
        format_relative_time(unix_ts, i64::try_from(now_unix).unwrap_or(i64::MAX))
    }

    fn frecency_boost(&self, app_id: &str, now_unix: u64) -> f64 {
        self.snapshot.launcher_history.boost_for(app_id, now_unix)
    }

    fn last_launched(&self, app_id: &str) -> Option<u64> {
        self.snapshot.launcher_history.last_accessed(app_id)
    }

    fn apps(&self) -> Vec<SearchMenuItemInput> {
        self.snapshot
            .menu_tree
            .order
            .iter()
            .filter_map(|id| self.snapshot.menu_tree.get(id))
            .filter(|entry| entry.kind == MenuKind::App)
            .map(|entry| convert_menu_item(&self.snapshot, entry))
            .collect()
    }

    fn menu_items(&self, scope: &str) -> Vec<SearchMenuItemInput> {
        let resolved = resolve_active_menu(&self.snapshot.menu_tree, scope);
        self.snapshot
            .menu_tree
            .order
            .iter()
            .filter_map(|id| self.snapshot.menu_tree.get(id))
            .filter(|entry| {
                entry.id != "root"
                    && entry.kind != MenuKind::App
                    && self
                        .snapshot
                        .menu_tree
                        .is_descendant_of(&entry.id, resolved)
            })
            .map(|entry| convert_menu_item(&self.snapshot, entry))
            .collect()
    }

    fn windows(&self) -> Vec<SearchWindowInput> {
        self.snapshot
            .open_windows
            .iter()
            .map(|win| SearchWindowInput {
                window_id: win.window_id,
                item_id: win.item_id(),
                app_id: win.app_id.clone(),
                title: win.title.clone(),
                label: win.display_label(),
                detail: win.detail(),
                workspace_id: win.workspace_id,
                focused: win.focused,
                floating: win.floating,
                fullscreen: win.fullscreen,
            })
            .collect()
    }

    fn recent_files(&self) -> Vec<SearchRecentFileInput> {
        self.snapshot
            .recent_files
            .iter()
            .map(|file| SearchRecentFileInput {
                path: file.path.to_string_lossy().into_owned(),
                name: file.name.clone(),
                parent_display: file.parent_display.clone(),
                is_dir: file.is_dir,
                modified_unix: file.modified_unix,
                detail: file.parent_display.clone(),
            })
            .collect()
    }

    fn search_files(&self, query: &str, limit: usize) -> Vec<SearchIndexedFileInput> {
        self.snapshot
            .file_index
            .search(query, limit)
            .into_iter()
            .map(|hit| SearchIndexedFileInput {
                path: hit.file.path.to_string_lossy().into_owned(),
                name: hit.file.name,
                parent_display: hit.file.parent_display,
                is_dir: hit.file.is_dir,
                score: hit.score,
                match_ranges: hit
                    .match_ranges
                    .into_iter()
                    .map(|(start, end)| SearchMatchSpan { start, end })
                    .collect(),
                detail_match_ranges: hit
                    .detail_match_ranges
                    .into_iter()
                    .map(|(start, end)| SearchMatchSpan { start, end })
                    .collect(),
            })
            .collect()
    }

    fn is_calc_expression(&self, query: &str) -> bool {
        is_implicit_calc_query(query)
    }

    fn eval_calc(&self, query: &str) -> Option<SearchCalcEvalOutput> {
        let outcome = evaluate_query(query)?;
        match outcome {
            Ok(result) => Some(SearchCalcEvalOutput {
                ok: true,
                display: Some(result.formatted.clone()),
                raw_value: Some(result.formatted),
                expression: result.expression,
                is_conversion: result.alternate.is_some(),
                error_message: None,
                error_hint: None,
            }),
            Err(diag) => Some(SearchCalcEvalOutput {
                ok: false,
                display: None,
                raw_value: None,
                expression: diag.expression,
                is_conversion: false,
                error_message: Some(diag.error.message().to_owned()),
                error_hint: Some(diag.error.hint().to_owned()),
            }),
        }
    }

    fn parse_command(&self, query: &str) -> Option<String> {
        parse_command_runner_query(query).map(str::to_owned)
    }

    fn command_history(&self) -> Vec<SearchCommandHistoryInput> {
        self.snapshot
            .command_history
            .entries
            .iter()
            .map(|e| SearchCommandHistoryInput {
                command: e.command.clone(),
                terminal: e.terminal,
                run_count: e.run_count,
                last_used_unix: e.last_used_unix,
            })
            .collect()
    }

    fn path_executables(&self, prefix: &str, limit: usize) -> Vec<String> {
        if limit == 0 {
            return Vec::new();
        }
        let needle = prefix.trim().to_lowercase();
        if needle.is_empty() {
            return self
                .snapshot
                .path_executables
                .iter()
                .take(limit)
                .cloned()
                .collect();
        }
        let mut ranked: Vec<(i64, String, &str)> = self
            .snapshot
            .path_executables
            .iter()
            .filter_map(|exe| {
                let exe_lower = exe.to_lowercase();
                let score = score_path_executable(&needle, &exe_lower)?;
                Some((score, exe_lower, exe.as_str()))
            })
            .collect();
        ranked.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(b.2))
        });
        ranked
            .into_iter()
            .take(limit)
            .map(|(_, _, exe)| exe.to_owned())
            .collect()
    }
}

#[must_use]
pub fn discover_search_provider_dirs() -> Vec<(PathBuf, ManifestSource)> {
    let env_dir = std::env::var(SEARCH_PROVIDERS_DIR_ENV_VAR).ok();
    let user_dir = crate::config::kylver_config_dir().map(|cfg| cfg.join("search_providers"));
    discover_search_provider_dirs_with(
        env_dir.as_deref(),
        Path::new("/usr/share/kylver/search_providers"),
        user_dir,
    )
}

fn discover_search_provider_dirs_with(
    env_dir: Option<&str>,
    system_dir: &Path,
    user_dir: Option<PathBuf>,
) -> Vec<(PathBuf, ManifestSource)> {
    let mut dirs = Vec::new();
    if let Some(override_dir) = env_dir.map(str::trim).filter(|d| !d.is_empty()) {
        dirs.push((PathBuf::from(override_dir), ManifestSource::Bundled));
    } else if system_dir.is_dir() {
        dirs.push((system_dir.to_path_buf(), ManifestSource::Bundled));
    }
    if let Some(user) = user_dir {
        dirs.push((user, ManifestSource::User));
    }
    dirs
}

#[must_use]
pub fn build_provider_registry_from_dirs(
    dirs: &[(PathBuf, ManifestSource)],
    disabled_ids: BTreeSet<String>,
) -> ProviderRegistry {
    let (plugins, load_errors) = discover_search_plugins_with_sources(dirs);
    let mut bundled = Vec::new();
    let mut replacements = Vec::new();
    for plugin in plugins.into_values() {
        let is_bundled = plugin.source() == ManifestSource::Bundled;
        let provider = Arc::new(LuauSearchProvider::new(plugin)) as Arc<dyn SearchProvider>;
        if is_bundled {
            bundled.push(provider);
        } else {
            replacements.push(provider);
        }
    }
    let defaults = ProviderRegistry::default_built_in().defaults().to_vec();
    let registry = ProviderRegistry::from_layers(defaults, bundled, replacements, disabled_ids);
    log_load_errors(&load_errors);
    registry
}

fn log_load_errors(load_errors: &[(PathBuf, kylver_luau::LuauError)]) {
    for (dir, err) in load_errors {
        let name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown");
        tracing::warn!(provider = name, error = %err, "failed to load search provider plugin");
    }
}

#[must_use]
pub fn load_single_luau_provider(dir: &Path, source: ManifestSource) -> Option<LuauSearchProvider> {
    match SearchProviderPlugin::load_from_dir(dir, source) {
        Ok(plugin) => Some(LuauSearchProvider::new(plugin)),
        Err(err) => {
            tracing::warn!(path = %dir.display(), error = %err, "failed to load search provider");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_dir_replaces_system_dir_and_keeps_user_dir_last() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let system = tmp.path().join("system");
        let override_dir = tmp.path().join("override");
        let user = tmp.path().join("user");
        std::fs::create_dir_all(&system).expect("mkdir system");
        std::fs::create_dir_all(&override_dir).expect("mkdir override");
        std::fs::create_dir_all(&user).expect("mkdir user");

        let with_env =
            discover_search_provider_dirs_with(override_dir.to_str(), &system, Some(user.clone()));
        assert_eq!(
            with_env,
            vec![
                (override_dir, ManifestSource::Bundled),
                (user.clone(), ManifestSource::User),
            ]
        );

        let without_env =
            discover_search_provider_dirs_with(Some("  "), &system, Some(user.clone()));
        assert_eq!(
            without_env,
            vec![
                (system, ManifestSource::Bundled),
                (user, ManifestSource::User),
            ]
        );
    }
}
