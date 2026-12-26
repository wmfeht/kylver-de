// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use kylver_luau::{NormalizedPredicate, PredicateKind};

use crate::launcher::LauncherSnapshot;
use crate::launcher::conflicts::{
    ConflictFallback, LauncherProviderDiagnostics, ProviderConflictDiagnostic,
    collect_predicate_claims, longest_matching_prefix,
};
use crate::launcher::model::DisplayRow;

pub const DEFAULT_PROVIDER_PRIORITY: u16 = 100;

#[derive(Clone, Copy, Debug)]
pub struct SearchContext<'a> {
    pub snapshot: &'a LauncherSnapshot,
    pub active_menu: &'a str,
    pub raw_query: &'a str,
    pub trimmed_query: &'a str,
    pub show_open_windows: bool,
    pub enable_calculator: bool,
    pub enable_command_runner: bool,
    pub now_unix: u64,
}

impl<'a> SearchContext<'a> {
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

    #[must_use]
    pub fn feature_enabled_for(&self, provider_id: &str) -> bool {
        match provider_id {
            "kylver.open-windows" | "kylver.windows" => self.show_open_windows,
            "kylver.calculator" => self.enable_calculator,
            "kylver.command-runner" => self.enable_command_runner,
            "kylver.recent-files" | "kylver.files" => {
                self.snapshot.recent_files_status != crate::launcher::RecentFilesStatus::Disabled
            }
            _ => true,
        }
    }
}

pub trait SearchProvider: Send + Sync {
    fn id(&self) -> &str;

    fn priority(&self) -> u16 {
        DEFAULT_PROVIDER_PRIORITY
    }

    fn is_built_in(&self) -> bool {
        false
    }

    fn participates_in_general_search(&self) -> bool {
        true
    }

    fn predicates(&self) -> Vec<NormalizedPredicate> {
        Vec::new()
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool;

    fn is_exclusive(&self, _ctx: &SearchContext<'_>) -> bool {
        false
    }

    fn dynamic_predicate(&self, ctx: &SearchContext<'_>) -> Option<NormalizedPredicate> {
        if self.is_exclusive(ctx) {
            self.predicates()
                .into_iter()
                .find(|p| p.kind == PredicateKind::Named)
                .or_else(|| NormalizedPredicate::named(&format!("dynamic.{}", self.id())).ok())
        } else {
            None
        }
    }

    fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow>;

    fn query_with_predicate(
        &self,
        ctx: &SearchContext<'_>,
        _predicate: Option<&NormalizedPredicate>,
    ) -> Vec<DisplayRow> {
        self.query(ctx)
    }

    fn query_checked(
        &self,
        ctx: &SearchContext<'_>,
        predicate: Option<&NormalizedPredicate>,
    ) -> Result<Vec<DisplayRow>, String> {
        Ok(self.query_with_predicate(ctx, predicate))
    }
}

#[derive(Clone)]
enum PredicateRoute {
    Provider(Arc<dyn SearchProvider>),
    BuiltInFallback(Arc<dyn SearchProvider>),
    LiteralSearch,
    Disabled,
}

#[derive(Clone, Default)]
pub struct ProviderRegistry {
    defaults: Vec<Arc<dyn SearchProvider>>,
    replacements: Vec<Arc<dyn SearchProvider>>,
    providers: Vec<Arc<dyn SearchProvider>>,
    default_predicates: BTreeMap<NormalizedPredicate, Arc<dyn SearchProvider>>,
    prefix_routes: BTreeMap<NormalizedPredicate, PredicateRoute>,
    named_routes: BTreeMap<NormalizedPredicate, PredicateRoute>,
    disabled_ids: BTreeSet<String>,
    diagnostics: LauncherProviderDiagnostics,
    generation: u64,
}

impl fmt::Debug for ProviderRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let entries: Vec<(&str, u16)> = self
            .providers
            .iter()
            .map(|p| (p.id(), p.priority()))
            .collect();
        f.debug_struct("ProviderRegistry")
            .field("generation", &self.generation)
            .field("providers", &entries)
            .field("conflicts", &self.diagnostics.conflicts.len())
            .finish()
    }
}

