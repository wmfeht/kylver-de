// SPDX-License-Identifier: MIT

use std::sync::Arc;

use crate::launcher::calculator::CalculatorProvider;
use crate::launcher::command_runner::CommandRunnerProvider;
use crate::launcher::model::DisplayRow;
use crate::launcher::provider::{ProviderRegistry, SearchContext, SearchProvider};
use crate::launcher::search::{
    MenuTreeFilter, is_duplicate_window, query_menu_tree, recent_to_row, resolve_active_menu,
    search_open_window_rows, search_recent_file_rows, window_duplicate_counts, window_to_row,
};

pub const MENU_TREE_PROVIDER_ID: &str = "kylver.menu-tree";
pub const MENU_TREE_PROVIDER_PRIORITY: u16 = 50;

pub const APPS_PROVIDER_ID: &str = "kylver.apps";
pub const APPS_PROVIDER_PRIORITY: u16 = 50;

pub const MENU_PROVIDER_ID: &str = "kylver.menu";
pub const MENU_PROVIDER_PRIORITY: u16 = 55;

pub const OPEN_WINDOW_PROVIDER_ID: &str = "kylver.open-windows";
pub const OPEN_WINDOW_PROVIDER_PRIORITY: u16 = 60;

pub const RECENT_FILE_PROVIDER_ID: &str = "kylver.recent-files";
pub const RECENT_FILE_PROVIDER_PRIORITY: u16 = 70;

pub const FILES_PROVIDER_ID: &str = "kylver.files";
pub const FILES_PROVIDER_PRIORITY: u16 = 70;

const FILE_SEARCH_RESULT_LIMIT: usize = 32;

