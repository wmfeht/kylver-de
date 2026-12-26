// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use kylver_luau::NormalizedPredicate;

use crate::launcher::conflicts::{
    ConflictFallback, LauncherProviderDiagnostics, ProviderConflictDiagnostic,
    collect_predicate_claims,
};
use crate::launcher::model::DisplayRow;
use crate::launcher::provider::{SearchContext, SearchProvider};

#[derive(Clone)]
pub(super) enum PredicateRoute {
    Provider(Arc<dyn SearchProvider>),
    BuiltInFallback(Arc<dyn SearchProvider>),
    LiteralSearch,
    Disabled,
}

pub(super) struct PredicateTarget<'a> {
    pub(super) pred: &'a NormalizedPredicate,
    pub(super) route: &'a PredicateRoute,
}

pub(super) struct RouteEnv<'a> {
    pub(super) active_replacements: &'a BTreeMap<String, Arc<dyn SearchProvider>>,
    pub(super) bundled_predicates: &'a BTreeMap<NormalizedPredicate, Arc<dyn SearchProvider>>,
    pub(super) default_predicates: &'a BTreeMap<NormalizedPredicate, Arc<dyn SearchProvider>>,
    pub(super) disabled_ids: &'a BTreeSet<String>,
    pub(super) diagnostics: &'a mut LauncherProviderDiagnostics,
}

pub(super) struct DynamicClaim<'a> {
    pub(super) provider: &'a Arc<dyn SearchProvider>,
    pub(super) predicate: NormalizedPredicate,
}

pub(super) fn collect_dynamic_claims<'a>(
    matching: &[&'a Arc<dyn SearchProvider>],
    ctx: &SearchContext<'_>,
    diag: &mut LauncherProviderDiagnostics,
) -> Vec<DynamicClaim<'a>> {
    let mut claims = Vec::new();
    for &provider in matching {
        match provider.check_dynamic_claim(ctx) {
            Ok(Some(predicate)) => claims.push(DynamicClaim {
                provider,
                predicate,
            }),
            Ok(None) => {}
            Err(msg) => ctx.record_error(diag, provider.id(), &msg),
        }
    }
    claims
}

pub(super) fn provider_is_feature_enabled(
    provider: &dyn SearchProvider,
    ctx: &SearchContext<'_>,
) -> bool {
    ctx.feature_enabled_for(provider.id())
        && provider
            .replaces()
            .iter()
            .all(|id| ctx.feature_enabled_for(id))
}

pub(super) fn collect_active_claims(
    active_replacements: &BTreeMap<String, Arc<dyn SearchProvider>>,
) -> BTreeMap<NormalizedPredicate, BTreeSet<String>> {
    let inputs: Vec<(String, Vec<NormalizedPredicate>)> = active_replacements
        .values()
        .map(|p| (p.id().to_owned(), p.predicates()))
        .collect();
    collect_predicate_claims(&inputs)
}

pub(super) fn compute_effective_disabled_ids(
    bundled_defaults: &[Arc<dyn SearchProvider>],
    replacements: &[Arc<dyn SearchProvider>],
    disabled_ids: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut effective = disabled_ids.clone();
    for rep in bundled_defaults.iter().chain(replacements.iter()) {
        if disabled_ids.contains(rep.id()) {
            for target in rep.replaces() {
                effective.insert(target);
            }
        }
    }
    effective
}

pub(super) fn filter_active_providers(
    providers: &[Arc<dyn SearchProvider>],
    effective_disabled_ids: &BTreeSet<String>,
) -> BTreeMap<String, Arc<dyn SearchProvider>> {
    providers
        .iter()
        .filter(|p| p.enabled_by_default() && !effective_disabled_ids.contains(p.id()))
        .map(|p| (p.id().to_owned(), Arc::clone(p)))
        .collect()
}

pub(super) fn filter_active_bundled(
    bundled_defaults: &[Arc<dyn SearchProvider>],
    effective_disabled_ids: &BTreeSet<String>,
    active_replacements: &BTreeMap<String, Arc<dyn SearchProvider>>,
) -> BTreeMap<String, Arc<dyn SearchProvider>> {
    let mut overridden: BTreeSet<String> = active_replacements.keys().cloned().collect();
    for rep in active_replacements.values() {
        overridden.extend(rep.replaces());
    }
    bundled_defaults
        .iter()
        .filter(|p| {
            p.enabled_by_default()
                && !effective_disabled_ids.contains(p.id())
                && !overridden.contains(p.id())
        })
        .map(|p| (p.id().to_owned(), Arc::clone(p)))
        .collect()
}

pub(super) fn collect_suppressed_defaults(
    active_bundled: &BTreeMap<String, Arc<dyn SearchProvider>>,
    active_replacements: &BTreeMap<String, Arc<dyn SearchProvider>>,
    effective_disabled_ids: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut suppressed = effective_disabled_ids.clone();
    for p in active_bundled.values().chain(active_replacements.values()) {
        suppressed.insert(p.id().to_owned());
        for target in p.replaces() {
            suppressed.insert(target);
        }
    }
    suppressed
}

