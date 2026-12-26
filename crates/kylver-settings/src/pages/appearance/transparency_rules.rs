// SPDX-License-Identifier: MIT

use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_protocol::ipc::WindowRuleSummary;
use kylver_tokens::{RuleSourceLayer, TransparencyMode, hdr::MatchPattern};
use rune::{El, Tx, col, row, text};

use crate::controls::{
    BadgeTone, DisclosureSpec, OwnedSegmentChoice, PickHandler, Range, action_button, badge_pill,
    danger_action_button, disclosure_row, group_card, keyed_draft_text_field,
    keyed_slider_commit_control, keyed_slider_control, option_row, row_desc_font, row_title_font,
    segmented_toggles_owned, switch_control,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

const PER_APP_RULES_META: SearchMeta = SearchMeta::new(
    "transparency-app-rules-header",
    "Per-application transparency rules",
    "Unruled windows stay 100% opaque with zero blur. Rules live in ~/.config/kylver/rules/*.toml and preserve sibling [placement] and [hdr] sections.",
    "transparency per-application window rules app_id opacity blur native compositor fullscreen exempt rules/*.toml",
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
    let count = rules.len();
    let summary = match count {
        0 => "No rules".to_owned(),
        1 => "1 rule".to_owned(),
        n => format!("{n} rules"),
    };
    let expanded = state.is_disclosure_open(PER_APP_DISCLOSURE_ID, !query.is_empty());
    let spec = DisclosureSpec::new(
        PER_APP_DISCLOSURE_ID,
        PER_APP_RULES_META.label,
        PER_APP_RULES_META.description,
        expanded,
    )
    .summary(summary);
    let disclosure = disclosure_row(look, spec, || {
        let mut rows: Vec<Option<El>> = vec![Some(toolbar_row(state, look))];
        if state.transparency_add_open {
            rows.push(Some(add_rule_form(state, look)));
        }
        if rules.is_empty() {
            rows.push(Some(empty_row(look)));
        } else {
            for rule in rules {
                rows.push(Some(rule_row(state, look, rule)));
            }
        }
        group_card(look, rows)
    });
    group_card(look, vec![Some(disclosure)])
}

fn toolbar_row(state: &SettingsState, look: &KylverLook) -> El {
    let btn = action_button(
        look,
        "appearance-trans-rule-add-toggle".to_owned(),
        if state.transparency_add_open {
            "Cancel"
        } else {
            "+ Add App Rule"
        },
        Some(IconName::Plus),
        !state.transparency_add_open,
        false,
        |s, _| {
            s.transparency_add_open = !s.transparency_add_open;
        },
    );
    option_row(look, PER_APP_RULES_META.row_spec(), btn)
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
    let mode_choices: Vec<OwnedSegmentChoice> = [
        ("Auto", None),
        ("Compositor", Some(TransparencyMode::Compositor)),
        ("Native", Some(TransparencyMode::Native)),
    ]
    .into_iter()
    .map(|(lbl, mode)| {
        let active = state.transparency_draft.mode == mode;
        (
            lbl.to_owned(),
            active,
            Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                s.transparency_draft.mode = mode;
            }) as PickHandler,
        )
    })
    .collect();
    let mode_strip = segmented_toggles_owned(look, "trans-draft-mode", mode_choices);
    let blur_toggle = switch_control(
        look,
        "trans-draft-blur".to_owned(),
        "Blur behind window",
        state.transparency_draft.blur,
        false,
        |s, on, _| s.transparency_draft.blur = on,
    );
    let fs_toggle = switch_control(
        look,
        "trans-draft-fullscreen-exempt".to_owned(),
        "Fullscreen exempt",
        state.transparency_draft.fullscreen_exempt,
        false,
        |s, on, _| s.transparency_draft.fullscreen_exempt = on,
    );
    let save_btn = action_button(
        look,
        "appearance-trans-rule-save".to_owned(),
        "Save Rule",
        Some(IconName::Check),
        true,
        false,
        |s, _| {
            if let Some(edit) = s.draft_edits.get("trans-draft-app-id") {
                s.transparency_draft.app_id = edit.text.clone();
            }
            if let Some(edit) = s.draft_edits.get("trans-draft-label") {
                s.transparency_draft.label = edit.text.clone();
            }
            s.add_transparency_rule_from_draft();
            if s.save_error.is_none() {
                s.draft_edits.remove("trans-draft-app-id");
                s.draft_edits.remove("trans-draft-label");
            }
        },
    );
    let sliders = draft_percent_sliders(state, look);

    col()
        .key("appearance-trans-rule-form")
        .w_full()
        .px(18.0)
        .py(12.0)
        .gap(10.0)
        .child(row().w_full().gap(10.0).child(app_field).child(label_field))
        .child(sliders)
        .child(
            row()
                .w_full()
                .gap(12.0)
                .items_center()
                .child(mode_strip)
                .child(
                    row()
                        .gap(6.0)
                        .items_center()
                        .child(
                            text("Blur")
                                .font(row_desc_font(look))
                                .color(look.text_muted),
                        )
                        .child(blur_toggle),
                )
                .child(
                    row()
                        .gap(6.0)
                        .items_center()
                        .child(
                            text("Fullscreen exempt")
                                .font(row_desc_font(look))
                                .color(look.text_muted),
                        )
                        .child(fs_toggle),
                )
                .child(save_btn),
        )
}