impl ProviderRegistry {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            defaults: Vec::new(),
            replacements: Vec::new(),
            providers: Vec::new(),
            default_predicates: BTreeMap::new(),
            prefix_routes: BTreeMap::new(),
            named_routes: BTreeMap::new(),
            disabled_ids: BTreeSet::new(),
            diagnostics: LauncherProviderDiagnostics {
                conflicts: Vec::new(),
                errors: Vec::new(),
            },
            generation: 1,
        }
    }

    #[must_use]
    pub fn with_defaults() -> Self {
        Self::new()
    }

    #[must_use]
    pub fn from_defaults_and_replacements(
        defaults: Vec<Arc<dyn SearchProvider>>,
        replacements: Vec<Arc<dyn SearchProvider>>,
        disabled_ids: BTreeSet<String>,
    ) -> Self {
        let mut registry = Self::new();
        registry.defaults = defaults;
        registry.replacements = replacements;
        registry.disabled_ids = disabled_ids;
        registry.resolve();
        registry
    }

    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[must_use]
    pub const fn diagnostics(&self) -> &LauncherProviderDiagnostics {
        &self.diagnostics
    }

    pub fn set_disabled_ids(&mut self, disabled_ids: BTreeSet<String>) {
        self.disabled_ids = disabled_ids;
        self.resolve();
    }

    pub fn register_default(&mut self, provider: Arc<dyn SearchProvider>) {
        upsert_provider(&mut self.defaults, provider);
        self.resolve();
    }

    pub fn register(&mut self, provider: Arc<dyn SearchProvider>) {
        if provider.is_built_in() {
            upsert_provider(&mut self.defaults, provider);
        } else {
            upsert_provider(&mut self.replacements, provider);
        }
        self.resolve();
    }

    pub fn unregister(&mut self, id: &str) -> bool {
        let before_def = self.defaults.len();
        let before_rep = self.replacements.len();
        self.defaults.retain(|p| p.id() != id);
        self.replacements.retain(|p| p.id() != id);
        let removed = before_def != self.defaults.len() || before_rep != self.replacements.len();
        if removed {
            self.resolve();
        }
        removed
    }

    pub fn replace_atomic(
        &mut self,
        defaults: Vec<Arc<dyn SearchProvider>>,
        replacements: Vec<Arc<dyn SearchProvider>>,
        disabled_ids: BTreeSet<String>,
    ) {
        let next_gen = self.generation.wrapping_add(1).max(1);
        self.defaults = defaults;
        self.replacements = replacements;
        self.disabled_ids = disabled_ids;
        self.resolve();
        self.generation = next_gen;
    }

    #[must_use]
    pub fn providers(&self) -> &[Arc<dyn SearchProvider>] {
        &self.providers
    }

    #[must_use]
    pub fn defaults(&self) -> &[Arc<dyn SearchProvider>] {
        &self.defaults
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.providers.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }

    #[must_use]
    pub fn default_for_id(&self, id: &str) -> Option<&Arc<dyn SearchProvider>> {
        self.defaults.iter().find(|p| p.id() == id)
    }

    #[must_use]
    pub fn has_conflict_for_query(&self, query: &str) -> bool {
        self.diagnostics.conflict_for_query(query).is_some()
    }

    #[must_use]
    pub fn search(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        self.search_with_diagnostics(ctx).0
    }

    #[must_use]
    pub fn search_with_diagnostics(
        &self,
        ctx: &SearchContext<'_>,
    ) -> (Vec<DisplayRow>, LauncherProviderDiagnostics) {
        let mut runtime_diag = self.diagnostics.clone();
        if let Some((pred, route)) = longest_matching_prefix(&self.prefix_routes, ctx.trimmed_query)
        {
            let rows =
                self.run_predicate_route(PredicateTarget { pred, route }, ctx, &mut runtime_diag);
            return (rows, runtime_diag);
        }

        let rows = self.run_general_or_dynamic(ctx, &mut runtime_diag);
        (rows, runtime_diag)
    }

    fn resolve(&mut self) {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.default_predicates.clear();
        self.prefix_routes.clear();
        self.named_routes.clear();
        self.diagnostics = LauncherProviderDiagnostics::default();

        for def in &self.defaults {
            for pred in def.predicates() {
                self.default_predicates.insert(pred, Arc::clone(def));
            }
        }

        let active_replacements = self.active_replacements();
        let claims = collect_active_claims(&active_replacements);
        self.populate_predicate_routes(&claims, &active_replacements);
        self.providers =
            build_effective_providers(&self.defaults, &active_replacements, &self.disabled_ids);
    }

    fn active_replacements(&self) -> BTreeMap<String, Arc<dyn SearchProvider>> {
        self.replacements
            .iter()
            .filter(|rep| !self.disabled_ids.contains(rep.id()))
            .map(|rep| (rep.id().to_owned(), Arc::clone(rep)))
            .collect()
    }

    fn populate_predicate_routes(
        &mut self,
        claims: &BTreeMap<NormalizedPredicate, BTreeSet<String>>,
        active_replacements: &BTreeMap<String, Arc<dyn SearchProvider>>,
    ) {
        let mut all_predicates: BTreeSet<NormalizedPredicate> =
            self.default_predicates.keys().cloned().collect();
        all_predicates.extend(claims.keys().cloned());

        let mut env = RouteEnv {
            active_replacements,
            disabled_ids: &self.disabled_ids,
            diagnostics: &mut self.diagnostics,
        };
        for pred in all_predicates {
            let route = resolve_predicate_route(
                &pred,
                claims.get(&pred),
                self.default_predicates.get(&pred),
                &mut env,
            );
            match pred.kind {
                PredicateKind::Prefix => {
                    self.prefix_routes.insert(pred, route);
                }
                PredicateKind::Named => {
                    self.named_routes.insert(pred, route);
                }
            }
        }
    }

    fn run_predicate_route(
        &self,
        target: PredicateTarget<'_>,
        ctx: &SearchContext<'_>,
        diag: &mut LauncherProviderDiagnostics,
    ) -> Vec<DisplayRow> {
        let PredicateTarget { pred, route } = target;
        match route {
            PredicateRoute::Disabled => Vec::new(),
            PredicateRoute::LiteralSearch => self.run_literal_built_in_search(ctx, diag),
            PredicateRoute::BuiltInFallback(def) => {
                if !self.provider_can_run(def, ctx) {
                    if self
                        .diagnostics
                        .conflicts
                        .iter()
                        .any(|c| c.predicate == pred.canonical)
                    {
                        return Vec::new();
                    }
                    return self.run_literal_built_in_search(ctx, diag);
                }
                if !def.handles_query(ctx) {
                    return Vec::new();
                }
                exec_provider_ranked(def, ctx, Some(pred), diag)
            }
            PredicateRoute::Provider(provider) => {
                if !ctx.feature_enabled_for(provider.id()) {
                    return Vec::new();
                }
                match provider.query_checked(ctx, Some(pred)) {
                    Ok(rows) => rank_single_provider(provider.id(), provider.priority(), rows),
                    Err(msg) => {
                        diag.record_error(provider.id(), msg);
                        self.run_default_fallback(pred, ctx, diag)
                    }
                }
            }
        }
    }

    fn provider_can_run(
        &self,
        provider: &Arc<dyn SearchProvider>,
        ctx: &SearchContext<'_>,
    ) -> bool {
        !self.disabled_ids.contains(provider.id()) && ctx.feature_enabled_for(provider.id())
    }

    fn run_default_fallback(
        &self,
        pred: &NormalizedPredicate,
        ctx: &SearchContext<'_>,
        diag: &mut LauncherProviderDiagnostics,
    ) -> Vec<DisplayRow> {
        let Some(def) = self.default_predicates.get(pred) else {
            return self.run_literal_built_in_search(ctx, diag);
        };
        if !self.provider_can_run(def, ctx) || !def.handles_query(ctx) {
            return Vec::new();
        }
        exec_provider_ranked(def, ctx, Some(pred), diag)
    }

    fn run_general_or_dynamic(
        &self,
        ctx: &SearchContext<'_>,
        diag: &mut LauncherProviderDiagnostics,
    ) -> Vec<DisplayRow> {
        let matching: Vec<&Arc<dyn SearchProvider>> = self
            .providers
            .iter()
            .filter(|provider| provider.handles_query(ctx))
            .collect();
        if matching.is_empty() {
            return Vec::new();
        }

        let exclusive: Vec<&Arc<dyn SearchProvider>> = matching
            .iter()
            .copied()
            .filter(|provider| provider.is_exclusive(ctx))
            .collect();

        if exclusive.len() == 1 {
            let provider = exclusive[0];
            let pred = provider.dynamic_predicate(ctx);
            return match provider.query_checked(ctx, pred.as_ref()) {
                Ok(rows) => rank_single_provider(provider.id(), provider.priority(), rows),
                Err(msg) => {
                    diag.record_error(provider.id(), msg);
                    match pred.as_ref() {
                        Some(p) => self.run_default_fallback(p, ctx, diag),
                        None => Vec::new(),
                    }
                }
            };
        }

        if exclusive.len() > 1 {
            let ids: Vec<String> = exclusive.iter().map(|p| p.id().to_owned()).collect();
            let pred = NormalizedPredicate::named("dynamic.exclusive")
                .expect("static named predicate is valid");
            diag.upsert_conflict(ProviderConflictDiagnostic::new(
                &pred,
                ids,
                ConflictFallback::LiteralSearch,
            ));
            return self.run_literal_built_in_search(ctx, diag);
        }

        self.merge_providers(&matching, ctx, diag)
    }

    fn run_literal_built_in_search(
        &self,
        ctx: &SearchContext<'_>,
        diag: &mut LauncherProviderDiagnostics,
    ) -> Vec<DisplayRow> {
        let matching: Vec<&Arc<dyn SearchProvider>> = self
            .defaults
            .iter()
            .filter(|p| {
                self.provider_can_run(p, ctx)
                    && p.participates_in_general_search()
                    && p.handles_query(ctx)
                    && !p.is_exclusive(ctx)
            })
            .collect();
        self.merge_providers(&matching, ctx, diag)
    }

    fn merge_providers(
        &self,
        matching: &[&Arc<dyn SearchProvider>],
        ctx: &SearchContext<'_>,
        diag: &mut LauncherProviderDiagnostics,
    ) -> Vec<DisplayRow> {
        let mut merged: Vec<(u16, DisplayRow)> = Vec::new();
        for provider in matching {
            self.collect_provider_rows(provider, ctx, (diag, &mut merged));
        }
        sort_ranked_rows(&mut merged);
        merged.into_iter().map(|(_, row)| row).collect()
    }

    fn collect_provider_rows(
        &self,
        provider: &Arc<dyn SearchProvider>,
        ctx: &SearchContext<'_>,
        (diag, out): (
            &mut LauncherProviderDiagnostics,
            &mut Vec<(u16, DisplayRow)>,
        ),
    ) {
        match provider.query_checked(ctx, None) {
            Ok(rows) => push_tagged_rows(out, provider.id(), provider.priority(), rows),
            Err(msg) => {
                diag.record_error(provider.id(), msg);
                if let Some(def) = self.default_for_id(provider.id())
                    && def.handles_query(ctx)
                {
                    push_tagged_rows(out, def.id(), def.priority(), def.query(ctx));
                }
            }
        }
    }
}

