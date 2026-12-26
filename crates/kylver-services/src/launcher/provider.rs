// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kylver_luau::{NormalizedPredicate, PredicateKind};

use crate::launcher::conflicts::{
    ConflictFallback, LauncherProviderDiagnostics, ProviderConflictDiagnostic,
    ProviderRuntimeDiagnostic, longest_matching_prefix,
};
use crate::launcher::model::DisplayRow;
pub use crate::launcher::provider_context::{SearchContext, SearchFeatures};
use crate::launcher::provider_routing::{
    DynamicClaim, PredicateRoute, PredicateTarget, RouteEnv, build_effective_providers,
    collect_active_claims, collect_dynamic_claims, collect_predicate_map,
    collect_suppressed_defaults, compute_effective_disabled_ids, conflicted_named_fallback_ids,
    exec_provider_ranked, filter_active_bundled, filter_active_providers,
    provider_is_feature_enabled, push_tagged_rows, rank_single_provider,
    resolve_effective_dynamic_claims, resolve_predicate_route, sort_ranked_rows, upsert_provider,
};

pub const DEFAULT_PROVIDER_PRIORITY: u16 = 100;

static NEXT_REGISTRY_GENERATION: AtomicU64 = AtomicU64::new(1);

fn next_registry_generation() -> u64 {
    NEXT_REGISTRY_GENERATION.fetch_add(1, Ordering::Relaxed)
}

pub trait SearchProvider: Send + Sync {
    fn id(&self) -> &str;

    fn priority(&self) -> u16 {
        DEFAULT_PROVIDER_PRIORITY
    }

    fn is_built_in(&self) -> bool {
        false
    }

    fn is_bundled(&self) -> bool {
        self.is_built_in()
    }

    fn is_async(&self) -> bool {
        false
    }

    fn enabled_by_default(&self) -> bool {
        true
    }

