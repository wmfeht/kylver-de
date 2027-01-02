// SPDX-License-Identifier: MIT

use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_protocol::ipc::WindowRuleSummary;
use kylver_tokens::{RuleSourceLayer, TransparencyMode, hdr::MatchPattern};
use rune::{Cursor, El, TextHighlight, Tx, col, row, text};
use rune_kit::headless::Disclosure;

use crate::controls::{
    BadgeTone, OwnedSegmentChoice, PickHandler, Range, action_button, badge_pill, card_surface,
    danger_action_button, disclosure_content_key, disclosure_trigger_key, keyed_draft_text_field,
    keyed_slider_commit_control, keyed_slider_control, panel_border, row_desc_font, row_title_font,
    segmented_toggles_owned, small_medium_font, switch_control,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

const PER_APP_RULES_META: SearchMeta = SearchMeta::new(
    "transparency-app-rules-header",
    "Per-application transparency rules",
    "Windows without a rule stay opaque with no blur.\nEdit ~/.config/kylver/rules/*.toml without changing [placement] or [hdr].",
    "transparency per-application window rules app_id opacity blur native compositor fullscreen exempt rules/*.toml unruled 100% opaque zero preserve sibling",
);

pub(super) fn matches_query(query: &SearchQuery) -> bool {
    PER_APP_RULES_META.matches(query)
}

const MIN_OPACITY_PERCENT: f64 = 0.0;
const MAX_OPACITY_PERCENT: f64 = 100.0;
const MIN_UNFOCUSED_PERCENT: f64 = 0.0;
const MAX_UNFOCUSED_PERCENT: f64 = 200.0;

fn match_summary(rule: &WindowRuleSummary) -> String {
    let mut parts = Vec::new();
    match &rule.config.matcher.app_id {
        Some(MatchPattern::Exact(v)) => parts.push(format!("app_id = {v}")),
        Some(MatchPattern::Glob(v)) => parts.push(format!("app_id ~ {v}")),
        None => {}
    }
    match &rule.config.matcher.title {
        Some(MatchPattern::Exact(v)) => parts.push(format!("title = {v}")),
        Some(MatchPattern::Glob(v)) => parts.push(format!("title ~ {v}")),
        None => {}
    }
    if parts.is_empty() {
        rule.filename.clone()
    } else {
        parts.join(" · ")
    }
}

const PER_APP_DISCLOSURE_ID: &str = "appearance-per-app-transparency";

pub(super) fn per_app_rules_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    if !matches_query(query) {
        return None;
    }

    let rules = state.transparency_rules();
    let summary = rules_count_label(rules.len());
    let expanded = state.is_disclosure_open(PER_APP_DISCLOSURE_ID, !query.is_empty());
    let trigger_key = disclosure_trigger_key(PER_APP_DISCLOSURE_ID);
    let content_key = disclosure_content_key(PER_APP_DISCLOSURE_ID);
    let trigger_for_focus = trigger_key.clone();
    let trigger = disclosure_header(
        look,
        query,
        expanded,
        (!expanded).then_some(summary.as_str()),
    );

    let (trig_el, content_el) = Disclosure::new(PER_APP_DISCLOSURE_ID, expanded)
        .trigger_key(trigger_key)
        .content_key(&content_key)
        .label(PER_APP_RULES_META.label)
        .trigger(trigger)
        .content_with(|| expanded_content(state, look, rules, &summary))
        .on_toggle_tx(move |s: &mut SettingsState, tx| {
            s.toggle_disclosure(PER_APP_DISCLOSURE_ID, expanded);
            if expanded {
                tx.focus(&trigger_for_focus, tx.by_keys() || tx.focus_visible());
            }
        })
        .build_parts();

    let radius = look.round(10.0);
    Some(
        col()
            .w_full()
            .min_w(0.0)
            .radius(radius)
            .clip_rounded(radius)
            .fill(card_surface(look))
            .border(1.0, panel_border(look))
            .child(trig_el)
            .children(content_el),
    )
}

