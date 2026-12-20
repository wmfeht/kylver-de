// SPDX-License-Identifier: MIT

//! Parent-child HDR lineage resolution, unified target-dominance `SaveScopeAvailability`,
//! shadow-safe `save_window_hdr`, and safe `reset_window_hdr`.

use kylver_core::{
    WindowId,
    hdr::{
        EffectiveOutputCalibration, SessionHdrOverride, WindowMatchInput, find_winning_rule,
        match_rule, overlay_session_override, resolve_output_defaults, resolve_window_hdr,
    },
};
use kylver_protocol::ipc::HdrSaveScope;
use kylver_tokens::hdr::{
    HdrContentPatch, HdrRuleSource, MatchPattern, OutputHdrConfig, ResolvedWindowHdr,
    SaveScopeAvailability, SdrToHdrPatch, WindowHdrMatcher, WindowHdrRule, diff_hdr_config,
    diff_sdr_config,
};

use super::{HdrConfigStore, truncate_utf8};

/// Maximum transient-parent inheritance depth walked when resolving HDR profiles.
pub const MAX_HDR_LINEAGE_DEPTH: usize = 8;

/// Synthetic rule ID used when simulating target-dominance save checks.
const CANDIDATE_RULE_ID: &str = "__kylver_save_candidate__";

/// One window node along a transient lineage path ordered `[root, ..., parent, child]`.
#[derive(Debug, Clone, Copy)]
pub struct HdrLineageNode<'a> {
    /// Window identifier.
    pub window_id: WindowId,
    /// Window and output matching identity.
    pub match_input: WindowMatchInput<'a>,
}

/// Complete lineage-aware HDR resolution output for the target window (last element of lineage).
#[derive(Debug, Clone, PartialEq)]
pub struct EffectiveWindowHdrResult {
    /// Effective resolved HDR profile (including sparse session overrides & `effective_ab_bypass`).
    pub resolved: ResolvedWindowHdr,
    /// Nearest transient ancestor title when inheriting from a parent window.
    pub inherited_from_window_title: Option<String>,
    /// Whether live before/after A/B bypass is active for this window (inherited or local).
    pub effective_ab_bypass: bool,
    /// Whether deleting the saved rule is permitted (`false` while inheriting or on output default).
    pub can_delete_saved_rule: bool,
}

/// Outcome returned by [`HdrConfigStore::save_window_hdr`].
#[derive(Debug, Clone, PartialEq)]
pub struct HdrSaveOutcome {
    /// The persisted rule created, merged in place, or replaced/moved to the end.
    pub rule: WindowHdrRule,
    /// Whether an existing rule was updated in place or replaced rather than newly inserted.
    pub updated_existing: bool,
}

/// Outcome returned by [`HdrConfigStore::reset_window_hdr`].
#[derive(Debug, Clone, PartialEq)]
pub struct HdrResetOutcome {
    /// Whether a live Tier 3 session override was cleared.
    pub cleared_session: bool,
    /// Persisted rule removed when `delete_saved` was requested on a non-inherited rule.
    pub deleted_rule: Option<WindowHdrRule>,
}