    fn replaces(&self) -> Vec<String> {
        Vec::new()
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

    fn check_dynamic_claim(
        &self,
        ctx: &SearchContext<'_>,
    ) -> Result<Option<NormalizedPredicate>, String> {
        if self.is_exclusive(ctx) {
            Ok(self.dynamic_predicate(ctx))
        } else {
            Ok(None)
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
pub struct ProviderRegistry {
    defaults: Vec<Arc<dyn SearchProvider>>,
    bundled_defaults: Vec<Arc<dyn SearchProvider>>,
    replacements: Vec<Arc<dyn SearchProvider>>,
    providers: Vec<Arc<dyn SearchProvider>>,
    default_predicates: BTreeMap<NormalizedPredicate, Arc<dyn SearchProvider>>,
    bundled_predicates: BTreeMap<NormalizedPredicate, Arc<dyn SearchProvider>>,
    prefix_routes: BTreeMap<NormalizedPredicate, PredicateRoute>,
    named_routes: BTreeMap<NormalizedPredicate, PredicateRoute>,
    disabled_ids: BTreeSet<String>,
    effective_disabled_ids: BTreeSet<String>,
    load_errors: Vec<ProviderRuntimeDiagnostic>,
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

impl Default for ProviderRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ProviderRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            defaults: Vec::new(),
            bundled_defaults: Vec::new(),
            replacements: Vec::new(),
            providers: Vec::new(),
            default_predicates: BTreeMap::new(),
            bundled_predicates: BTreeMap::new(),
            prefix_routes: BTreeMap::new(),
            named_routes: BTreeMap::new(),
            disabled_ids: BTreeSet::new(),
            effective_disabled_ids: BTreeSet::new(),
            load_errors: Vec::new(),
            diagnostics: LauncherProviderDiagnostics {
                conflicts: Vec::new(),
                errors: Vec::new(),
            },
            generation: next_registry_generation(),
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
        let (bundled, user): (Vec<_>, Vec<_>) =
            replacements.into_iter().partition(|p| p.is_bundled());
        Self::from_layers(defaults, bundled, user, disabled_ids)
    }

    #[must_use]
    pub fn from_layers(
        defaults: Vec<Arc<dyn SearchProvider>>,
        bundled_defaults: Vec<Arc<dyn SearchProvider>>,
        replacements: Vec<Arc<dyn SearchProvider>>,
        disabled_ids: BTreeSet<String>,
    ) -> Self {
        let mut registry = Self::new();
        registry.defaults = defaults;
        registry.bundled_defaults = bundled_defaults;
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

    pub(crate) fn record_load_error(&mut self, provider_id: &str, message: impl Into<String>) {
        self.diagnostics.record_error(provider_id, message);
        self.load_errors = self.diagnostics.errors.clone();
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
        } else if provider.is_bundled() {
            upsert_provider(&mut self.bundled_defaults, provider);
        } else {
            upsert_provider(&mut self.replacements, provider);
        }
        self.resolve();
    }

    pub fn unregister(&mut self, id: &str) -> bool {
        let before_def = self.defaults.len();
        let before_bun = self.bundled_defaults.len();
        let before_rep = self.replacements.len();
        self.defaults.retain(|p| p.id() != id);
        self.bundled_defaults.retain(|p| p.id() != id);
        self.replacements.retain(|p| p.id() != id);
        let removed = before_def != self.defaults.len()
            || before_bun != self.bundled_defaults.len()
            || before_rep != self.replacements.len();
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
        let (bundled, user): (Vec<_>, Vec<_>) =
            replacements.into_iter().partition(|p| p.is_bundled());
        self.defaults = defaults;
        self.bundled_defaults = bundled;
        self.replacements = user;
        self.disabled_ids = disabled_ids;
        self.load_errors.clear();
        self.resolve();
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
    pub fn has_async_providers(&self) -> bool {
        self.providers.iter().any(|p| p.is_async())
    }

    #[must_use]
    pub fn default_for_id(&self, id: &str) -> Option<&Arc<dyn SearchProvider>> {
        if let Some(def) = self.defaults.iter().find(|p| p.id() == id) {
            return Some(def);
        }
        let rep = self
            .replacements
            .iter()
            .chain(self.bundled_defaults.iter())
            .find(|p| p.id() == id)?;
        for target_id in rep.replaces() {
            if let Some(def) = self.defaults.iter().find(|p| p.id() == target_id) {
                return Some(def);
            }
        }
        None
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
        self.generation = next_registry_generation();
        self.default_predicates = collect_predicate_map(self.defaults.iter());
        self.prefix_routes.clear();
        self.named_routes.clear();
        self.diagnostics = LauncherProviderDiagnostics::default();
        for err in &self.load_errors {
            self.diagnostics
                .record_error(&err.provider_id, err.message.clone());
        }

        self.effective_disabled_ids =
            compute_effective_disabled_ids(&self.bundled_defaults, &self.disabled_ids);
        let active_replacements =
            filter_active_providers(&self.replacements, &self.effective_disabled_ids);
        let active_bundled = filter_active_bundled(
            &self.bundled_defaults,
            &self.effective_disabled_ids,
            &active_replacements,
        );
        self.bundled_predicates = collect_predicate_map(active_bundled.values());
        let claims = collect_active_claims(&active_replacements);
        self.populate_predicate_routes(&claims, &active_replacements);
        let mut suppressed_defaults = collect_suppressed_defaults(
            &active_bundled,
            &active_replacements,
            &self.effective_disabled_ids,
        );
        for id in
            conflicted_named_fallback_ids(&self.named_routes, &claims, &self.effective_disabled_ids)
        {
            suppressed_defaults.remove(&id);
        }
        self.providers = build_effective_providers(
            &self.defaults,
            &active_bundled,
            &active_replacements,
            &suppressed_defaults,
        );
    }

    fn populate_predicate_routes(
        &mut self,
        claims: &BTreeMap<NormalizedPredicate, BTreeSet<String>>,
        active_replacements: &BTreeMap<String, Arc<dyn SearchProvider>>,
    ) {
        let mut all_predicates: BTreeSet<NormalizedPredicate> =
            self.default_predicates.keys().cloned().collect();
        all_predicates.extend(self.bundled_predicates.keys().cloned());
        all_predicates.extend(claims.keys().cloned());

        let mut env = RouteEnv {
            active_replacements,
            bundled_predicates: &self.bundled_predicates,
            default_predicates: &self.default_predicates,
            disabled_ids: &self.effective_disabled_ids,
            diagnostics: &mut self.diagnostics,
        };
        for pred in all_predicates {
            let route = resolve_predicate_route(&pred, claims.get(&pred), &mut env);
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
                if !self.provider_can_run(def, ctx) || !def.handles_query(ctx) {
                    return Vec::new();
                }
                exec_provider_ranked(def, ctx, Some(pred), diag)
            }
            PredicateRoute::Provider(provider) => {
                if !provider_is_feature_enabled(provider.as_ref(), ctx)
                    || !provider.handles_query(ctx)
                {
                    return Vec::new();
                }
                match provider.query_checked(ctx, Some(pred)) {
                    Ok(rows) => rank_single_provider(provider.id(), provider.priority(), rows),
                    Err(msg) => {
                        let terms = ctx.redaction_terms(Some(pred));
                        diag.record_sanitized_error(provider.id(), &msg, &terms);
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
        !self.effective_disabled_ids.contains(provider.id())
            && provider_is_feature_enabled(provider.as_ref(), ctx)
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

    fn is_conflicted_named_claimant(&self, provider: &Arc<dyn SearchProvider>) -> bool {
        if self.diagnostics.conflicts.is_empty() || provider.is_bundled() {
            return false;
        }
        provider.predicates().iter().any(|p| {
            p.kind == PredicateKind::Named
                && self.diagnostics.conflicts.iter().any(|c| {
                    c.predicate == p.canonical
                        && c.provider_ids.iter().any(|id| id == provider.id())
                })
        })
    }

    fn run_general_or_dynamic(
        &self,
        ctx: &SearchContext<'_>,
        diag: &mut LauncherProviderDiagnostics,
    ) -> Vec<DisplayRow> {
        let matching: Vec<&Arc<dyn SearchProvider>> = self
            .providers
            .iter()
            .filter(|provider| {
                provider_is_feature_enabled(provider.as_ref(), ctx)
                    && provider.handles_query(ctx)
                    && !self.is_conflicted_named_claimant(provider)
            })
            .collect();
        if matching.is_empty() {
            return Vec::new();
        }

        let claims = resolve_effective_dynamic_claims(collect_dynamic_claims(&matching, ctx, diag));
        if claims.len() > 1 {
            return self.run_dynamic_conflict(&claims, &matching, (ctx, diag));
        }
        if let Some(claim) = claims.first() {
            if is_additive_dynamic_claim(claim, ctx) {
                return self.merge_providers_with_claim(&matching, claim, (ctx, diag));
            }
            return self.run_single_exclusive(claim, ctx, diag);
        }

        self.merge_providers(&matching, ctx, diag)
    }

    fn run_single_exclusive(
        &self,
        claim: &DynamicClaim<'_>,
        ctx: &SearchContext<'_>,
        diag: &mut LauncherProviderDiagnostics,
    ) -> Vec<DisplayRow> {
        let provider = claim.provider;
        let pred = Some(&claim.predicate);
        match provider.query_checked(ctx, pred) {
            Ok(rows) => rank_single_provider(provider.id(), provider.priority(), rows),
            Err(msg) => {
                let terms = ctx.redaction_terms(pred);
                diag.record_sanitized_error(provider.id(), &msg, &terms);
                self.run_default_fallback(&claim.predicate, ctx, diag)
            }
        }
    }

    fn run_dynamic_conflict(
        &self,
        exclusive: &[DynamicClaim<'_>],
        matching: &[&Arc<dyn SearchProvider>],
        (ctx, diag): (&SearchContext<'_>, &mut LauncherProviderDiagnostics),
    ) -> Vec<DisplayRow> {
        let ids: Vec<String> = exclusive
            .iter()
            .map(|c| c.provider.id().to_owned())
            .collect();
        let first_pred = &exclusive[0].predicate;
        let same_pred = exclusive.iter().all(|c| &c.predicate == first_pred);
        if same_pred && let Some(def) = self.default_predicates.get(first_pred) {
            let fallback = if self.provider_can_run(def, ctx) {
                ConflictFallback::BuiltIn {
                    provider_id: def.id().to_owned(),
                }
            } else {
                ConflictFallback::Disabled
            };
            diag.upsert_conflict(ProviderConflictDiagnostic::new(
                first_pred,
                ids.clone(),
                fallback,
            ));
            if !def.is_exclusive(ctx) {
                return self.merge_additive_dynamic_conflict(
                    &AdditiveConflictFallback {
                        def,
                        predicate: first_pred,
                        matching,
                        claimant_ids: &ids,
                    },
                    ctx,
                    diag,
                );
            }
            return self.run_default_fallback(first_pred, ctx, diag);
        }

        let pred = if same_pred {
            first_pred.clone()
        } else {
            NormalizedPredicate::named("dynamic.exclusive")
                .expect("static named predicate is valid")
        };
        diag.upsert_conflict(ProviderConflictDiagnostic::new(
            &pred,
            ids,
            ConflictFallback::LiteralSearch,
        ));
        self.run_literal_built_in_search(ctx, diag)
    }

    fn merge_additive_dynamic_conflict(
        &self,
        target: &AdditiveConflictFallback<'_>,
        ctx: &SearchContext<'_>,
        diag: &mut LauncherProviderDiagnostics,
    ) -> Vec<DisplayRow> {
        let mut merged: Vec<(u16, DisplayRow)> = Vec::new();
        let mut sink = MergeSink {
            diag,
            out: &mut merged,
        };
        self.collect_default_for_additive_conflict(target, ctx, &mut sink);
        for provider in target.matching {
            if !target.excludes(provider) {
                let query_target = ProviderQuery {
                    provider,
                    predicate: None,
                };
                self.collect_provider_rows(query_target, ctx, &mut sink);
            }
        }
        sort_ranked_rows(&mut merged);
        merged.into_iter().map(|(_, row)| row).collect()
    }

    fn collect_default_for_additive_conflict(
        &self,
        target: &AdditiveConflictFallback<'_>,
        ctx: &SearchContext<'_>,
        sink: &mut MergeSink<'_>,
    ) {
        if !self.provider_can_run(target.def, ctx) || !target.def.handles_query(ctx) {
            return;
        }
        match target.def.query_checked(ctx, Some(target.predicate)) {
            Ok(rows) => push_tagged_rows(sink.out, target.def.id(), target.def.priority(), rows),
            Err(msg) => {
                let terms = ctx.redaction_terms(Some(target.predicate));
                sink.diag
                    .record_sanitized_error(target.def.id(), &msg, &terms);
            }
        }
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
        let mut sink = MergeSink {
            diag,
            out: &mut merged,
        };
        for provider in matching {
            let target = ProviderQuery {
                provider,
                predicate: None,
            };
            self.collect_provider_rows(target, ctx, &mut sink);
        }
        sort_ranked_rows(&mut merged);
        merged.into_iter().map(|(_, row)| row).collect()
    }

    fn merge_providers_with_claim(
        &self,
        matching: &[&Arc<dyn SearchProvider>],
        claim: &DynamicClaim<'_>,
        (ctx, diag): (&SearchContext<'_>, &mut LauncherProviderDiagnostics),
    ) -> Vec<DisplayRow> {
        let mut merged: Vec<(u16, DisplayRow)> = Vec::new();
        let mut sink = MergeSink {
            diag,
            out: &mut merged,
        };
        self.collect_provider_rows(
            ProviderQuery {
                provider: claim.provider,
                predicate: Some(&claim.predicate),
            },
            ctx,
            &mut sink,
        );
        for provider in matching {
            let shadowed_by_claim = provider.is_bundled()
                && !claim.provider.is_bundled()
                && provider.predicates().contains(&claim.predicate);
            if provider.id() != claim.provider.id() && !shadowed_by_claim {
                let target = ProviderQuery {
                    provider,
                    predicate: None,
                };
                self.collect_provider_rows(target, ctx, &mut sink);
            }
        }
        sort_ranked_rows(&mut merged);
        merged.into_iter().map(|(_, row)| row).collect()
    }

    fn collect_provider_rows(
        &self,
        target: ProviderQuery<'_>,
        ctx: &SearchContext<'_>,
        sink: &mut MergeSink<'_>,
    ) {
        let ProviderQuery {
            provider,
            predicate,
        } = target;
        match provider.query_checked(ctx, predicate) {
            Ok(rows) => push_tagged_rows(sink.out, provider.id(), provider.priority(), rows),
            Err(msg) => {
                let terms = ctx.redaction_terms(predicate);
                sink.diag
                    .record_sanitized_error(provider.id(), &msg, &terms);
                self.push_fallback_default_rows(&target, ctx, sink.out);
            }
        }
    }

    fn push_fallback_default_rows(
        &self,
        target: &ProviderQuery<'_>,
        ctx: &SearchContext<'_>,
        out: &mut Vec<(u16, DisplayRow)>,
    ) {
        let Some(def) = self.default_for_id(target.provider.id()).or_else(|| {
            target
                .predicate
                .and_then(|p| self.default_predicates.get(p))
        }) else {
            return;
        };
        if out.iter().any(|(_, row)| row.provider_id == def.id()) {
            return;
        }
        if self.provider_can_run(def, ctx) && def.handles_query(ctx) {
            push_tagged_rows(out, def.id(), def.priority(), def.query(ctx));
        }
    }
}

struct AdditiveConflictFallback<'a> {
    def: &'a Arc<dyn SearchProvider>,
    predicate: &'a NormalizedPredicate,
    matching: &'a [&'a Arc<dyn SearchProvider>],
    claimant_ids: &'a [String],
}

impl AdditiveConflictFallback<'_> {
    fn excludes(&self, provider: &Arc<dyn SearchProvider>) -> bool {
        let is_claimant = self.claimant_ids.iter().any(|id| id == provider.id());
        let shadowed = provider.is_bundled() && provider.predicates().contains(self.predicate);
        is_claimant || provider.id() == self.def.id() || shadowed
    }
}

struct ProviderQuery<'a> {
    provider: &'a Arc<dyn SearchProvider>,
    predicate: Option<&'a NormalizedPredicate>,
}

struct MergeSink<'a> {
    diag: &'a mut LauncherProviderDiagnostics,
    out: &'a mut Vec<(u16, DisplayRow)>,
}

fn is_additive_dynamic_claim(claim: &DynamicClaim<'_>, ctx: &SearchContext<'_>) -> bool {
    claim.predicate.canonical == "named:calculator.implicit" && !claim.provider.is_exclusive(ctx)
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    use super::*;
    use crate::launcher::LauncherSnapshot;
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

        let ctx = SearchContext::new(&snapshot, "root", "  query ", SearchFeatures::default());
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

        let ctx = SearchContext::new(&snapshot, "root", "> ls", SearchFeatures::default());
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
        let ctx = SearchContext::new(&snapshot, "root", "> ls", SearchFeatures::default());
        let rows = registry.search(&ctx);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].item_id, "cmd.custom");
        assert_eq!(custom_calls.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(builtin_calls.load(AtomicOrdering::Relaxed), 0);
    }

    #[test]
    fn registry_generations_are_process_wide_unique_across_constructions_and_replaces() {
        let reg_a = ProviderRegistry::new();
        let reg_b = ProviderRegistry::default();
        let reg_c = ProviderRegistry::from_layers(vec![], vec![], vec![], BTreeSet::new());
        let mut reg_d = ProviderRegistry::from_layers(vec![], vec![], vec![], BTreeSet::new());
        let gen_d_before = reg_d.generation();
        reg_d.replace_atomic(vec![], vec![], BTreeSet::new());
        let gens = [
            reg_a.generation(),
            reg_b.generation(),
            reg_c.generation(),
            gen_d_before,
            reg_d.generation(),
        ];
        assert!(gens.iter().all(|&g| g > 0));
        let unique: BTreeSet<u64> = gens.into_iter().collect();
        assert_eq!(
            unique.len(),
            gens.len(),
            "generations must be unique: {gens:?}"
        );
    }
}
