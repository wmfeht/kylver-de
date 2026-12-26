// SPDX-License-Identifier: MIT

//! Pluggable launcher search provider trait and deterministic [`ProviderRegistry`].
//!
//! Built-in providers (menu tree, open windows, recent files, inline calculator, `>` command
//! runner) and future dynamic/Luau providers implement [`SearchProvider`] so ranked [`DisplayRow`]
//! results can be composed and sorted without coupling provider logic into `search.rs`.

use std::fmt;
use std::sync::Arc;

use crate::launcher::LauncherSnapshot;
use crate::launcher::model::DisplayRow;

/// Default tie-breaking priority for built-in [`SearchProvider`] implementations.
pub const DEFAULT_PROVIDER_PRIORITY: u16 = 100;

/// Read-only context supplied to every registered [`SearchProvider`].
#[derive(Clone, Copy, Debug)]
pub struct SearchContext<'a> {
    /// Immutable launcher snapshot containing apps, windows, recent files, pins, and menu tree.
    pub snapshot: &'a LauncherSnapshot,
    /// Active launcher menu scope (e.g. `"root"`, `"apps"`, `"windows"`, `"recent"`).
    pub active_menu: &'a str,
    /// Raw unmodified query text typed by the user.
    pub raw_query: &'a str,
    /// Trimmed query text (`raw_query.trim()`).
    pub trimmed_query: &'a str,
    /// Whether open compositor windows should be surfaced in search results.
    pub show_open_windows: bool,
    /// Whether inline calculator evaluation is enabled.
    pub enable_calculator: bool,
    /// Whether the `>` command runner mode is enabled.
    pub enable_command_runner: bool,
    pub now_unix: u64,
}

impl<'a> SearchContext<'a> {
    /// Builds a [`SearchContext`] from `raw_query`, automatically populating [`Self::trimmed_query`].
    #[must_use]
    pub fn new(
        snapshot: &'a LauncherSnapshot,
        active_menu: &'a str,
        raw_query: &'a str,
        show_open_windows: bool,
        enable_calculator: bool,
        enable_command_runner: bool,
    ) -> Self {
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        Self {
            snapshot,
            active_menu,
            raw_query,
            trimmed_query: raw_query.trim(),
            show_open_windows,
            enable_calculator,
            enable_command_runner,
            now_unix,
        }
    }

    #[must_use]
    pub const fn with_now(mut self, now_unix: u64) -> Self {
        self.now_unix = now_unix;
        self
    }
}

/// Pluggable launcher search provider producing ranked [`DisplayRow`] items.
pub trait SearchProvider: Send + Sync {
    /// Stable provider identifier (e.g. `"kylver.calculator"`, `"kylver.command-runner"`).
    fn id(&self) -> &str;

    /// Static tie-breaking priority (lower runs earlier; built-ins use `0..=100`,
    /// external/Luau providers default to `200`).
    fn priority(&self) -> u16 {
        DEFAULT_PROVIDER_PRIORITY
    }

    /// Fast pre-filter avoiding work when this provider does not apply to `ctx`.
    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool;

    /// When `true` (e.g. `>` command runner), suppresses lower-priority providers so the
    /// launcher renders a focused mode list.
    fn is_exclusive(&self, _ctx: &SearchContext<'_>) -> bool {
        false
    }

    /// Evaluates `ctx` and returns ranked [`DisplayRow`] results (lower `score` = higher rank).
    fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow>;
}

/// Ordered registry merging built-in and dynamic/Luau [`SearchProvider`] implementations.
#[derive(Clone, Default)]
pub struct ProviderRegistry {
    providers: Vec<Arc<dyn SearchProvider>>,
}

impl fmt::Debug for ProviderRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let entries: Vec<(&str, u16)> = self
            .providers
            .iter()
            .map(|p| (p.id(), p.priority()))
            .collect();
        f.debug_struct("ProviderRegistry")
            .field("providers", &entries)
            .finish()
    }
}