fn draft_percent_sliders(state: &SettingsState, look: &KylverLook) -> El {
    let opacity_slider = keyed_slider_control(
        state,
        look,
        "trans-draft-opacity".to_owned(),
        "Opacity".to_owned(),
        f64::from(state.transparency_draft.opacity_percent),
        Range::new(MIN_OPACITY_PERCENT, MAX_OPACITY_PERCENT, 1.0),
        "%",
        |s, val, _| {
            s.transparency_draft.opacity_percent =
                val.round().clamp(MIN_OPACITY_PERCENT, MAX_OPACITY_PERCENT) as u8;
        },
    );
    let unfocused_slider = keyed_slider_control(
        state,
        look,
        "trans-draft-unfocused".to_owned(),
        "Unfocused".to_owned(),
        f64::from(state.transparency_draft.unfocused_percent),
        Range::new(MIN_UNFOCUSED_PERCENT, MAX_UNFOCUSED_PERCENT, 1.0),
        "%",
        |s, val, _| {
            s.transparency_draft.unfocused_percent =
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

fn rule_percent_sliders(
    state: &SettingsState,
    look: &KylverLook,
    rule_id: &str,
    title: &str,
    opacity: Option<f32>,
    unfocused_multiplier: Option<f32>,
) -> El {
    let theme_t = &state.theme_snapshot.tokens.transparency;
    let opacity_pct = f64::from(
        (opacity.unwrap_or(theme_t.surface_opacity) * 100.0)
            .round()
            .clamp(MIN_OPACITY_PERCENT as f32, MAX_OPACITY_PERCENT as f32),
    );
    let unfocused_pct = f64::from(
        (unfocused_multiplier.unwrap_or(theme_t.unfocused_multiplier) * 100.0)
            .round()
            .clamp(MIN_UNFOCUSED_PERCENT as f32, MAX_UNFOCUSED_PERCENT as f32),
    );
    let op_id = rule_id.to_owned();
    let opacity_slider = keyed_slider_commit_control(
        state,
        look,
        format!("trans-rule-opacity-{rule_id}"),
        format!("Opacity for {title}"),
        opacity_pct,
        Range::new(MIN_OPACITY_PERCENT, MAX_OPACITY_PERCENT, 1.0),
        "%",
        move |s, val, _| {
            let next = (val.clamp(MIN_OPACITY_PERCENT, MAX_OPACITY_PERCENT) / 100.0) as f32;
            s.update_transparency_rule_section(&op_id, |sec| sec.opacity = Some(next));
        },
    );
    let uf_id = rule_id.to_owned();
    let unfocused_slider = keyed_slider_commit_control(
        state,
        look,
        format!("trans-rule-unfocused-{rule_id}"),
        format!("Unfocused multiplier for {title}"),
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

fn empty_row(look: &KylverLook) -> El {
    row().w_full().px(18.0).py(14.0).child(
        text(
            "No per-application [transparency] rules configured. All client windows render opaque.",
        )
        .font(row_desc_font(look))
        .color(look.text_muted),
    )
}

fn rule_row(state: &SettingsState, look: &KylverLook, rule: &WindowRuleSummary) -> El {
    let Some(ref trans) = rule.config.transparency else {
        return col();
    };
    let rule_id = rule.id.clone();
    let title = if rule.config.rule.label.trim().is_empty() {
        rule.id.clone()
    } else {
        rule.config.rule.label.clone()
    };
    let subtitle = match_summary(rule);
    let badge_label = if rule.layer == RuleSourceLayer::System {
        "Bundled"
    } else if !rule.config.rule.enabled {
        "Disabled"
    } else {
        "User"
    };
    let badge_tone = if !rule.config.rule.enabled {
        BadgeTone::Warning
    } else if rule.layer == RuleSourceLayer::System {
        BadgeTone::Accent
    } else {
        BadgeTone::Success
    };

    let mode_choices: Vec<OwnedSegmentChoice> = [
        ("Auto", None),
        ("Comp", Some(TransparencyMode::Compositor)),
        ("Native", Some(TransparencyMode::Native)),
    ]
    .into_iter()
    .map(|(lbl, mode)| {
        let active = trans.mode == mode;
        let id = rule_id.clone();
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

    let blur_id = rule_id.clone();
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

    let clear_id = rule_id.clone();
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

    let sliders = rule_percent_sliders(
        state,
        look,
        &rule_id,
        &title,
        trans.opacity,
        trans.unfocused_multiplier,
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
                .child(
                    col()
                        .gap(3.0)
                        .child(
                            row()
                                .gap(8.0)
                                .items_center()
                                .child(text(title).font(row_title_font(look)).color(look.text_base))
                                .child(badge_pill(look, badge_label, badge_tone)),
                        )
                        .child(
                            text(subtitle)
                                .font(row_desc_font(look))
                                .color(look.text_muted),
                        ),
                )
                .child(
                    row()
                        .gap(10.0)
                        .items_center()
                        .child(mode_strip)
                        .child(blur_switch)
                        .child(remove_btn),
                ),
        )
        .child(sliders)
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

    #[test]
    fn transparency_rules_add_edit_clear_and_suppress_lifecycle() {
        let host = Arc::new(InMemorySettingsHost::default());
        host.set_window_rules(vec![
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
            },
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
            },
        ]);

        let mut state = SettingsState::new(host, SettingsPage::Appearance);
        assert!(matches_search(&state, "per-application"));
        assert!(matches_search(&state, "fullscreen exempt"));
        assert_eq!(state.transparency_rules().len(), 2);

        state.transparency_draft.app_id = "foot".to_owned();
        state.transparency_draft.label = "Foot Terminal".to_owned();
        state.transparency_draft.mode = Some(TransparencyMode::Native);
        state.transparency_draft.opacity_percent = 0;
        state.transparency_draft.unfocused_percent = 200;
        state.transparency_draft.blur = true;
        state.add_transparency_rule_from_draft();
        assert!(state.save_error.is_none());
        assert_eq!(state.transparency_rules().len(), 3);
        let foot = state
            .window_rules
            .iter()
            .find(|r| r.id == "foot")
            .expect("foot added");
        let foot_t = foot.config.transparency.as_ref().expect("foot trans");
        assert_eq!(foot_t.opacity, Some(0.0));
        assert_eq!(foot_t.unfocused_multiplier, Some(2.0));

        // Update blur, opacity, and unfocused_multiplier on mixed while preserving sibling placement & hdr.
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
        assert!(mixed.config.placement.is_some());
        assert!(mixed.config.hdr.is_some());
        let mixed_t = mixed.config.transparency.as_ref().expect("mixed trans");
        assert_eq!(mixed_t.blur, Some(false));
        assert_eq!(mixed_t.opacity, Some(0.42));
        assert_eq!(mixed_t.unfocused_multiplier, Some(1.75));

        // Clearing mixed removes only [transparency], keeping [placement] & [hdr].
        state.clear_transparency_rule("mixed");
        let mixed = state
            .window_rules
            .iter()
            .find(|r| r.id == "mixed")
            .expect("mixed kept");
        assert!(mixed.config.transparency.is_none());
        assert!(mixed.config.placement.is_some());
        assert!(mixed.config.hdr.is_some());

        // Clearing user-only rule deletes it outright.
        state.clear_transparency_rule("foot");
        assert!(state.window_rules.iter().all(|r| r.id != "foot"));

        // Clearing bundled transparency-only rule suppresses it with enabled = false.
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