struct PredicateTarget<'a> {
    pred: &'a NormalizedPredicate,
    route: &'a PredicateRoute,
}

struct RouteEnv<'a> {
    active_replacements: &'a BTreeMap<String, Arc<dyn SearchProvider>>,
    disabled_ids: &'a BTreeSet<String>,
    diagnostics: &'a mut LauncherProviderDiagnostics,
}

fn collect_active_claims(
    active_replacements: &BTreeMap<String, Arc<dyn SearchProvider>>,
) -> BTreeMap<NormalizedPredicate, BTreeSet<String>> {
    let inputs: Vec<(String, Vec<NormalizedPredicate>)> = active_replacements
        .values()
        .map(|p| (p.id().to_owned(), p.predicates()))
        .collect();
    collect_predicate_claims(&inputs)
}

fn build_effective_providers(
    defaults: &[Arc<dyn SearchProvider>],
    active_replacements: &BTreeMap<String, Arc<dyn SearchProvider>>,
    disabled_ids: &BTreeSet<String>,
) -> Vec<Arc<dyn SearchProvider>> {
    let mut effective: Vec<Arc<dyn SearchProvider>> = defaults
        .iter()
        .filter(|def| {
            !disabled_ids.contains(def.id()) && !active_replacements.contains_key(def.id())
        })
        .cloned()
        .collect();
    effective.extend(active_replacements.values().cloned());
    effective.sort_by(|a, b| {
        a.priority()
            .cmp(&b.priority())
            .then_with(|| a.id().cmp(b.id()))
    });
    effective
}

