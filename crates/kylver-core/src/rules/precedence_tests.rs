// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_tokens::{
    hdr::MatchPattern,
    rules::{RuleMeta, WindowRuleConfig},
};

use super::*;

const APP: &str = "org.kylver.Settings";
const TITLE: &str = "Kylver Settings";
const TAG: &str = "main window";

const INPUT: WindowRuleInput<'static> = WindowRuleInput {
    app_id: APP,
    title: TITLE,
    tag: TAG,
    output_name: "DP-1",
    output_serial: "SN-123",
    is_dialog: false,
    is_modal: false,
};

fn exact(value: &str) -> Option<MatchPattern> {
    Some(MatchPattern::Exact(value.to_owned()))
}

fn glob(value: &str) -> Option<MatchPattern> {
    Some(MatchPattern::Glob(value.to_owned()))
}

fn by_app(app_id: Option<MatchPattern>, title: Option<MatchPattern>) -> WindowRuleMatch {
    WindowRuleMatch {
        app_id,
        title,
        ..WindowRuleMatch::default()
    }
}

fn by_tag(tag: Option<MatchPattern>) -> WindowRuleMatch {
    WindowRuleMatch {
        tag,
        ..WindowRuleMatch::default()
    }
}

fn scoped(matcher: WindowRuleMatch) -> WindowRuleMatch {
    WindowRuleMatch {
        output: Some("DP-1".to_owned()),
        ..matcher
    }
}

fn broad() -> WindowRuleMatch {
    by_app(None, glob("*"))
}

fn most_specific() -> WindowRuleMatch {
    scoped(WindowRuleMatch {
        tag: exact(TAG),
        ..by_app(exact(APP), exact(TITLE))
    })
}

fn rule(
    filename: &str,
    layer: RuleSourceLayer,
    priority: i32,
    matcher: WindowRuleMatch,
) -> WindowRule {
    WindowRule {
        filename: filename.to_owned(),
        path: PathBuf::from(filename),
        layer,
        config: WindowRuleConfig {
            rule: RuleMeta {
                id: filename.to_owned(),
                priority,
                ..RuleMeta::default()
            },
            matcher,
            placement: Some(PlacementRuleSection {
                floating: Some(true),
                ..PlacementRuleSection::default()
            }),
            transparency: Some(TransparencyRuleSection::default()),
            hdr: Some(HdrRuleSection::default()),
        },
    }
}

fn user_rule(filename: &str, priority: i32, matcher: WindowRuleMatch) -> WindowRule {
    rule(filename, RuleSourceLayer::User, priority, matcher)
}

fn system_rule(filename: &str, priority: i32, matcher: WindowRuleMatch) -> WindowRule {
    rule(filename, RuleSourceLayer::System, priority, matcher)
}

fn assert_winner(rules: &[WindowRule], expected: &str) {
    let resolved = resolve_window_rules(rules, INPUT);
    let winners = [
        resolved.placement.map(|(r, _)| r.filename.as_str()),
        resolved.transparency.map(|(r, _)| r.filename.as_str()),
        resolved.hdr.map(|(r, _)| r.filename.as_str()),
    ];
    assert_eq!(winners, [Some(expected); 3]);
}

fn assert_outranks(winner: WindowRule, loser: WindowRule) {
    let expected = winner.filename.clone();
    assert_winner(&[winner.clone(), loser.clone()], &expected);
    assert_winner(&[loser, winner], &expected);
}

#[test]
fn rank_carries_source_layer_and_priority() {
    let rank = match_window_rule(&user_rule("a.toml", 7, most_specific()), INPUT);
    assert_eq!(
        rank,
        Some(UnifiedRuleRank {
            source_layer: RuleSourceLayer::User,
            priority: 7,
            tag_tier: 2,
            tier: 6,
            output_scoped: true,
            filename: "a.toml".to_owned(),
        })
    );
}

#[test]
fn source_layer_outranks_priority_and_specificity() {
    assert_outranks(
        user_rule("a.toml", -500, broad()),
        system_rule("z.toml", 500, most_specific()),
    );
}

#[test]
fn priority_outranks_tag_tier() {
    assert_outranks(
        user_rule("a.toml", 10, by_app(exact(APP), exact(TITLE))),
        user_rule("z.toml", 0, by_tag(glob("*"))),
    );
    assert_outranks(
        user_rule("a.toml", 10, broad()),
        user_rule("z.toml", 0, most_specific()),
    );
}

#[test]
fn tag_tier_outranks_app_and_title_tier_at_equal_priority() {
    assert_outranks(
        user_rule("a.toml", 0, by_tag(glob("main*"))),
        user_rule("z.toml", 0, scoped(by_app(exact(APP), exact(TITLE)))),
    );
    assert_outranks(
        user_rule("a.toml", 0, by_tag(exact(TAG))),
        user_rule(
            "z.toml",
            0,
            scoped(WindowRuleMatch {
                tag: glob("main*"),
                ..by_app(exact(APP), exact(TITLE))
            }),
        ),
    );
}

#[test]
fn app_id_breaks_ties_between_equal_exact_tags() {
    assert_outranks(
        user_rule(
            "a.toml",
            0,
            WindowRuleMatch {
                app_id: exact(APP),
                ..by_tag(exact(TAG))
            },
        ),
        user_rule("z.toml", 0, scoped(by_tag(exact(TAG)))),
    );
}

#[test]
fn six_tier_specificity_orders_rules_at_equal_priority() {
    assert_outranks(
        user_rule("a.toml", 0, by_app(glob("*kylver*"), None)),
        user_rule("z.toml", 0, scoped(by_app(None, exact(TITLE)))),
    );
    let tiers = [
        by_app(glob("*kylver*"), None),
        by_app(glob("*kylver*"), glob("Kylver*")),
        by_app(glob("*kylver*"), exact(TITLE)),
        by_app(exact(APP), None),
        by_app(exact(APP), glob("Kylver*")),
        by_app(exact(APP), exact(TITLE)),
    ];
    for (index, pair) in tiers.windows(2).enumerate() {
        assert_eq!(usize::from(pair[0].specificity_tier()), index + 1);
        assert_outranks(
            user_rule("a.toml", 0, pair[1].clone()),
            user_rule("z.toml", 0, scoped(pair[0].clone())),
        );
    }
}

#[test]
fn output_scope_then_filename_break_remaining_ties() {
    let matcher = by_app(exact(APP), None);
    for selector in ["DP-1", "SN-123"] {
        let scoped_matcher = WindowRuleMatch {
            output: Some(selector.to_owned()),
            ..matcher.clone()
        };
        assert_outranks(
            user_rule("a.toml", 0, scoped_matcher),
            user_rule("z.toml", 0, matcher.clone()),
        );
    }
    assert_outranks(
        user_rule("z.toml", 0, matcher.clone()),
        user_rule("a.toml", 0, matcher),
    );
}

#[test]
fn user_rule_in_one_domain_leaves_other_domains_to_system_rules() {
    let mut user = user_rule("glass.toml", 0, broad());
    user.config.placement = None;
    user.config.hdr = None;
    let rules = [system_rule("default.toml", 0, most_specific()), user];

    let resolved = resolve_window_rules(&rules, INPUT);
    assert_eq!(
        resolved.placement.expect("placement").0.id(),
        "default.toml"
    );
    assert_eq!(
        resolved.transparency.expect("transparency").0.id(),
        "glass.toml"
    );
    assert_eq!(resolved.hdr.expect("hdr").0.id(), "default.toml");
}