fn rules_count_label(count: usize) -> String {
    match count {
        0 => "No rules".to_owned(),
        1 => "1 rule".to_owned(),
        n => format!("{n} rules"),
    }
}

fn disclosure_header(
    look: &KylverLook,
    query: &SearchQuery,
    expanded: bool,
    collapsed_summary: Option<&str>,
) -> El {
    let c = &look.kit.c;
    let chevron = if expanded {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    let copy = col()
        .grow(1.0)
        .shrink()
        .min_w(180.0)
        .gap(4.0)
        .child(
            text(PER_APP_RULES_META.label)
                .key(format!("settings-disclosure-title-{PER_APP_DISCLOSURE_ID}"))
                .font(row_title_font(look))
                .color(c.text_strong)
                .text_highlights(query_highlights(PER_APP_RULES_META.label, query, look))
                .wrap(),
        )
        .child(
            text(PER_APP_RULES_META.description)
                .key(format!("settings-disclosure-desc-{PER_APP_DISCLOSURE_ID}"))
                .font(row_desc_font(look))
                .color(c.text_muted)
                .text_highlights(query_highlights(
                    PER_APP_RULES_META.description,
                    query,
                    look,
                ))
                .wrap(),
        );

    let mut header = row()
        .w_full()
        .min_w(0.0)
        .pl(if expanded { 15.0 } else { 18.0 })
        .pr(18.0)
        .py(15.0)
        .gap(12.0)
        .items_center()
        .hover(look.kit.alpha(c.bg_accent, 0.08))
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .focus_ring(2.0, -2.0, c.border_focus)
        .child(copy);

    if expanded {
        header = header
            .fill(look.kit.alpha(c.bg_accent, 0.06))
            .border_sides([0.0, 0.0, 0.0, 3.0], c.border_focus);
    } else if let Some(summary) = collapsed_summary {
        header = header.child(badge_pill(look, summary.to_owned(), BadgeTone::Muted));
    }

    header.child(look.icon_el(chevron, 15.0, c.text_muted))
}

fn expanded_content(
    state: &SettingsState,
    look: &KylverLook,
    rules: Vec<&WindowRuleSummary>,
    summary: &str,
) -> El {
    let divider = panel_border(look);
    let mut inner = col().w_full().min_w(0.0).child(divided_slot(
        "trans-slot-actions".to_owned(),
        divider,
        action_row(state, look, summary),
    ));

    if state.transparency_ui.add_open {
        inner = inner.child(divided_slot(
            "trans-slot-form".to_owned(),
            divider,
            add_rule_form(state, look),
        ));
    }
    for rule in rules {
        inner = inner.child(divided_slot(
            format!("trans-slot-rule-{}", rule.id),
            divider,
            rule_row(state, look, rule),
        ));
    }
    inner
}

fn divided_slot(key: String, divider: rune::Color, child: El) -> El {
    col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], divider)
        .child(child)
}

fn action_row(state: &SettingsState, look: &KylverLook, summary: &str) -> El {
    let btn = if state.transparency_ui.add_open {
        action_button(
            look,
            "appearance-trans-rule-add-toggle".to_owned(),
            "Cancel",
            None,
            false,
            false,
            |s, _| {
                s.transparency_ui.add_open = false;
            },
        )
    } else {
        primary_add_rule_button(look)
    };

    row()
        .key("appearance-trans-rule-actions")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(12.0)
        .gap(12.0)
        .flex_wrap()
        .items_center()
        .justify_between()
        .child(
            text(summary.to_owned())
                .key("appearance-trans-rule-summary")
                .font(row_desc_font(look))
                .color(look.kit.c.text_base),
        )
        .child(btn)
}

