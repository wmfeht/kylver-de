// SPDX-License-Identifier: MIT

use kylver_tokens::rules::{
    HdrRuleSection, PlacementRuleSection, RuleSourceLayer, TransparencyRuleSection, WindowRule,
    WindowRuleMatch,
};

use crate::{
    geometry::{Rect, Size},
    hdr::match_pattern,
};

#[cfg(test)]
mod precedence_tests;
#[cfg(test)]
mod tests;
mod transparency;

pub use transparency::{
    EffectiveWindowTransparency, MAX_TRANSPARENCY_BLUR_PX, NativeTransparencySource,
    OPACITY_SYNC_PLUGIN_SPECS, TransparencyContext, opacity_sync_setting_for_plugin,
    resolve_effective_transparency, sync_plugin_for_app_id,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WindowRuleInput<'a> {
    pub app_id: &'a str,
    pub title: &'a str,
    pub tag: &'a str,
    pub output_name: &'a str,
    pub output_serial: &'a str,
    pub is_dialog: bool,
    pub is_modal: bool,
}

// Derived `Ord` compares fields in declaration order, which defines rule precedence.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct UnifiedRuleRank {
    pub source_layer: RuleSourceLayer,
    pub priority: i32,
    pub tag_tier: u8,
    pub tier: u8,
    pub output_scoped: bool,
    pub filename: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum PlacementSource {
    #[default]
    Default,
    Rule,
    TagRule,
    UserOverride,
    SessionRestore,
}

impl PlacementSource {
    #[must_use]
    pub const fn allows_rule_reevaluation(self) -> bool {
        matches!(self, Self::Default | Self::Rule | Self::TagRule)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ResolvedWindowRules<'a> {
    pub placement: Option<(&'a WindowRule, &'a PlacementRuleSection)>,
    pub transparency: Option<(&'a WindowRule, &'a TransparencyRuleSection)>,
    pub hdr: Option<(&'a WindowRule, &'a HdrRuleSection)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DialogSignals {
    pub cross_client_parent: bool,
    pub has_parent: bool,
    pub is_modal: bool,
    pub has_dialog_role: bool,
    pub fixed_size: bool,
}

impl DialogSignals {
    #[must_use]
    pub const fn is_dialog(self) -> bool {
        self.cross_client_parent
            || self.is_modal
            || (self.has_dialog_role && self.has_parent)
            || self.fixed_size
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitialPlacement {
    Tiled,
    Float {
        centered: bool,
        center_on_parent: bool,
        initial_size: Option<Size>,
    },
}

#[must_use]
pub fn match_window_rule(rule: &WindowRule, input: WindowRuleInput<'_>) -> Option<UnifiedRuleRank> {
    if !rule.enabled() {
        return None;
    }
    let matcher = &rule.config.matcher;
    if !matcher.has_criterion() {
        return None;
    }
    let output_scoped = match_rule_output(matcher, input.output_name, input.output_serial)?;
    if !matches_rule_flags(matcher, input) || !matches_rule_patterns(matcher, input) {
        return None;
    }
    Some(UnifiedRuleRank {
        source_layer: rule.layer,
        priority: rule.priority(),
        tag_tier: matcher.tag_specificity_tier(),
        tier: matcher.specificity_tier(),
        output_scoped,
        filename: rule.filename.clone(),
    })
}

fn match_rule_output(
    matcher: &WindowRuleMatch,
    display_name: &str,
    display_serial: &str,
) -> Option<bool> {
    let mut scoped = false;
    if let Some(req_serial) = matcher
        .output_serial
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let actual = display_serial.trim();
        if actual.is_empty() || actual != req_serial {
            return None;
        }
        scoped = true;
    }
    if let Some(req_name) = matcher
        .output_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if display_name.trim() != req_name {
            return None;
        }
        scoped = true;
    }
    if let Some(selector) = matcher
        .output
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let matches_serial = !display_serial.trim().is_empty() && display_serial.trim() == selector;
        let matches_name = display_name.trim() == selector;
        if !matches_serial && !matches_name {
            return None;
        }
        scoped = true;
    }
    Some(scoped)
}

const fn matches_rule_flags(matcher: &WindowRuleMatch, input: WindowRuleInput<'_>) -> bool {
    if let Some(want_dialog) = matcher.dialog
        && input.is_dialog != want_dialog
    {
        return false;
    }
    if let Some(want_modal) = matcher.modal
        && input.is_modal != want_modal
    {
        return false;
    }
    true
}

fn matches_rule_patterns(matcher: &WindowRuleMatch, input: WindowRuleInput<'_>) -> bool {
    if let Some(ref app_pattern) = matcher.app_id
        && !match_pattern(app_pattern, input.app_id)
    {
        return false;
    }
    if let Some(ref title_pattern) = matcher.title
        && !match_pattern(title_pattern, input.title)
    {
        return false;
    }
    if let Some(ref tag_pattern) = matcher.tag
        && (input.tag.is_empty() || !match_pattern(tag_pattern, input.tag))
    {
        return false;
    }
    true
}

fn find_winning_for_domain<'a, T>(
    rules: &'a [WindowRule],
    input: WindowRuleInput<'_>,
    extract: impl Fn(&'a WindowRule) -> Option<&'a T>,
) -> Option<(&'a WindowRule, &'a T)> {
    let mut best: Option<(UnifiedRuleRank, &'a WindowRule, &'a T)> = None;
    for rule in rules {
        let Some(section) = extract(rule) else {
            continue;
        };
        let Some(rank) = match_window_rule(rule, input) else {
            continue;
        };
        if best.as_ref().is_none_or(|(prev, _, _)| rank > *prev) {
            best = Some((rank, rule, section));
        }
    }
    best.map(|(_, rule, section)| (rule, section))
}

#[must_use]
pub fn resolve_placement<'a>(
    rules: &'a [WindowRule],
    input: WindowRuleInput<'_>,
) -> Option<(&'a WindowRule, &'a PlacementRuleSection)> {
    find_winning_for_domain(rules, input, |r| {
        r.config
            .placement
            .as_ref()
            .filter(|section| placement_sets_behavior(section))
    })
}