fn resolve_predicate_route(
    pred: &NormalizedPredicate,
    claimants: Option<&BTreeSet<String>>,
    default_provider: Option<&Arc<dyn SearchProvider>>,
    env: &mut RouteEnv<'_>,
) -> PredicateRoute {
    let count = claimants.map_or(0, BTreeSet::len);
    match count {
        0 => default_route(default_provider, env.disabled_ids),
        1 => single_replacement_route(claimants, env.active_replacements),
        _ => conflict_route(pred, claimants, default_provider, env),
    }
}

fn default_route(
    default_provider: Option<&Arc<dyn SearchProvider>>,
    disabled_ids: &BTreeSet<String>,
) -> PredicateRoute {
    match default_provider {
        Some(def) if !disabled_ids.contains(def.id()) => {
            PredicateRoute::BuiltInFallback(Arc::clone(def))
        }
        _ => PredicateRoute::Disabled,
    }
}

fn single_replacement_route(
    claimants: Option<&BTreeSet<String>>,
    active_replacements: &BTreeMap<String, Arc<dyn SearchProvider>>,
) -> PredicateRoute {
    let Some(id) = claimants.and_then(|set| set.iter().next()) else {
        return PredicateRoute::Disabled;
    };
    active_replacements
        .get(id)
        .map_or(PredicateRoute::Disabled, |p| {
            PredicateRoute::Provider(Arc::clone(p))
        })
}