fn primary_add_rule_button(look: &KylverLook) -> El {
    let c = &look.kit.c;
    row()
        .key("appearance-trans-rule-add-toggle")
        .role("button")
        .label("Add App Rule")
        .min_h(32.0)
        .px(14.0)
        .py(6.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(c.bg_accent)
        .hover(look.kit.alpha(c.bg_accent, 0.88))
        .press(look.kit.alpha(c.bg_accent, 0.78))
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(|s: &mut SettingsState, _: &mut Tx| {
            s.transparency_ui.add_open = true;
        })
        .child(look.icon_el(IconName::Plus, 14.0, c.text_inverse))
        .child(
            text("Add App Rule")
                .font(small_medium_font(look))
                .color(c.text_inverse)
                .a11y_hidden(),
        )
}

fn query_highlights(content: &str, query: &SearchQuery, look: &KylverLook) -> Vec<TextHighlight> {
    if query.is_empty() {
        return Vec::new();
    }
    let kit = &look.kit;
    let bg = kit.alpha(kit.c.bg_accent, 0.24);
    let ring = kit.alpha(kit.c.border_focus, 0.75);
    let fg = kit.c.text_strong;
    let radius = look.round(3.0);
    let mut ranges = find_icase_ranges(content, query.tokens());
    merge_ranges(&mut ranges);
    ranges
        .into_iter()
        .map(|range| {
            TextHighlight::new(range, bg)
                .color(fg)
                .ring(ring, 1.0)
                .pad(1.5)
                .vpad(0.5)
                .radius(radius)
        })
        .collect()
}

fn find_icase_ranges(haystack: &str, tokens: &[String]) -> Vec<std::ops::Range<usize>> {
    if haystack.is_ascii() {
        return find_ascii_icase_ranges(haystack.as_bytes(), tokens);
    }
    find_unicode_icase_ranges(haystack, tokens)
}

fn find_ascii_icase_ranges(hb: &[u8], tokens: &[String]) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    for tok in tokens {
        if tok.is_ascii() && !tok.is_empty() {
            find_ascii_token_ranges(hb, tok.as_bytes(), &mut ranges);
        }
    }
    ranges
}

fn find_ascii_token_ranges(hb: &[u8], nb: &[u8], out: &mut Vec<std::ops::Range<usize>>) {
    let mut idx = 0;
    while idx + nb.len() <= hb.len() {
        if hb[idx..idx + nb.len()].eq_ignore_ascii_case(nb) {
            out.push(idx..idx + nb.len());
            idx += nb.len();
        } else {
            idx += 1;
        }
    }
}

fn find_unicode_icase_ranges(haystack: &str, tokens: &[String]) -> Vec<std::ops::Range<usize>> {
    let hay_chars: Vec<(usize, char)> = haystack.char_indices().collect();
    let mut ranges = Vec::new();
    for tok in tokens {
        let tok_chars: Vec<char> = tok.chars().collect();
        if !tok_chars.is_empty() {
            find_unicode_token_ranges(&hay_chars, &tok_chars, &mut ranges);
        }
    }
    ranges
}

fn find_unicode_token_ranges(
    hay_chars: &[(usize, char)],
    tok_chars: &[char],
    out: &mut Vec<std::ops::Range<usize>>,
) {
    let mut idx = 0;
    while idx + tok_chars.len() <= hay_chars.len() {
        if let Some(range) = unicode_match_at(hay_chars, idx, tok_chars) {
            out.push(range);
            idx += tok_chars.len();
        } else {
            idx += 1;
        }
    }
}

fn unicode_match_at(
    hay_chars: &[(usize, char)],
    idx: usize,
    tok_chars: &[char],
) -> Option<std::ops::Range<usize>> {
    let matched = tok_chars
        .iter()
        .enumerate()
        .all(|(off, tc)| hay_chars[idx + off].1.to_lowercase().eq(tc.to_lowercase()));
    if !matched {
        return None;
    }
    let start = hay_chars[idx].0;
    let last = &hay_chars[idx + tok_chars.len() - 1];
    Some(start..(last.0 + last.1.len_utf8()))
}

fn merge_ranges(ranges: &mut Vec<std::ops::Range<usize>>) {
    if ranges.len() <= 1 {
        return;
    }
    ranges.sort_by_key(|r| (r.start, r.end));
    let mut merged: Vec<std::ops::Range<usize>> = Vec::with_capacity(ranges.len());
    for next in ranges.drain(..) {
        if let Some(prev) = merged.last_mut()
            && next.start <= prev.end
        {
            prev.end = prev.end.max(next.end);
            continue;
        }
        merged.push(next);
    }
    *ranges = merged;
}