/// Resolves the target window (last node of `lineage`, bounded to [`MAX_HDR_LINEAGE_DEPTH`]).
pub(super) fn resolve_effective_window_hdr(
    store: &HdrConfigStore,
    lineage: &[HdrLineageNode<'_>],
    output_cfg: Option<&OutputHdrConfig>,
    calibration: EffectiveOutputCalibration,
) -> Option<EffectiveWindowHdrResult> {
    resolve_with_overrides(
        store.defaults(),
        output_cfg,
        calibration,
        store.window_rules(),
        lineage,
        |id| store.session_override(id),
        |id| store.is_ab_compare_bypassed(id),
        true,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared lineage resolver supports both live lookups and hypothetical save simulations"
)]
fn resolve_with_overrides<'a>(
    defaults: &kylver_tokens::hdr::HdrDefaultsConfig,
    output_cfg: Option<&OutputHdrConfig>,
    calibration: EffectiveOutputCalibration,
    rules: &[WindowHdrRule],
    lineage: &[HdrLineageNode<'a>],
    session_for: impl Fn(WindowId) -> Option<&'a SessionHdrOverride>,
    ab_for: impl Fn(WindowId) -> bool,
    include_target_session: bool,
) -> Option<EffectiveWindowHdrResult> {
    if lineage.is_empty() {
        return None;
    }
    let trimmed = if lineage.len() > MAX_HDR_LINEAGE_DEPTH + 1 {
        &lineage[lineage.len() - (MAX_HDR_LINEAGE_DEPTH + 1)..]
    } else {
        lineage
    };
    let (tier1_sdr, tier1_hdr) = resolve_output_defaults(defaults, output_cfg);
    let mut prev: Option<(WindowMatchInput<'_>, ResolvedWindowHdr, bool)> = None;
    let last_idx = trimmed.len() - 1;
    let mut inherited_from: Option<String> = None;

    for (idx, node) in trimmed.iter().enumerate() {
        let (base, node_inherited_from) = match prev.as_ref() {
            None => (
                resolve_window_hdr(
                    defaults,
                    output_cfg,
                    calibration,
                    rules,
                    node.match_input,
                    None,
                ),
                None,
            ),
            Some((parent_input, parent_resolved, parent_ab)) => {
                if dialog_breaks_inheritance(
                    rules,
                    node.match_input,
                    *parent_input,
                    parent_resolved,
                ) {
                    (
                        resolve_window_hdr(
                            defaults,
                            output_cfg,
                            calibration,
                            rules,
                            node.match_input,
                            None,
                        ),
                        None,
                    )
                } else {
                    let mut inherited = parent_resolved.clone();
                    inherited.ab_compare_bypass = *parent_ab;
                    (inherited, Some(ancestor_badge_label(*parent_input)))
                }
            }
        };

        let apply_session = idx < last_idx || include_target_session;
        let mut resolved = if apply_session && let Some(session) = session_for(node.window_id) {
            overlay_session_override(base, &tier1_sdr, &tier1_hdr, calibration, session)
        } else {
            base
        };
        let ab = resolved.ab_compare_bypass || (apply_session && ab_for(node.window_id));
        resolved.ab_compare_bypass = ab;

        if idx == last_idx {
            inherited_from = node_inherited_from;
        }
        prev = Some((node.match_input, resolved, ab));
    }

    let (_, resolved, effective_ab_bypass) = prev?;
    let can_delete_saved_rule = inherited_from.is_none() && resolved.matched_rule_id.is_some();
    Some(EffectiveWindowHdrResult {
        resolved,
        inherited_from_window_title: inherited_from,
        effective_ab_bypass,
        can_delete_saved_rule,
    })
}

fn dialog_breaks_inheritance(
    rules: &[WindowHdrRule],
    child_input: WindowMatchInput<'_>,
    parent_input: WindowMatchInput<'_>,
    parent_resolved: &ResolvedWindowHdr,
) -> bool {
    let Some((_, child_rule, _)) = find_winning_rule(rules, child_input) else {
        return false;
    };
    if match_rule(child_rule, parent_input).is_some() {
        return false;
    }
    parent_resolved
        .effective_session_gen
        .is_none_or(|parent_gen| child_rule.session_gen > parent_gen)
}

fn ancestor_badge_label(parent: WindowMatchInput<'_>) -> String {
    if !parent.title.is_empty() {
        parent.title.to_owned()
    } else if !parent.app_id.is_empty() {
        parent.app_id.to_owned()
    } else {
        "Parent Window".to_owned()
    }
}

/// Computes unified target-dominance availability flags for all four save scopes.
pub(super) fn save_scope_availability(
    store: &HdrConfigStore,
    lineage: &[HdrLineageNode<'_>],
    output_cfg: Option<&OutputHdrConfig>,
    calibration: EffectiveOutputCalibration,
) -> SaveScopeAvailability {
    let Some(target) = lineage.last() else {
        return SaveScopeAvailability::default();
    };
    SaveScopeAvailability {
        app_global: can_save_target_scope(
            store,
            lineage,
            target.match_input,
            output_cfg,
            calibration,
            HdrSaveScope::App,
            false,
        ),
        app_output: can_save_target_scope(
            store,
            lineage,
            target.match_input,
            output_cfg,
            calibration,
            HdrSaveScope::App,
            true,
        ),
        window_global: can_save_target_scope(
            store,
            lineage,
            target.match_input,
            output_cfg,
            calibration,
            HdrSaveScope::Window,
            false,
        ),
        window_output: can_save_target_scope(
            store,
            lineage,
            target.match_input,
            output_cfg,
            calibration,
            HdrSaveScope::Window,
            true,
        ),
    }
}

fn can_save_target_scope(
    store: &HdrConfigStore,
    lineage: &[HdrLineageNode<'_>],
    input: WindowMatchInput<'_>,
    output_cfg: Option<&OutputHdrConfig>,
    calibration: EffectiveOutputCalibration,
    scope: HdrSaveScope,
    output_scoped: bool,
) -> bool {
    let Ok(matcher) = build_target_matcher(input, scope, output_scoped) else {
        return false;
    };
    let target_id = lineage.last().map(|n| n.window_id);
    let mut simulated_rules = store.window_rules().to_vec();
    simulated_rules.retain(|r| !exact_matcher_scope_matches(&r.matcher, &matcher));
    simulated_rules.push(WindowHdrRule {
        id: CANDIDATE_RULE_ID.to_owned(),
        label: String::new(),
        enabled: true,
        matcher,
        sdr: SdrToHdrPatch::default(),
        hdr: HdrContentPatch::default(),
        session_gen: store.mutation_gen().saturating_add(1),
    });

    let Some(sim) = resolve_with_overrides(
        store.defaults(),
        output_cfg,
        calibration,
        &simulated_rules,
        lineage,
        |id| {
            (Some(id) != target_id)
                .then(|| store.session_override(id))
                .flatten()
        },
        |id| (Some(id) != target_id) && store.is_ab_compare_bypassed(id),
        false,
    ) else {
        return false;
    };
    sim.resolved.source == HdrRuleSource::SavedRule
        && sim.resolved.matched_rule_id.as_deref() == Some(CANDIDATE_RULE_ID)
}

pub(super) fn save_window_hdr(
    store: &mut HdrConfigStore,
    lineage: &[HdrLineageNode<'_>],
    output_cfg: Option<&OutputHdrConfig>,
    calibration: EffectiveOutputCalibration,
    scope: HdrSaveScope,
    label: &str,
    output_scoped: bool,
) -> Result<HdrSaveOutcome, String> {
    let Some(target) = lineage.last().copied() else {
        return Err("cannot save HDR profile for empty window lineage".to_owned());
    };
    let matcher = build_target_matcher(target.match_input, scope, output_scoped)?;
    if !can_save_target_scope(
        store,
        lineage,
        target.match_input,
        output_cfg,
        calibration,
        scope,
        output_scoped,
    ) {
        return Err(shadowed_save_error(scope, output_scoped));
    }

    let base_without_child = resolve_with_overrides(
        store.defaults(),
        output_cfg,
        calibration,
        store.window_rules(),
        lineage,
        |id| {
            (id != target.window_id)
                .then(|| store.session_override(id))
                .flatten()
        },
        |id| (id != target.window_id) && store.is_ab_compare_bypassed(id),
        false,
    )
    .ok_or_else(|| "cannot resolve target window HDR profile".to_owned())?;

    let (tier1_sdr, tier1_hdr) = resolve_output_defaults(store.defaults(), output_cfg);
    let session = store.session_override(target.window_id).cloned();
    let trimmed_label = truncate_utf8(label.trim(), 256).to_owned();
    let next_gen = store.mutation_gen().saturating_add(1);
    let mut next_config = store.config().clone();
    let active_idx = if base_without_child.inherited_from_window_title.is_none() {
        find_winning_rule(&next_config.window_rules, target.match_input).map(|(idx, _, _)| idx)
    } else {
        None
    };

    let (saved_rule, updated_existing) = apply_save_to_rules(
        &mut next_config.window_rules,
        SaveRuleParams {
            matcher,
            label: trimmed_label,
            next_gen,
            active_idx,
            base_without_child: &base_without_child,
            tier1_sdr: &tier1_sdr,
            tier1_hdr: &tier1_hdr,
            session: session.as_ref(),
            target_input: target.match_input,
            scope,
            output_scoped,
        },
    );

    store.commit_config_now(next_config)?;
    store.hdr_mutation_gen = next_gen;
    store.clear_window_session_override(target.window_id);
    Ok(HdrSaveOutcome {
        rule: saved_rule,
        updated_existing,
    })
}

struct SaveRuleParams<'a> {
    matcher: WindowHdrMatcher,
    label: String,
    next_gen: u64,
    active_idx: Option<usize>,
    base_without_child: &'a EffectiveWindowHdrResult,
    tier1_sdr: &'a kylver_tokens::hdr::SdrToHdrConfig,
    tier1_hdr: &'a kylver_tokens::hdr::HdrContentConfig,
    session: Option<&'a SessionHdrOverride>,
    target_input: WindowMatchInput<'a>,
    scope: HdrSaveScope,
    output_scoped: bool,
}

fn apply_save_to_rules(
    rules: &mut Vec<WindowHdrRule>,
    p: SaveRuleParams<'_>,
) -> (WindowHdrRule, bool) {
    let last_exact_idx = rules
        .iter()
        .rposition(|r| exact_matcher_scope_matches(&r.matcher, &p.matcher));

    // Case 1: Active enabled winning Tier 2 rule with exact target scope — merge in place.
    if let Some(idx) = p.active_idx
        && rules[idx].enabled
        && exact_matcher_scope_matches(&rules[idx].matcher, &p.matcher)
        && last_exact_idx == Some(idx)
    {
        let rule = &mut rules[idx];
        rule.sdr.clear_fields.clear();
        rule.hdr.clear_fields.clear();
        if let Some(session) = p.session {
            rule.sdr.merge_stripping_clears(&session.sdr);
            rule.hdr.merge_stripping_clears(&session.hdr);
        }
        if !p.label.is_empty() {
            rule.label = p.label;
        }
        rule.session_gen = p.next_gen;
        return (rule.clone(), true);
    }

    // Seed from active winning Tier 2 rule or effective inherited ancestor diff vs Output Default.
    let (mut sdr, mut hdr) = seed_rule_patches(
        rules,
        p.active_idx,
        p.base_without_child,
        p.tier1_sdr,
        p.tier1_hdr,
    );
    if let Some(session) = p.session {
        sdr.merge_stripping_clears(&session.sdr);
        hdr.merge_stripping_clears(&session.hdr);
    }
    sdr.clear_fields.clear();
    hdr.clear_fields.clear();

    // Case 2: Replace existing disabled/superseded/duplicate exact-scope rule and move to end.
    if let Some(idx) = last_exact_idx {
        let mut rule = rules.remove(idx);
        rule.enabled = true;
        rule.matcher = p.matcher;
        rule.sdr = sdr;
        rule.hdr = hdr;
        if !p.label.is_empty() {
            rule.label = p.label;
        }
        rule.session_gen = p.next_gen;
        rules.push(rule.clone());
        return (rule, true);
    }

    // Case 3: Insert new rule seeded from active base/ancestor diff.
    let id = generate_unique_rule_id(rules, p.target_input, p.scope, p.output_scoped);
    let label = if !p.label.is_empty() {
        p.label
    } else {
        default_rule_label(p.target_input, p.scope, p.output_scoped)
    };
    let rule = WindowHdrRule {
        id,
        label,
        enabled: true,
        matcher: p.matcher,
        sdr,
        hdr,
        session_gen: p.next_gen,
    };
    rules.push(rule.clone());
    (rule, false)
}

fn seed_rule_patches(
    rules: &[WindowHdrRule],
    active_idx: Option<usize>,
    base_without_child: &EffectiveWindowHdrResult,
    tier1_sdr: &kylver_tokens::hdr::SdrToHdrConfig,
    tier1_hdr: &kylver_tokens::hdr::HdrContentConfig,
) -> (SdrToHdrPatch, HdrContentPatch) {
    if base_without_child.inherited_from_window_title.is_some() {
        return (
            diff_sdr_config(&base_without_child.resolved.sdr, tier1_sdr),
            diff_hdr_config(&base_without_child.resolved.hdr, tier1_hdr),
        );
    }
    if let Some(idx) = active_idx {
        let mut sdr = rules[idx].sdr.clone();
        let mut hdr = rules[idx].hdr.clone();
        sdr.clear_fields.clear();
        hdr.clear_fields.clear();
        return (sdr, hdr);
    }
    (SdrToHdrPatch::default(), HdrContentPatch::default())
}

pub(super) fn reset_window_hdr(
    store: &mut HdrConfigStore,
    lineage: &[HdrLineageNode<'_>],
    output_cfg: Option<&OutputHdrConfig>,
    calibration: EffectiveOutputCalibration,
    delete_saved: bool,
) -> Result<HdrResetOutcome, String> {
    let Some(target) = lineage.last().copied() else {
        return Err("cannot reset HDR profile for empty window lineage".to_owned());
    };
    let before = resolve_effective_window_hdr(store, lineage, output_cfg, calibration);
    let cleared_session = store.clear_window_session_override(target.window_id);
    if !delete_saved {
        return Ok(HdrResetOutcome {
            cleared_session,
            deleted_rule: None,
        });
    }
    let Some(effective) = before else {
        return Ok(HdrResetOutcome {
            cleared_session,
            deleted_rule: None,
        });
    };
    if !effective.can_delete_saved_rule {
        return Ok(HdrResetOutcome {
            cleared_session,
            deleted_rule: None,
        });
    }
    let Some(rule_id) = effective.resolved.matched_rule_id else {
        return Ok(HdrResetOutcome {
            cleared_session,
            deleted_rule: None,
        });
    };
    let mut next_config = store.config().clone();
    let Some(pos) = next_config
        .window_rules
        .iter()
        .position(|r| r.id == rule_id)
    else {
        return Ok(HdrResetOutcome {
            cleared_session,
            deleted_rule: None,
        });
    };
    let deleted = next_config.window_rules.remove(pos);
    store.commit_config_now(next_config)?;
    Ok(HdrResetOutcome {
        cleared_session,
        deleted_rule: Some(deleted),
    })
}

fn build_target_matcher(
    input: WindowMatchInput<'_>,
    scope: HdrSaveScope,
    output_scoped: bool,
) -> Result<WindowHdrMatcher, String> {
    let (app_id, title) = match scope {
        HdrSaveScope::App => {
            if input.app_id.trim().is_empty() {
                return Err("cannot save app rule when app_id is empty".to_owned());
            }
            (MatchPattern::Exact(input.app_id.to_owned()), None)
        }
        HdrSaveScope::Window => {
            if input.app_id.trim().is_empty() && input.title.trim().is_empty() {
                return Err(
                    "cannot save window rule when both app_id and title are empty".to_owned(),
                );
            }
            let app_pat = if input.app_id.trim().is_empty() {
                MatchPattern::Glob("*".to_owned())
            } else {
                MatchPattern::Exact(input.app_id.to_owned())
            };
            (app_pat, Some(MatchPattern::Exact(input.title.to_owned())))
        }
    };

    let (output_name, output_serial) = if output_scoped {
        let serial = input.output_serial.trim();
        let name = input.output_name.trim();
        if !serial.is_empty() {
            (
                (!name.is_empty()).then(|| name.to_owned()),
                Some(serial.to_owned()),
            )
        } else if !name.is_empty() {
            (Some(name.to_owned()), None)
        } else {
            return Err("cannot save output-scoped rule without output name or serial".to_owned());
        }
    } else {
        (None, None)
    };

    Ok(WindowHdrMatcher {
        app_id,
        title,
        output_name,
        output_serial,
    })
}

fn exact_matcher_scope_matches(a: &WindowHdrMatcher, b: &WindowHdrMatcher) -> bool {
    same_pattern(&a.app_id, &b.app_id)
        && match (&a.title, &b.title) {
            (None, None) => true,
            (Some(x), Some(y)) => same_pattern(x, y),
            _ => false,
        }
        && same_output_scope(a, b)
}

fn same_pattern(a: &MatchPattern, b: &MatchPattern) -> bool {
    match (a, b) {
        (MatchPattern::Exact(x), MatchPattern::Exact(y))
        | (MatchPattern::Glob(x), MatchPattern::Glob(y)) => x.to_lowercase() == y.to_lowercase(),
        _ => false,
    }
}

fn same_output_scope(a: &WindowHdrMatcher, b: &WindowHdrMatcher) -> bool {
    let a_serial = a
        .output_serial
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let b_serial = b
        .output_serial
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let a_name = a
        .output_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let b_name = b
        .output_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (a_serial, b_serial) {
        (Some(sa), Some(sb)) => sa == sb,
        (None, None) => match (a_name, b_name) {
            (None, None) => true,
            (Some(na), Some(nb)) => na.eq_ignore_ascii_case(nb),
            _ => false,
        },
        _ => false,
    }
}

fn shadowed_save_error(scope: HdrSaveScope, output_scoped: bool) -> String {
    let scope_desc = match (scope, output_scoped) {
        (HdrSaveScope::App, false) => "global app",
        (HdrSaveScope::App, true) => "output-scoped app",
        (HdrSaveScope::Window, false) => "global window",
        (HdrSaveScope::Window, true) => "output-scoped window",
    };
    format!(
        "cannot save {scope_desc} rule because a higher-precedence rule or ancestor override shadows it"
    )
}

fn generate_unique_rule_id(
    rules: &[WindowHdrRule],
    input: WindowMatchInput<'_>,
    scope: HdrSaveScope,
    output_scoped: bool,
) -> String {
    let prefix = match scope {
        HdrSaveScope::App => "app",
        HdrSaveScope::Window => "win",
    };
    let mut base = slugify(
        if scope == HdrSaveScope::App || !input.app_id.trim().is_empty() {
            input.app_id
        } else {
            input.title
        },
    );
    if scope == HdrSaveScope::Window
        && !input.app_id.trim().is_empty()
        && !input.title.trim().is_empty()
    {
        base.push('-');
        base.push_str(&slugify(input.title));
    }
    if output_scoped {
        let out_tag = if !input.output_serial.trim().is_empty() {
            input.output_serial
        } else {
            input.output_name
        };
        base.push('@');
        base.push_str(&slugify(out_tag));
    }
    let stem = format!("{prefix}:{base}");
    if !rules.iter().any(|r| r.id == stem) {
        return stem;
    }
    for n in 2_u32.. {
        let candidate = format!("{stem}-{n}");
        if !rules.iter().any(|r| r.id == candidate) {
            return candidate;
        }
    }
    stem
}

fn slugify(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.chars().take(48) {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "rule".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn default_rule_label(
    input: WindowMatchInput<'_>,
    scope: HdrSaveScope,
    output_scoped: bool,
) -> String {
    let core = match scope {
        HdrSaveScope::App => input.app_id.trim().to_owned(),
        HdrSaveScope::Window if !input.app_id.trim().is_empty() => {
            format!("{} — {}", input.app_id.trim(), input.title.trim())
        }
        HdrSaveScope::Window => input.title.trim().to_owned(),
    };
    let full = if output_scoped && !input.output_name.trim().is_empty() {
        format!("{core} ({})", input.output_name.trim())
    } else {
        core
    };
    truncate_utf8(&full, 256).to_owned()
}