#[must_use]
pub fn resolve_transparency<'a>(
    rules: &'a [WindowRule],
    input: WindowRuleInput<'_>,
) -> Option<(&'a WindowRule, &'a TransparencyRuleSection)> {
    find_winning_for_domain(rules, input, |r| r.config.transparency.as_ref())
}

#[must_use]
pub fn resolve_hdr<'a>(
    rules: &'a [WindowRule],
    input: WindowRuleInput<'_>,
) -> Option<(&'a WindowRule, &'a HdrRuleSection)> {
    find_winning_for_domain(rules, input, |r| r.config.hdr.as_ref())
}

#[must_use]
pub fn resolve_window_rules<'a>(
    rules: &'a [WindowRule],
    input: WindowRuleInput<'_>,
) -> ResolvedWindowRules<'a> {
    ResolvedWindowRules {
        placement: resolve_placement(rules, input),
        transparency: resolve_transparency(rules, input),
        hdr: resolve_hdr(rules, input),
    }
}

fn rule_initial_size(section: Option<&PlacementRuleSection>) -> Option<Size> {
    let [w, h] = section?.initial_size?;
    if w == 0 || h == 0 {
        return None;
    }
    Some(Size::new(
        i32::try_from(w).unwrap_or(i32::MAX),
        i32::try_from(h).unwrap_or(i32::MAX),
    ))
}

#[must_use]
pub fn resolve_initial_placement(
    signals: DialogSignals,
    placement_rule: Option<&PlacementRuleSection>,
) -> InitialPlacement {
    let initial_size = rule_initial_size(placement_rule);
    if signals.is_modal {
        return InitialPlacement::Float {
            centered: true,
            center_on_parent: true,
            initial_size,
        };
    }
    if let Some(floating) = placement_rule.and_then(|r| r.floating) {
        if !floating {
            return InitialPlacement::Tiled;
        }
        let centered = placement_rule.and_then(|r| r.centered).unwrap_or(true);
        return InitialPlacement::Float {
            centered,
            center_on_parent: centered,
            initial_size,
        };
    }
    if signals.is_dialog() {
        let centered = placement_rule.and_then(|r| r.centered).unwrap_or(true);
        return InitialPlacement::Float {
            centered,
            center_on_parent: centered,
            initial_size,
        };
    }
    InitialPlacement::Tiled
}

#[must_use]
pub const fn placement_sets_behavior(section: &PlacementRuleSection) -> bool {
    section.floating.is_some() || section.centered.is_some() || section.initial_size.is_some()
}

#[must_use]
pub const fn placement_source_for_rule(
    rule: Option<(&WindowRule, &PlacementRuleSection)>,
) -> PlacementSource {
    let Some((meta, section)) = rule else {
        return PlacementSource::Default;
    };
    if !placement_sets_behavior(section) {
        return PlacementSource::Default;
    }
    if meta.config.matcher.tag.is_some() {
        PlacementSource::TagRule
    } else {
        PlacementSource::Rule
    }
}

#[must_use]
pub fn resolve_initial_placement_with_source(
    signals: DialogSignals,
    placement_rule: Option<(&WindowRule, &PlacementRuleSection)>,
    session_restore: Option<InitialPlacement>,
) -> (InitialPlacement, PlacementSource) {
    if let Some(restored) = session_restore {
        return (restored, PlacementSource::SessionRestore);
    }
    let placement = resolve_initial_placement(signals, placement_rule.map(|(_, s)| s));
    let source = if signals.is_modal {
        PlacementSource::Default
    } else {
        placement_source_for_rule(placement_rule)
    };
    (placement, source)
}

#[must_use]
pub fn centered_floating_rect(usable: Rect, anchor: Rect, size: (f32, f32)) -> Rect {
    let w = size.0.clamp(160.0, usable.width.max(160.0));
    let h = size.1.clamp(100.0, usable.height.max(100.0));
    let max_x = (usable.x + usable.width - w).max(usable.x);
    let max_y = (usable.y + usable.height - h).max(usable.y);
    let x = (anchor.x + (anchor.width - w) * 0.5).clamp(usable.x, max_x);
    let y = (anchor.y + (anchor.height - h) * 0.5).clamp(usable.y, max_y);
    Rect::new(x, y, w, h)
}