fn add_rule_form(state: &SettingsState, look: &KylverLook) -> El {
    let app_field = keyed_draft_text_field(
        state,
        look,
        "trans-draft-app-id".to_owned(),
        "Application app_id".to_owned(),
        "app_id (e.g. foot, kitty, org.mozilla.firefox)".to_owned(),
        260.0,
    );
    let label_field = keyed_draft_text_field(
        state,
        look,
        "trans-draft-label".to_owned(),
        "Rule label".to_owned(),
        "Optional display label".to_owned(),
        200.0,
    );
    col()
        .key("appearance-trans-rule-form")
        .w_full()
        .px(18.0)
        .py(12.0)
        .gap(10.0)
        .child(row().w_full().gap(10.0).child(app_field).child(label_field))
        .child(draft_percent_sliders(state, look))
        .child(draft_options_row(state, look))
}

fn draft_options_row(state: &SettingsState, look: &KylverLook) -> El {
    let mode_choices: Vec<OwnedSegmentChoice> = [
        ("Auto", None),
        ("Compositor", Some(TransparencyMode::Compositor)),
        ("Native", Some(TransparencyMode::Native)),
    ]
    .into_iter()
    .map(|(lbl, mode)| {
        let active = state.transparency_ui.draft.mode == mode;
        (
            lbl.to_owned(),
            active,
            Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                s.transparency_ui.draft.mode = mode;
            }) as PickHandler,
        )
    })
    .collect();
    let mode_strip = segmented_toggles_owned(look, "trans-draft-mode", mode_choices);
    let blur_toggle = switch_control(
        look,
        "trans-draft-blur".to_owned(),
        "Blur behind window",
        state.transparency_ui.draft.blur,
        false,
        |s, on, _| s.transparency_ui.draft.blur = on,
    );
    let fs_toggle = switch_control(
        look,
        "trans-draft-fullscreen-exempt".to_owned(),
        "Fullscreen exempt",
        state.transparency_ui.draft.fullscreen_exempt,
        false,
        |s, on, _| s.transparency_ui.draft.fullscreen_exempt = on,
    );
    row()
        .w_full()
        .gap(12.0)
        .flex_wrap()
        .items_center()
        .child(mode_strip)
        .child(labeled_switch(look, "Blur", blur_toggle))
        .child(labeled_switch(look, "Fullscreen exempt", fs_toggle))
        .child(draft_save_button(look))
}

fn labeled_switch(look: &KylverLook, label: &str, control: El) -> El {
    row()
        .gap(6.0)
        .items_center()
        .child(text(label).font(row_desc_font(look)).color(look.text_muted))
        .child(control)
}

fn draft_save_button(look: &KylverLook) -> El {
    action_button(
        look,
        "appearance-trans-rule-save".to_owned(),
        "Save Rule",
        Some(IconName::Check),
        true,
        false,
        |s, _| {
            if let Some(edit) = s.draft_edits.get("trans-draft-app-id") {
                s.transparency_ui.draft.app_id = edit.text.clone();
            }
            if let Some(edit) = s.draft_edits.get("trans-draft-label") {
                s.transparency_ui.draft.label = edit.text.clone();
            }
            s.add_transparency_rule_from_draft();
            if s.save_error.is_none() {
                s.draft_edits.remove("trans-draft-app-id");
                s.draft_edits.remove("trans-draft-label");
            }
        },
    )
}