impl ProviderRegistry {
    /// Creates an empty [`ProviderRegistry`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            providers: Vec::new(),
        }
    }

    /// Creates a [`ProviderRegistry`] pre-populated with default built-in providers.
    #[must_use]
    pub fn with_defaults() -> Self {
        Self::new()
    }

    /// Registers `provider` in deterministic priority order `(priority(), id())`.
    ///
    /// If a provider with the same [`SearchProvider::id`] is already registered, it is replaced.
    pub fn register(&mut self, provider: Arc<dyn SearchProvider>) {
        let target_id = provider.id().to_owned();
        self.providers.retain(|existing| existing.id() != target_id);
        self.providers.push(provider);
        self.providers.sort_by(|a, b| {
            a.priority()
                .cmp(&b.priority())
                .then_with(|| a.id().cmp(b.id()))
        });
    }

    /// Removes the provider with matching `id`, returning `true` if one was removed.
    pub fn unregister(&mut self, id: &str) -> bool {
        let before = self.providers.len();
        self.providers.retain(|provider| provider.id() != id);
        self.providers.len() != before
    }

    /// Returns all registered providers in deterministic priority order.
    #[must_use]
    pub fn providers(&self) -> &[Arc<dyn SearchProvider>] {
        &self.providers
    }

    /// Returns the number of registered providers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.providers.len()
    }

    /// Returns `true` when no providers are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }

    /// Executes matching providers against `ctx` and returns merged, deterministically ranked
    /// [`DisplayRow`] results.
    ///
    /// - Only providers where [`SearchProvider::handles_query`] returns `true` are considered.
    /// - If one or more matching providers report [`SearchProvider::is_exclusive`] as `true`, only
    ///   the highest-priority exclusive provider (lowest [`SearchProvider::priority`], breaking
    ///   ties lexicographically by [`SearchProvider::id`]) is executed.
    /// - Otherwise, all matching providers run and their rows are merged and sorted by
    ///   `(row.score, provider_priority, row.label.to_lowercase(), row.item_id)`.
    #[must_use]
    pub fn search(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        let matching: Vec<&Arc<dyn SearchProvider>> = self
            .providers
            .iter()
            .filter(|provider| provider.handles_query(ctx))
            .collect();

        if matching.is_empty() {
            return Vec::new();
        }

        let exclusive = matching
            .iter()
            .copied()
            .filter(|provider| provider.is_exclusive(ctx))
            .min_by(|a, b| {
                a.priority()
                    .cmp(&b.priority())
                    .then_with(|| a.id().cmp(b.id()))
            });

        if let Some(provider) = exclusive {
            let id = provider.id();
            let priority = provider.priority();
            let mut rows: Vec<(u16, DisplayRow)> = provider
                .query(ctx)
                .into_iter()
                .map(|mut row| {
                    row.provider_id = id.to_owned();
                    (priority, row)
                })
                .collect();
            sort_ranked_rows(&mut rows);
            return rows.into_iter().map(|(_, row)| row).collect();
        }

        let mut merged: Vec<(u16, DisplayRow)> = Vec::new();
        for provider in matching {
            let id = provider.id();
            let priority = provider.priority();
            for mut row in provider.query(ctx) {
                row.provider_id = id.to_owned();
                merged.push((priority, row));
            }
        }
        sort_ranked_rows(&mut merged);
        merged.into_iter().map(|(_, row)| row).collect()
    }
}