pub(super) fn conflicted_named_fallback_ids(
    named_routes: &BTreeMap<NormalizedPredicate, PredicateRoute>,
    claims: &BTreeMap<NormalizedPredicate, BTreeSet<String>>,
    effective_disabled_ids: &BTreeSet<String>,
) -> BTreeSet<String> {
    named_routes
        .iter()
        .filter_map(|(pred, route)| {
            conflicted_builtin_fallback_id(pred, route, claims, effective_disabled_ids)
        })
        .collect()
}

fn conflicted_builtin_fallback_id(
    pred: &NormalizedPredicate,
    route: &PredicateRoute,
    claims: &BTreeMap<NormalizedPredicate, BTreeSet<String>>,
    effective_disabled_ids: &BTreeSet<String>,
) -> Option<String> {
    let count = claims.get(pred).map_or(0, BTreeSet::len);
    if count <= 1 {
        return None;
    }
    let PredicateRoute::BuiltInFallback(def) = route else {
        return None;
    };
    let id = def.id();
    (!effective_disabled_ids.contains(id)).then(|| id.to_owned())
}

pub(super) fn build_effective_providers(
    defaults: &[Arc<dyn SearchProvider>],
    active_bundled: &BTreeMap<String, Arc<dyn SearchProvider>>,
    active_replacements: &BTreeMap<String, Arc<dyn SearchProvider>>,
    suppressed_defaults: &BTreeSet<String>,
) -> Vec<Arc<dyn SearchProvider>> {
    let mut effective: Vec<Arc<dyn SearchProvider>> = defaults
        .iter()
        .filter(|def| !suppressed_defaults.contains(def.id()))
        .cloned()
        .collect();
    effective.extend(active_bundled.values().cloned());
    effective.extend(active_replacements.values().cloned());
    effective.sort_by(|a, b| {
        a.priority()
            .cmp(&b.priority())
            .then_with(|| a.id().cmp(b.id()))
    });
    effective
}

pub(super) fn resolve_effective_dynamic_claims<'a>(
    mut claims: Vec<DynamicClaim<'a>>,
) -> Vec<DynamicClaim<'a>> {
    let user_preds: BTreeSet<NormalizedPredicate> = claims
        .iter()
        .filter(|c| !c.provider.is_bundled())
        .map(|c| c.predicate.clone())
        .collect();
    if !user_preds.is_empty() {
        claims.retain(|c| !c.provider.is_bundled() || !user_preds.contains(&c.predicate));
    }
    claims
}

pub(super) fn collect_predicate_map<'a>(
    providers: impl Iterator<Item = &'a Arc<dyn SearchProvider>>,
) -> BTreeMap<NormalizedPredicate, Arc<dyn SearchProvider>> {
    let mut map = BTreeMap::new();
    for provider in providers {
        for pred in provider.predicates() {
            map.insert(pred, Arc::clone(provider));
        }
    }
    map
}

pub(super) fn resolve_predicate_route(
    pred: &NormalizedPredicate,
    claimants: Option<&BTreeSet<String>>,
    env: &mut RouteEnv<'_>,
) -> PredicateRoute {
    let count = claimants.map_or(0, BTreeSet::len);
    match count {
        0 => default_route(
            env.bundled_predicates.get(pred),
            env.default_predicates.get(pred),
            env.disabled_ids,
        ),
        1 => single_replacement_route(claimants, env.active_replacements),
        _ => conflict_route(pred, claimants, env.default_predicates.get(pred), env),
    }
}

fn default_route(
    bundled_provider: Option<&Arc<dyn SearchProvider>>,
    default_provider: Option<&Arc<dyn SearchProvider>>,
    disabled_ids: &BTreeSet<String>,
) -> PredicateRoute {
    if let Some(bundled) = bundled_provider
        && !disabled_ids.contains(bundled.id())
    {
        return PredicateRoute::Provider(Arc::clone(bundled));
    }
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

pub(super) fn push_tagged_rows(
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

pub(super) fn exec_provider_ranked(
    provider: &Arc<dyn SearchProvider>,
    ctx: &SearchContext<'_>,
    pred: Option<&NormalizedPredicate>,
    diag: &mut LauncherProviderDiagnostics,
) -> Vec<DisplayRow> {
    match provider.query_checked(ctx, pred) {
        Ok(rows) => rank_single_provider(provider.id(), provider.priority(), rows),
        Err(msg) => {
            let terms = ctx.redaction_terms(pred);
            diag.record_sanitized_error(provider.id(), &msg, &terms);
            Vec::new()
        }
    }
}

pub(super) fn upsert_provider(
    list: &mut Vec<Arc<dyn SearchProvider>>,
    provider: Arc<dyn SearchProvider>,
) {
    let target_id = provider.id().to_owned();
    list.retain(|existing| existing.id() != target_id);
    list.push(provider);
}

pub(super) fn rank_single_provider(
    id: &str,
    priority: u16,
    rows: Vec<DisplayRow>,
) -> Vec<DisplayRow> {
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

pub(super) fn sort_ranked_rows(rows: &mut [(u16, DisplayRow)]) {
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