fn draft_percent_sliders(state: &SettingsState, look: &KylverLook) -> El {
    let opacity_slider = keyed_slider_control(
        state,
        look,
        "trans-draft-opacity".to_owned(),
        "Opacity".to_owned(),
        f64::from(state.transparency_ui.draft.opacity_percent),
        Range::new(MIN_OPACITY_PERCENT, MAX_OPACITY_PERCENT, 1.0),
        "%",
        |s, val, _| {
            s.transparency_ui.draft.opacity_percent =
                val.round().clamp(MIN_OPACITY_PERCENT, MAX_OPACITY_PERCENT) as u8;
        },
    );
    let unfocused_slider = keyed_slider_control(
        state,
        look,
        "trans-draft-unfocused".to_owned(),
        "Unfocused".to_owned(),
        f64::from(state.transparency_ui.draft.unfocused_percent),
        Range::new(MIN_UNFOCUSED_PERCENT, MAX_UNFOCUSED_PERCENT, 1.0),
        "%",
        |s, val, _| {
            s.transparency_ui.draft.unfocused_percent =
                val.round()
                    .clamp(MIN_UNFOCUSED_PERCENT, MAX_UNFOCUSED_PERCENT) as u8;
        },
    );
    row()
        .w_full()
        .gap(16.0)
        .items_center()
        .child(labeled_slider(look, "Opacity", opacity_slider))
        .child(labeled_slider(look, "Unfocused", unfocused_slider))
}

fn labeled_slider(look: &KylverLook, label: &str, control: El) -> El {
    row()
        .gap(8.0)
        .items_center()
        .child(text(label).font(row_desc_font(look)).color(look.text_muted))
        .child(control)
}

struct RuleSliderSpec<'a> {
    rule_id: &'a str,
    title: &'a str,
    opacity: Option<f32>,
    unfocused_multiplier: Option<f32>,
}

fn rule_percent_sliders(state: &SettingsState, look: &KylverLook, spec: RuleSliderSpec<'_>) -> El {
    let theme_t = &state.theme_snapshot.tokens.transparency;
    let opacity_pct = f64::from(
        (spec.opacity.unwrap_or(theme_t.surface_opacity) * 100.0)
            .round()
            .clamp(MIN_OPACITY_PERCENT as f32, MAX_OPACITY_PERCENT as f32),
    );
    let unfocused_pct = f64::from(
        (spec
            .unfocused_multiplier
            .unwrap_or(theme_t.unfocused_multiplier)
            * 100.0)
            .round()
            .clamp(MIN_UNFOCUSED_PERCENT as f32, MAX_UNFOCUSED_PERCENT as f32),
    );
    let op_id = spec.rule_id.to_owned();
    let opacity_slider = keyed_slider_commit_control(
        state,
        look,
        format!("trans-rule-opacity-{}", spec.rule_id),
        format!("Opacity for {}", spec.title),
        opacity_pct,
        Range::new(MIN_OPACITY_PERCENT, MAX_OPACITY_PERCENT, 1.0),
        "%",
        move |s, val, _| {
            let next = (val.clamp(MIN_OPACITY_PERCENT, MAX_OPACITY_PERCENT) / 100.0) as f32;
            s.update_transparency_rule_section(&op_id, |sec| sec.opacity = Some(next));
        },
    );
    let uf_id = spec.rule_id.to_owned();
    let unfocused_slider = keyed_slider_commit_control(
        state,
        look,
        format!("trans-rule-unfocused-{}", spec.rule_id),
        format!("Unfocused multiplier for {}", spec.title),
        unfocused_pct,
        Range::new(MIN_UNFOCUSED_PERCENT, MAX_UNFOCUSED_PERCENT, 1.0),
        "%",
        move |s, val, _| {
            let next = (val.clamp(MIN_UNFOCUSED_PERCENT, MAX_UNFOCUSED_PERCENT) / 100.0) as f32;
            s.update_transparency_rule_section(&uf_id, |sec| {
                sec.unfocused_multiplier = Some(next);
            });
        },
    );
    row()
        .w_full()
        .gap(16.0)
        .items_center()
        .child(labeled_slider(look, "Opacity", opacity_slider))
        .child(labeled_slider(look, "Unfocused", unfocused_slider))
}