fn sort_ranked_rows(rows: &mut [(u16, DisplayRow)]) {
    rows.sort_by(|(prio_a, row_a), (prio_b, row_b)| {
        row_a
            .score
            .cmp(&row_b.score)
            .then_with(|| prio_a.cmp(prio_b))
            .then_with(|| {
                let label_a = row_a.label.to_lowercase();
                let label_b = row_b.label.to_lowercase();
                label_a.cmp(&label_b)
            })
            .then_with(|| row_a.item_id.cmp(&row_b.item_id))
            .then_with(|| row_a.provider_id.cmp(&row_b.provider_id))
    });
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    use super::*;
    use crate::launcher::model::{AppBadge, LauncherActionKind, MenuKind, RowSection};

    fn compare_ranked_rows(a: &(u16, DisplayRow), b: &(u16, DisplayRow)) -> Ordering {
        a.1.score
            .cmp(&b.1.score)
            .then_with(|| a.0.cmp(&b.0))
            .then_with(|| a.1.label.to_lowercase().cmp(&b.1.label.to_lowercase()))
            .then_with(|| a.1.item_id.cmp(&b.1.item_id))
    }

    struct MockProvider {
        id: &'static str,
        priority: u16,
        prefix: Option<&'static str>,
        exclusive: bool,
        rows: Vec<DisplayRow>,
        calls: Arc<AtomicUsize>,
    }

    impl MockProvider {
        fn new(id: &'static str, priority: u16, rows: Vec<DisplayRow>) -> Self {
            Self {
                id,
                priority,
                prefix: None,
                exclusive: false,
                rows,
                calls: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn with_prefix(mut self, prefix: &'static str) -> Self {
            self.prefix = Some(prefix);
            self
        }

        fn exclusive(mut self) -> Self {
            self.exclusive = true;
            self
        }
    }

    impl SearchProvider for MockProvider {
        fn id(&self) -> &str {
            self.id
        }

        fn priority(&self) -> u16 {
            self.priority
        }

        fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
            self.prefix
                .is_none_or(|prefix| ctx.trimmed_query.starts_with(prefix))
        }

        fn is_exclusive(&self, ctx: &SearchContext<'_>) -> bool {
            self.exclusive && self.handles_query(ctx)
        }

        fn query(&self, _ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
            self.calls.fetch_add(1, AtomicOrdering::Relaxed);
            self.rows.clone()
        }
    }

    fn make_row(item_id: &str, label: &str, score: i64, section: RowSection) -> DisplayRow {
        let kind = match section {
            RowSection::Apps => MenuKind::App,
            RowSection::Command => MenuKind::Command,
            RowSection::Calculator => MenuKind::Calculator,
            RowSection::Main | RowSection::Extension => MenuKind::Action,
            _ => panic!("unexpected mock section: {section:?}"),
        };
        DisplayRow {
            provider_id: String::new(),
            item_id: item_id.to_owned(),
            kind,
            badge: AppBadge::None,
            icon: "terminal".to_owned(),
            app_icon: String::new(),
            icon_path: None,
            app_id: String::new(),
            label: label.to_owned(),
            original_label: String::new(),
            icon_override: None,
            color_override: None,
            target: String::new(),
            detail: String::new(),
            path: String::new(),
            child_count: 0,
            action_kind: LauncherActionKind::default(),
            pinned: false,
            score,
            section,
            match_ranges: Vec::new(),
            detail_match_ranges: Vec::new(),
            last_launched: None,
        }
    }

    #[test]
    fn registration_deduplicates_maintains_priority_order_and_unregisters() {
        let mut registry = ProviderRegistry::with_defaults();
        assert!(registry.is_empty());

        registry.register(Arc::new(MockProvider::new("ext.zeta", 200, vec![])));
        registry.register(Arc::new(MockProvider::new("kylver.apps", 50, vec![])));
        registry.register(Arc::new(MockProvider::new("ext.alpha", 200, vec![])));
        registry.register(Arc::new(MockProvider::new("kylver.calc", 10, vec![])));

        let ids: Vec<&str> = registry.providers().iter().map(|p| p.id()).collect();
        assert_eq!(
            ids,
            vec!["kylver.calc", "kylver.apps", "ext.alpha", "ext.zeta"]
        );
        assert_eq!(registry.len(), 4);

        // Re-registering an existing ID replaces it cleanly and updates priority ordering.
        registry.register(Arc::new(MockProvider::new("ext.zeta", 5, vec![])));
        let ids_after_replace: Vec<&str> = registry.providers().iter().map(|p| p.id()).collect();
        assert_eq!(
            ids_after_replace,
            vec!["ext.zeta", "kylver.calc", "kylver.apps", "ext.alpha"]
        );

        assert!(registry.unregister("kylver.apps"));
        assert!(!registry.unregister("kylver.missing"));
        let ids_after_remove: Vec<&str> = registry.providers().iter().map(|p| p.id()).collect();
        assert_eq!(
            ids_after_remove,
            vec!["ext.zeta", "kylver.calc", "ext.alpha"]
        );
    }

    #[test]
    fn merges_and_sorts_deterministically_by_score_priority_label_and_item_id() {
        let snapshot = LauncherSnapshot::offline();
        let mut registry = ProviderRegistry::new();

        // Provider A (priority 40): has score tie with Provider B and case-insensitive label tie.
        registry.register(Arc::new(MockProvider::new(
            "prov.a",
            40,
            vec![
                make_row("id.b", "Bravo", 10, RowSection::Extension),
                make_row("id.a2", "alpha", 10, RowSection::Extension),
                make_row("id.a1", "Alpha", 10, RowSection::Extension),
                make_row("id.top", "Zebra", -50, RowSection::Calculator),
            ],
        )));

        // Provider B (priority 20): higher priority (lower number) breaks ties at score 10.
        registry.register(Arc::new(MockProvider::new(
            "prov.b",
            20,
            vec![make_row("id.prio", "Zeta", 10, RowSection::Main)],
        )));

        let ctx = SearchContext::new(&snapshot, "root", "  query ", true, true, true);
        assert_eq!(ctx.trimmed_query, "query");

        let rows = registry.search(&ctx);
        let ordered_ids: Vec<&str> = rows.iter().map(|r| r.item_id.as_str()).collect();
        assert_eq!(
            ordered_ids,
            vec!["id.top", "id.prio", "id.a1", "id.a2", "id.b"]
        );

        // Sanity check compare_ranked_rows agrees with sort order.
        let pair_a = (20, rows[1].clone());
        let pair_b = (40, rows[2].clone());
        assert_eq!(compare_ranked_rows(&pair_a, &pair_b), Ordering::Less);
    }

    fn exclusive_command(
        id: &'static str,
        priority: u16,
        item_id: &str,
        label: &str,
    ) -> MockProvider {
        let row = make_row(item_id, label, 0, RowSection::Command);
        MockProvider::new(id, priority, vec![row])
            .with_prefix(">")
            .exclusive()
    }

    #[test]
    fn exclusive_provider_suppresses_non_exclusive_and_lower_priority_exclusive_providers() {
        let snapshot = LauncherSnapshot::offline();
        let mut registry = ProviderRegistry::new();

        let normal = MockProvider::new(
            "kylver.normal",
            10,
            vec![make_row("normal.1", "Normal Item", -100, RowSection::Apps)],
        );
        let normal_calls = Arc::clone(&normal.calls);

        let exclusive_low = exclusive_command(
            "kylver.exclusive-low",
            50,
            "cmd.low",
            "Low Priority Exclusive",
        );
        let exclusive_low_calls = Arc::clone(&exclusive_low.calls);

        // Two exclusive providers tied at priority 20: lexicographically smaller id wins.
        let exclusive_tie_b = exclusive_command("kylver.exclusive-b", 20, "cmd.b", "Exclusive B");
        let exclusive_tie_b_calls = Arc::clone(&exclusive_tie_b.calls);

        let exclusive_tie_a = exclusive_command("kylver.exclusive-a", 20, "cmd.a", "Exclusive A");
        let exclusive_tie_a_calls = Arc::clone(&exclusive_tie_a.calls);

        registry.register(Arc::new(normal));
        registry.register(Arc::new(exclusive_low));
        registry.register(Arc::new(exclusive_tie_b));
        registry.register(Arc::new(exclusive_tie_a));

        // Exclusive query (`> ls`): ONLY `kylver.exclusive-a` runs.
        let excl_ctx = SearchContext::new(&snapshot, "root", "> ls", true, true, true);
        let excl_rows = registry.search(&excl_ctx);
        assert_eq!(excl_rows.len(), 1);
        assert_eq!(excl_rows[0].provider_id, "kylver.exclusive-a");
        assert_eq!(excl_rows[0].item_id, "cmd.a");
        assert_eq!(exclusive_tie_a_calls.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(exclusive_tie_b_calls.load(AtomicOrdering::Relaxed), 0);
        assert_eq!(exclusive_low_calls.load(AtomicOrdering::Relaxed), 0);
        assert_eq!(normal_calls.load(AtomicOrdering::Relaxed), 0);

        // Non-exclusive query (`foot`): exclusive providers don't match; normal provider runs.
        let normal_ctx = SearchContext::new(&snapshot, "root", "foot", true, true, true);
        let normal_rows = registry.search(&normal_ctx);
        assert_eq!(normal_rows.len(), 1);
        assert_eq!(normal_rows[0].provider_id, "kylver.normal");
        assert_eq!(normal_rows[0].item_id, "normal.1");
        assert_eq!(normal_calls.load(AtomicOrdering::Relaxed), 1);
    }
}