fn conflict_route(
    pred: &NormalizedPredicate,
    claimants: Option<&BTreeSet<String>>,
    default_provider: Option<&Arc<dyn SearchProvider>>,
    env: &mut RouteEnv<'_>,
) -> PredicateRoute {
    let ids: Vec<String> = claimants
        .map(|s| s.iter().cloned().collect())
        .unwrap_or_default();
    let (fallback, route) = match default_provider {
        Some(def) if env.disabled_ids.contains(def.id()) => {
            (ConflictFallback::Disabled, PredicateRoute::Disabled)
        }
        Some(def) => (
            ConflictFallback::BuiltIn {
                provider_id: def.id().to_owned(),
            },
            PredicateRoute::BuiltInFallback(Arc::clone(def)),
        ),
        None => (
            ConflictFallback::LiteralSearch,
            PredicateRoute::LiteralSearch,
        ),
    };
    env.diagnostics
        .upsert_conflict(ProviderConflictDiagnostic::new(pred, ids, fallback));
    route
}

fn push_tagged_rows(
    out: &mut Vec<(u16, DisplayRow)>,
    id: &str,
    priority: u16,
    rows: Vec<DisplayRow>,
) {
    for mut row in rows {
        row.provider_id = id.to_owned();
        out.push((priority, row));
    }
}

fn exec_provider_ranked(
    provider: &Arc<dyn SearchProvider>,
    ctx: &SearchContext<'_>,
    pred: Option<&NormalizedPredicate>,
    diag: &mut LauncherProviderDiagnostics,
) -> Vec<DisplayRow> {
    match provider.query_checked(ctx, pred) {
        Ok(rows) => rank_single_provider(provider.id(), provider.priority(), rows),
        Err(msg) => {
            diag.record_error(provider.id(), msg);
            Vec::new()
        }
    }
}

fn upsert_provider(list: &mut Vec<Arc<dyn SearchProvider>>, provider: Arc<dyn SearchProvider>) {
    let target_id = provider.id().to_owned();
    list.retain(|existing| existing.id() != target_id);
    list.push(provider);
}