fn handles_menu_scope(ctx: &SearchContext<'_>, apps_only: bool) -> bool {
    if ctx.trimmed_query.is_empty() {
        return false;
    }
    let active = resolve_active_menu(&ctx.snapshot.menu_tree, ctx.active_menu);
    if apps_only {
        active == "root" || active == "apps"
    } else {
        active != "windows" && active != "recent"
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MenuTreeProvider;

impl MenuTreeProvider {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl SearchProvider for MenuTreeProvider {
    fn id(&self) -> &str {
        MENU_TREE_PROVIDER_ID
    }

    fn priority(&self) -> u16 {
        MENU_TREE_PROVIDER_PRIORITY
    }

    fn is_built_in(&self) -> bool {
        true
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        handles_menu_scope(ctx, false)
    }

    fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        query_menu_tree(ctx, MenuTreeFilter::All)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct AppsProvider;

impl AppsProvider {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl SearchProvider for AppsProvider {
    fn id(&self) -> &str {
        APPS_PROVIDER_ID
    }

    fn priority(&self) -> u16 {
        APPS_PROVIDER_PRIORITY
    }

    fn is_built_in(&self) -> bool {
        true
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        handles_menu_scope(ctx, true)
    }

    fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        query_menu_tree(ctx, MenuTreeFilter::AppsOnly)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MenuProvider;

impl MenuProvider {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl SearchProvider for MenuProvider {
    fn id(&self) -> &str {
        MENU_PROVIDER_ID
    }

    fn priority(&self) -> u16 {
        MENU_PROVIDER_PRIORITY
    }

    fn is_built_in(&self) -> bool {
        true
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        handles_menu_scope(ctx, false)
    }

    fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        query_menu_tree(ctx, MenuTreeFilter::MenuOnly)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct OpenWindowProvider;

impl OpenWindowProvider {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl SearchProvider for OpenWindowProvider {
    fn id(&self) -> &str {
        OPEN_WINDOW_PROVIDER_ID
    }

    fn priority(&self) -> u16 {
        OPEN_WINDOW_PROVIDER_PRIORITY
    }

    fn is_built_in(&self) -> bool {
        true
    }

    fn predicates(&self) -> Vec<kylver_luau::NormalizedPredicate> {
        kylver_luau::NormalizedPredicate::prefix("@")
            .into_iter()
            .collect()
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        if ctx.trimmed_query.is_empty() || !ctx.show_open_windows {
            return false;
        }
        if ctx.trimmed_query.starts_with('@') {
            return true;
        }
        let active = resolve_active_menu(&ctx.snapshot.menu_tree, ctx.active_menu);
        active == "root" || active == "windows"
    }

    fn is_exclusive(&self, ctx: &SearchContext<'_>) -> bool {
        ctx.show_open_windows && ctx.trimmed_query.starts_with('@')
    }

    fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        if ctx.trimmed_query.is_empty() || !ctx.show_open_windows {
            return Vec::new();
        }
        if let Some(rest) = ctx.trimmed_query.strip_prefix('@') {
            let trimmed = rest.trim();
            if trimmed.is_empty() {
                let duplicates = window_duplicate_counts(&ctx.snapshot.open_windows);
                return ctx
                    .snapshot
                    .open_windows
                    .iter()
                    .enumerate()
                    .map(|(idx, win)| {
                        let disambiguate = is_duplicate_window(win, &duplicates);
                        window_to_row(win, i64::try_from(idx).unwrap_or(0), disambiguate)
                    })
                    .collect();
            }
            return search_open_window_rows(
                &ctx.snapshot.open_windows,
                "windows",
                trimmed,
                ctx.show_open_windows,
            );
        }
        let active = resolve_active_menu(&ctx.snapshot.menu_tree, ctx.active_menu);
        search_open_window_rows(
            &ctx.snapshot.open_windows,
            active,
            ctx.trimmed_query,
            ctx.show_open_windows,
        )
    }
}

fn handles_file_query(ctx: &SearchContext<'_>) -> bool {
    if ctx.trimmed_query.is_empty() {
        return false;
    }
    if ctx.trimmed_query.starts_with('/') {
        return true;
    }
    let active = resolve_active_menu(&ctx.snapshot.menu_tree, ctx.active_menu);
    active == "root" || active == "recent"
}

fn query_files(provider_id: &str, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
    if ctx.trimmed_query.is_empty() {
        return Vec::new();
    }
    if let Some(rest) = ctx.trimmed_query.strip_prefix('/') {
        let trimmed = rest.trim();
        let indexed =
            ctx.snapshot
                .file_index
                .search_rows(provider_id, trimmed, FILE_SEARCH_RESULT_LIMIT);
        if !indexed.is_empty() {
            return indexed;
        }
        if recent_disabled(ctx) {
            return Vec::new();
        }
        let mut rows = if trimmed.is_empty() {
            ctx.snapshot
                .recent_files
                .iter()
                .enumerate()
                .map(|(idx, file)| recent_to_row(file, i64::try_from(idx).unwrap_or(0)))
                .collect()
        } else {
            search_recent_file_rows(&ctx.snapshot.recent_files, "recent", trimmed)
        };
        tag_provider_rows(&mut rows, provider_id);
        return rows;
    }
    if recent_disabled(ctx) {
        return Vec::new();
    }
    let active = resolve_active_menu(&ctx.snapshot.menu_tree, ctx.active_menu);
    let mut rows = search_recent_file_rows(&ctx.snapshot.recent_files, active, ctx.trimmed_query);
    tag_provider_rows(&mut rows, provider_id);
    rows
}

fn tag_provider_rows(rows: &mut [DisplayRow], provider_id: &str) {
    for row in rows {
        row.provider_id = provider_id.to_owned();
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RecentFileProvider;

impl RecentFileProvider {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl SearchProvider for RecentFileProvider {
    fn id(&self) -> &str {
        RECENT_FILE_PROVIDER_ID
    }

    fn priority(&self) -> u16 {
        RECENT_FILE_PROVIDER_PRIORITY
    }

    fn is_built_in(&self) -> bool {
        true
    }

    fn predicates(&self) -> Vec<kylver_luau::NormalizedPredicate> {
        kylver_luau::NormalizedPredicate::prefix("/")
            .into_iter()
            .collect()
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        handles_file_query(ctx)
    }

    fn is_exclusive(&self, ctx: &SearchContext<'_>) -> bool {
        ctx.trimmed_query.starts_with('/')
    }

    fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        query_files(RECENT_FILE_PROVIDER_ID, ctx)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FilesProvider;

impl FilesProvider {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl SearchProvider for FilesProvider {
    fn id(&self) -> &str {
        FILES_PROVIDER_ID
    }

    fn priority(&self) -> u16 {
        FILES_PROVIDER_PRIORITY
    }

    fn is_built_in(&self) -> bool {
        false
    }

    fn is_bundled(&self) -> bool {
        true
    }

    fn replaces(&self) -> Vec<String> {
        vec![RECENT_FILE_PROVIDER_ID.to_owned()]
    }

    fn predicates(&self) -> Vec<kylver_luau::NormalizedPredicate> {
        kylver_luau::NormalizedPredicate::prefix("/")
            .into_iter()
            .collect()
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        handles_file_query(ctx)
    }

    fn is_exclusive(&self, ctx: &SearchContext<'_>) -> bool {
        ctx.trimmed_query.starts_with('/')
    }

    fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        query_files(FILES_PROVIDER_ID, ctx)
    }
}

fn recent_disabled(ctx: &SearchContext<'_>) -> bool {
    ctx.snapshot.recent_files_status == crate::launcher::RecentFilesStatus::Disabled
        || ctx.max_recent == Some(0)
}

impl ProviderRegistry {
    #[must_use]
    pub fn default_built_in() -> Self {
        let mut registry = Self::new();
        registry.register_default(Arc::new(CalculatorProvider::new()));
        registry.register_default(Arc::new(CommandRunnerProvider::from_snapshot()));
        registry.register_default(Arc::new(AppsProvider::new()));
        registry.register_default(Arc::new(MenuProvider::new()));
        registry.register_default(Arc::new(OpenWindowProvider::new()));
        registry.register_default(Arc::new(RecentFileProvider::new()));
        registry
    }
}

#[must_use]
pub fn built_in_registry() -> ProviderRegistry {
    ProviderRegistry::default_built_in()
}