fn rule_row(state: &SettingsState, look: &KylverLook, rule: &WindowRuleSummary) -> El {
    let Some(ref trans) = rule.config.transparency else {
        return col();
    };
    let rule_id = rule.id.as_str();
    let title = if rule.config.rule.label.trim().is_empty() {
        rule.id.clone()
    } else {
        rule.config.rule.label.clone()
    };
    let sliders = rule_percent_sliders(
        state,
        look,
        RuleSliderSpec {
            rule_id,
            title: &title,
            opacity: trans.opacity,
            unfocused_multiplier: trans.unfocused_multiplier,
        },
    );
    col()
        .key(format!("trans-rule-row-{rule_id}"))
        .w_full()
        .px(18.0)
        .py(12.0)
        .gap(8.0)
        .child(
            row()
                .w_full()
                .gap(12.0)
                .items_center()
                .justify_between()
                .child(rule_identity(look, rule, &title))
                .child(rule_controls(look, rule_id, &title, trans)),
        )
        .child(sliders)
}

fn rule_identity(look: &KylverLook, rule: &WindowRuleSummary, title: &str) -> El {
    let (badge_label, badge_tone) = rule_badge(rule);
    col()
        .gap(3.0)
        .child(
            row()
                .gap(8.0)
                .items_center()
                .child(
                    text(title.to_owned())
                        .font(row_title_font(look))
                        .color(look.text_base),
                )
                .child(badge_pill(look, badge_label, badge_tone)),
        )
        .child(
            text(match_summary(rule))
                .font(row_desc_font(look))
                .color(look.text_muted),
        )
}

fn rule_badge(rule: &WindowRuleSummary) -> (&'static str, BadgeTone) {
    if rule.layer == RuleSourceLayer::System {
        ("Bundled", BadgeTone::Accent)
    } else if !rule.config.rule.enabled {
        ("Disabled", BadgeTone::Warning)
    } else {
        ("User", BadgeTone::Success)
    }
}