fn rank_single_provider(id: &str, priority: u16, rows: Vec<DisplayRow>) -> Vec<DisplayRow> {
    let mut tagged: Vec<(u16, DisplayRow)> = rows
        .into_iter()
        .map(|mut row| {
            row.provider_id = id.to_owned();
            (priority, row)
        })
        .collect();
    sort_ranked_rows(&mut tagged);
    tagged.into_iter().map(|(_, row)| row).collect()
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
        predicates: Vec<NormalizedPredicate>,
        exclusive: bool,
        built_in: bool,
        rows: Vec<DisplayRow>,
        calls: Arc<AtomicUsize>,
    }

    impl MockProvider {
        fn new(id: &'static str, priority: u16, rows: Vec<DisplayRow>) -> Self {
            Self {
                id,
                priority,
                prefix: None,
                predicates: Vec::new(),
                exclusive: false,
                built_in: false,
                rows,
                calls: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn with_prefix(mut self, prefix: &'static str) -> Self {
            self.prefix = Some(prefix);
            self.predicates
                .push(NormalizedPredicate::prefix(prefix).expect("valid prefix"));
            self
        }

        fn built_in(mut self) -> Self {
            self.built_in = true;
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

        fn is_built_in(&self) -> bool {
            self.built_in
        }

        fn predicates(&self) -> Vec<NormalizedPredicate> {
            self.predicates.clone()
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

        let pair_a = (20, rows[1].clone());
        let pair_b = (40, rows[2].clone());
        assert_eq!(compare_ranked_rows(&pair_a, &pair_b), Ordering::Less);
    }

    #[test]
    fn conflicting_exclusive_providers_fall_back_to_built_in_without_running_claimants() {
        let snapshot = LauncherSnapshot::offline();
        let mut registry = ProviderRegistry::new();

        let builtin = MockProvider::new(
            "kylver.command-runner",
            10,
            vec![make_row("cmd.builtin", "Built-in", 0, RowSection::Command)],
        )
        .with_prefix(">")
        .built_in()
        .exclusive();
        let builtin_calls = Arc::clone(&builtin.calls);

        let claim_a = MockProvider::new(
            "user.cmd-a",
            1,
            vec![make_row("cmd.a", "Claim A", 0, RowSection::Command)],
        )
        .with_prefix(">")
        .exclusive();
        let claim_a_calls = Arc::clone(&claim_a.calls);

        let claim_b = MockProvider::new(
            "user.cmd-b",
            500,
            vec![make_row("cmd.b", "Claim B", 0, RowSection::Command)],
        )
        .with_prefix(">")
        .exclusive();
        let claim_b_calls = Arc::clone(&claim_b.calls);

        registry.register_default(Arc::new(builtin));
        registry.register(Arc::new(claim_a));
        registry.register(Arc::new(claim_b));

        assert_eq!(registry.diagnostics().conflicts.len(), 1);
        let conflict = &registry.diagnostics().conflicts[0];
        assert_eq!(conflict.predicate, "prefix:>");
        assert_eq!(conflict.provider_ids, vec!["user.cmd-a", "user.cmd-b"]);

        let ctx = SearchContext::new(&snapshot, "root", "> ls", true, true, true);
        let rows = registry.search(&ctx);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].item_id, "cmd.builtin");
        assert_eq!(builtin_calls.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(claim_a_calls.load(AtomicOrdering::Relaxed), 0);
        assert_eq!(claim_b_calls.load(AtomicOrdering::Relaxed), 0);
    }

    #[test]
    fn single_replacement_overrides_default_without_conflict() {
        let snapshot = LauncherSnapshot::offline();
        let mut registry = ProviderRegistry::new();

        let builtin = MockProvider::new(
            "kylver.command-runner",
            10,
            vec![make_row("cmd.builtin", "Built-in", 0, RowSection::Command)],
        )
        .with_prefix(">")
        .built_in()
        .exclusive();
        let builtin_calls = Arc::clone(&builtin.calls);

        let custom = MockProvider::new(
            "user.cmd",
            200,
            vec![make_row("cmd.custom", "Custom", 0, RowSection::Command)],
        )
        .with_prefix(">")
        .exclusive();
        let custom_calls = Arc::clone(&custom.calls);

        registry.register_default(Arc::new(builtin));
        registry.register(Arc::new(custom));

        assert!(registry.diagnostics().conflicts.is_empty());
        let ctx = SearchContext::new(&snapshot, "root", "> ls", true, true, true);
        let rows = registry.search(&ctx);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].item_id, "cmd.custom");
        assert_eq!(custom_calls.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(builtin_calls.load(AtomicOrdering::Relaxed), 0);
    }
}