fn rule_controls(
    look: &KylverLook,
    rule_id: &str,
    title: &str,
    trans: &kylver_tokens::TransparencyRuleSection,
) -> El {
    let mode_choices: Vec<OwnedSegmentChoice> = [
        ("Auto", None),
        ("Comp", Some(TransparencyMode::Compositor)),
        ("Native", Some(TransparencyMode::Native)),
    ]
    .into_iter()
    .map(|(lbl, mode)| {
        let active = trans.mode == mode;
        let id = rule_id.to_owned();
        (
            lbl.to_owned(),
            active,
            Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                s.update_transparency_rule_section(&id, |sec| sec.mode = mode);
            }) as PickHandler,
        )
    })
    .collect();
    let mode_strip =
        segmented_toggles_owned(look, &format!("trans-rule-mode-{rule_id}"), mode_choices);
    let blur_id = rule_id.to_owned();
    let blur_switch = switch_control(
        look,
        format!("trans-rule-blur-{rule_id}"),
        &format!("Blur behind {title}"),
        trans.blur == Some(true),
        false,
        move |s, on, _| {
            s.update_transparency_rule_section(&blur_id, |sec| sec.blur = Some(on));
        },
    );
    let clear_id = rule_id.to_owned();
    let remove_btn = danger_action_button(
        look,
        format!("trans-rule-remove-{rule_id}"),
        "Remove",
        Some(IconName::Trash),
        false,
        move |s, _| {
            s.clear_transparency_rule(&clear_id);
        },
    );
    row()
        .gap(10.0)
        .items_center()
        .child(mode_strip)
        .child(blur_switch)
        .child(remove_btn)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_tokens::{
        HdrRuleSection, PlacementRuleSection, RuleMeta, TransparencyRuleSection, WindowRuleConfig,
        WindowRuleMatch,
    };

    use crate::host::InMemorySettingsHost;
    use crate::pages::appearance::matches_search;
    use crate::state::SettingsPage;

    use super::*;

    fn mixed_rule() -> WindowRuleSummary {
        WindowRuleSummary {
            id: "mixed".to_owned(),
            filename: "mixed.toml".to_owned(),
            layer: RuleSourceLayer::User,
            config: WindowRuleConfig {
                rule: RuleMeta {
                    id: "mixed".to_owned(),
                    label: "Mixed".to_owned(),
                    enabled: true,
                    priority: 0,
                },
                matcher: WindowRuleMatch {
                    app_id: Some(MatchPattern::Exact("org.example.Mixed".to_owned())),
                    ..WindowRuleMatch::default()
                },
                placement: Some(PlacementRuleSection {
                    floating: Some(true),
                    ..PlacementRuleSection::default()
                }),
                transparency: Some(TransparencyRuleSection {
                    mode: Some(TransparencyMode::Compositor),
                    opacity: Some(0.85),
                    unfocused_multiplier: Some(0.9),
                    blur: Some(true),
                    fullscreen_exempt: true,
                }),
                hdr: Some(HdrRuleSection::default()),
            },
        }
    }

    fn sys_glass_rule() -> WindowRuleSummary {
        WindowRuleSummary {
            id: "sys-glass".to_owned(),
            filename: "sys-glass.toml".to_owned(),
            layer: RuleSourceLayer::System,
            config: WindowRuleConfig {
                rule: RuleMeta {
                    id: "sys-glass".to_owned(),
                    label: "Sys Glass".to_owned(),
                    enabled: true,
                    priority: 0,
                },
                matcher: WindowRuleMatch {
                    app_id: Some(MatchPattern::Exact("kitty".to_owned())),
                    ..WindowRuleMatch::default()
                },
                placement: None,
                transparency: Some(TransparencyRuleSection {
                    mode: Some(TransparencyMode::Native),
                    blur: Some(true),
                    ..TransparencyRuleSection::default()
                }),
                hdr: None,
            },
        }
    }

    #[test]
    fn transparency_rules_add_edit_clear_and_suppress_lifecycle() {
        let host = Arc::new(InMemorySettingsHost::default());
        host.set_window_rules(vec![mixed_rule(), sys_glass_rule()]);

        let mut state = SettingsState::new(host, SettingsPage::Appearance);
        assert!(matches_search(&state, "per-application"));
        assert!(matches_search(&state, "fullscreen exempt"));
        assert_eq!(state.transparency_rules().len(), 2);

        state.transparency_ui.draft.app_id = "foot".to_owned();
        state.transparency_ui.draft.label = "Foot Terminal".to_owned();
        state.transparency_ui.draft.mode = Some(TransparencyMode::Native);
        state.transparency_ui.draft.opacity_percent = 0;
        state.transparency_ui.draft.unfocused_percent = 200;
        state.transparency_ui.draft.blur = true;
        state.add_transparency_rule_from_draft();
        assert!(state.save_error.is_none());
        assert_eq!(state.transparency_rules().len(), 3);
        let foot_t = state
            .window_rules
            .iter()
            .find(|r| r.id == "foot")
            .expect("foot added")
            .config
            .transparency
            .as_ref()
            .expect("foot trans");
        assert_eq!(
            (foot_t.opacity, foot_t.unfocused_multiplier),
            (Some(0.0), Some(2.0))
        );

        state.update_transparency_rule_section("mixed", |sec| {
            sec.blur = Some(false);
            sec.opacity = Some(0.42);
            sec.unfocused_multiplier = Some(1.75);
        });
        let mixed = state
            .window_rules
            .iter()
            .find(|r| r.id == "mixed")
            .expect("mixed");
        assert!(mixed.config.placement.is_some() && mixed.config.hdr.is_some());
        let mixed_t = mixed.config.transparency.as_ref().expect("mixed trans");
        assert_eq!(
            (mixed_t.blur, mixed_t.opacity, mixed_t.unfocused_multiplier),
            (Some(false), Some(0.42), Some(1.75))
        );

        state.clear_transparency_rule("mixed");
        let mixed = state
            .window_rules
            .iter()
            .find(|r| r.id == "mixed")
            .expect("mixed kept");
        assert!(mixed.config.transparency.is_none());
        assert!(mixed.config.placement.is_some() && mixed.config.hdr.is_some());

        state.clear_transparency_rule("foot");
        assert!(state.window_rules.iter().all(|r| r.id != "foot"));

        state.clear_transparency_rule("sys-glass");
        let sys_glass = state
            .window_rules
            .iter()
            .find(|r| r.id == "sys-glass")
            .expect("sys-glass suppressed");
        assert!(!sys_glass.config.rule.enabled);
        assert_eq!(sys_glass.layer, RuleSourceLayer::User);
    }
}
