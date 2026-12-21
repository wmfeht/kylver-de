// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_tokens::{
    hdr::MatchPattern,
    rules::{
        HdrRuleSection, PlacementRuleSection, RuleMeta, RuleSourceLayer, TransparencyMode,
        TransparencyRuleSection, WindowRule, WindowRuleConfig, WindowRuleMatch,
    },
};

use super::*;

fn make_rule(filename: &str, priority: i32, matcher: WindowRuleMatch) -> WindowRule {
    WindowRule {
        filename: filename.to_owned(),
        path: PathBuf::from(filename),
        layer: RuleSourceLayer::System,
        config: WindowRuleConfig {
            rule: RuleMeta {
                id: filename
                    .strip_suffix(".toml")
                    .unwrap_or(filename)
                    .to_owned(),
                label: String::new(),
                enabled: true,
                priority,
            },
            matcher,
            placement: None,
            transparency: None,
            hdr: None,
        },
    }
}

fn with_placement(mut rule: WindowRule, floating: bool, centered: bool) -> WindowRule {
    rule.config.placement = Some(PlacementRuleSection {
        floating: Some(floating),
        centered: Some(centered),
        ..PlacementRuleSection::default()
    });
    rule
}

fn with_transparency(mut rule: WindowRule, opacity: f32) -> WindowRule {
    rule.config.transparency = Some(TransparencyRuleSection {
        mode: Some(TransparencyMode::Compositor),
        opacity: Some(opacity),
        ..TransparencyRuleSection::default()
    });
    rule
}

fn with_hdr(mut rule: WindowRule) -> WindowRule {
    rule.config.hdr = Some(HdrRuleSection::default());
    rule
}

#[test]
fn six_tier_specificity_and_rank_tuple_order_rules() {
    let input = WindowRuleInput {
        app_id: "xdg-desktop-portal-gtk",
        title: "Open File",
        output_name: "DP-1",
        output_serial: "SN-123",
        is_dialog: false,
        is_modal: false,
    };

    let t1 = with_placement(
        make_rule(
            "t1.toml",
            100,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Glob("*portal*".into())),
                ..WindowRuleMatch::default()
            },
        ),
        false,
        false,
    );
    let t2 = with_placement(
        make_rule(
            "t2.toml",
            50,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Glob("*portal*".into())),
                title: Some(MatchPattern::Glob("Open*".into())),
                ..WindowRuleMatch::default()
            },
        ),
        false,
        false,
    );
    let t3 = with_placement(
        make_rule(
            "t3.toml",
            40,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Glob("*portal*".into())),
                title: Some(MatchPattern::Exact("Open File".into())),
                ..WindowRuleMatch::default()
            },
        ),
        false,
        false,
    );
    let t4 = with_placement(
        make_rule(
            "t4.toml",
            30,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("xdg-desktop-portal-gtk".into())),
                ..WindowRuleMatch::default()
            },
        ),
        false,
        false,
    );
    let t5 = with_placement(
        make_rule(
            "t5.toml",
            20,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("xdg-desktop-portal-gtk".into())),
                title: Some(MatchPattern::Glob("Open*".into())),
                ..WindowRuleMatch::default()
            },
        ),
        false,
        false,
    );
    let t6 = with_placement(
        make_rule(
            "t6.toml",
            0,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("xdg-desktop-portal-gtk".into())),
                title: Some(MatchPattern::Exact("Open File".into())),
                ..WindowRuleMatch::default()
            },
        ),
        true,
        true,
    );

    let all = vec![t1, t2, t3, t4, t5, t6];
    let (winner, _) = resolve_placement(&all, input).expect("winner");
    assert_eq!(winner.filename, "t6.toml");

    let output_scoped = with_placement(
        make_rule(
            "a-scoped.toml",
            0,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("xdg-desktop-portal-gtk".into())),
                title: Some(MatchPattern::Exact("Open File".into())),
                output: Some("SN-123".into()),
                ..WindowRuleMatch::default()
            },
        ),
        false,
        false,
    );
    let mut with_scope = all.clone();
    with_scope.push(output_scoped);
    assert_eq!(
        resolve_placement(&with_scope, input)
            .expect("scoped")
            .0
            .filename,
        "a-scoped.toml"
    );

    let high_prio = with_placement(
        make_rule(
            "a-prio.toml",
            5,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("xdg-desktop-portal-gtk".into())),
                title: Some(MatchPattern::Exact("Open File".into())),
                output: Some("DP-1".into()),
                ..WindowRuleMatch::default()
            },
        ),
        true,
        true,
    );
    with_scope.push(high_prio);
    assert_eq!(
        resolve_placement(&with_scope, input)
            .expect("prio")
            .0
            .filename,
        "a-prio.toml"
    );

    let later_name = with_placement(
        make_rule(
            "z-tie.toml",
            5,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("xdg-desktop-portal-gtk".into())),
                title: Some(MatchPattern::Exact("Open File".into())),
                output: Some("DP-1".into()),
                ..WindowRuleMatch::default()
            },
        ),
        false,
        false,
    );
    with_scope.push(later_name);
    assert_eq!(
        resolve_placement(&with_scope, input)
            .expect("filename")
            .0
            .filename,
        "z-tie.toml"
    );
}

#[test]
fn domains_resolve_independently_and_disabled_or_empty_rules_never_match() {
    let input = WindowRuleInput {
        app_id: "com.gabm.satty",
        title: "Satty",
        ..WindowRuleInput::default()
    };

    let placement_only = with_placement(
        make_rule(
            "satty.toml",
            0,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("com.gabm.satty".into())),
                ..WindowRuleMatch::default()
            },
        ),
        true,
        true,
    );
    let transparency_only = with_transparency(
        make_rule(
            "satty-glass.toml",
            0,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Glob("*satty*".into())),
                ..WindowRuleMatch::default()
            },
        ),
        0.9,
    );
    let hdr_only = with_hdr(make_rule(
        "satty-hdr.toml",
        0,
        WindowRuleMatch {
            app_id: Some(MatchPattern::Glob("com.gabm.*".into())),
            ..WindowRuleMatch::default()
        },
    ));
    let mut disabled = with_placement(
        make_rule(
            "zz-disabled.toml",
            999,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("com.gabm.satty".into())),
                ..WindowRuleMatch::default()
            },
        ),
        false,
        false,
    );
    disabled.config.rule.enabled = false;
    let empty_match = with_placement(
        make_rule("zz-empty.toml", 999, WindowRuleMatch::default()),
        false,
        false,
    );

    let rules = vec![
        placement_only,
        transparency_only,
        hdr_only,
        disabled,
        empty_match,
    ];
    let resolved = resolve_window_rules(&rules, input);
    assert_eq!(
        resolved.placement.expect("placement").0.filename,
        "satty.toml"
    );
    assert_eq!(
        resolved.transparency.expect("transparency").0.filename,
        "satty-glass.toml"
    );
    assert_eq!(resolved.hdr.expect("hdr").0.filename, "satty-hdr.toml");
}

#[test]
fn dialog_and_modal_flags_filter_matches() {
    let dialog_rule = with_placement(
        make_rule(
            "dialog.toml",
            0,
            WindowRuleMatch {
                dialog: Some(true),
                modal: Some(false),
                ..WindowRuleMatch::default()
            },
        ),
        true,
        true,
    );
    let non_dialog = WindowRuleInput::default();
    assert!(match_window_rule(&dialog_rule, non_dialog).is_none());

    let modal_dialog = WindowRuleInput {
        is_dialog: true,
        is_modal: true,
        ..WindowRuleInput::default()
    };
    assert!(match_window_rule(&dialog_rule, modal_dialog).is_none());

    let non_modal_dialog = WindowRuleInput {
        is_dialog: true,
        is_modal: false,
        ..WindowRuleInput::default()
    };
    assert!(match_window_rule(&dialog_rule, non_modal_dialog).is_some());
}

#[test]
fn protocol_signals_take_precedence_over_rules() {
    let deny_float = PlacementRuleSection {
        floating: Some(false),
        centered: Some(false),
        initial_size: Some([640, 480]),
        ..PlacementRuleSection::default()
    };
    let allow_float = PlacementRuleSection {
        floating: Some(true),
        centered: Some(false),
        initial_size: Some([800, 600]),
        ..PlacementRuleSection::default()
    };

    assert_eq!(
        resolve_initial_placement(
            DialogSignals {
                cross_client_parent: true,
                ..DialogSignals::default()
            },
            Some(&deny_float)
        ),
        InitialPlacement::Float {
            centered: true,
            center_on_parent: true,
            initial_size: Some(Size::new(640, 480)),
        }
    );
    assert_eq!(
        resolve_initial_placement(
            DialogSignals {
                fixed_size: true,
                ..DialogSignals::default()
            },
            None
        ),
        InitialPlacement::Float {
            centered: true,
            center_on_parent: true,
            initial_size: None,
        }
    );
    assert_eq!(
        resolve_initial_placement(DialogSignals::default(), Some(&allow_float)),
        InitialPlacement::Float {
            centered: false,
            center_on_parent: false,
            initial_size: Some(Size::new(800, 600)),
        }
    );
    assert_eq!(
        resolve_initial_placement(DialogSignals::default(), Some(&deny_float)),
        InitialPlacement::Tiled
    );
}

#[test]
fn centered_floating_rect_centers_on_anchor_and_clamps_to_usable() {
    let usable = Rect::new(0.0, 36.0, 1600.0, 864.0);
    let anchor = Rect::new(200.0, 100.0, 800.0, 600.0);
    let rect = centered_floating_rect(usable, anchor, (400.0, 300.0));
    assert_eq!(rect, Rect::new(400.0, 250.0, 400.0, 300.0));

    let edge_anchor = Rect::new(0.0, 36.0, 200.0, 200.0);
    let clamped = centered_floating_rect(usable, edge_anchor, (500.0, 400.0));
    assert_eq!(clamped, Rect::new(0.0, 36.0, 500.0, 400.0));
}

#[test]
fn output_and_output_name_both_checked_with_consistent_case_sensitivity() {
    let both_set = with_placement(
        make_rule(
            "both.toml",
            0,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("app".into())),
                output: Some("DP-1".into()),
                output_name: Some("HDMI-1".into()),
                ..WindowRuleMatch::default()
            },
        ),
        true,
        true,
    );
    let on_dp1 = WindowRuleInput {
        app_id: "app",
        title: "",
        output_name: "DP-1",
        output_serial: "SN-1",
        is_dialog: false,
        is_modal: false,
    };
    assert!(
        resolve_placement(std::slice::from_ref(&both_set), on_dp1).is_none(),
        "output_name mismatch must not be silently ignored when output is also set"
    );

    let lower_case = WindowRuleInput {
        app_id: "app",
        title: "",
        output_name: "dp-1",
        output_serial: "SN-1",
        is_dialog: false,
        is_modal: false,
    };
    let output_only = with_placement(
        make_rule(
            "output-only.toml",
            0,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("app".into())),
                output: Some("DP-1".into()),
                ..WindowRuleMatch::default()
            },
        ),
        true,
        true,
    );
    assert!(
        resolve_placement(std::slice::from_ref(&output_only), lower_case).is_none(),
        "output matching must align with case-sensitive output_scope_matches"
    );
    assert!(resolve_placement(std::slice::from_ref(&output_only), on_dp1).is_some());
}

#[test]
fn output_and_output_serial_and_output_name_use_and_semantics() {
    let serial_and_output = with_placement(
        make_rule(
            "serial-and-output.toml",
            0,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("app".into())),
                output_serial: Some("SN-1".into()),
                output: Some("HDMI-1".into()),
                ..WindowRuleMatch::default()
            },
        ),
        true,
        true,
    );
    let dp1_sn1 = WindowRuleInput {
        app_id: "app",
        title: "",
        output_name: "DP-1",
        output_serial: "SN-1",
        is_dialog: false,
        is_modal: false,
    };
    let hdmi1_sn1 = WindowRuleInput {
        output_name: "HDMI-1",
        ..dp1_sn1
    };
    assert!(
        resolve_placement(std::slice::from_ref(&serial_and_output), dp1_sn1).is_none(),
        "mismatched output must reject rule even when output_serial matches"
    );
    assert!(
        resolve_placement(std::slice::from_ref(&serial_and_output), hdmi1_sn1).is_some(),
        "rule must match when both output_serial and output match"
    );

    let all_three = with_placement(
        make_rule(
            "all-three.toml",
            0,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("app".into())),
                output_serial: Some("SN-1".into()),
                output_name: Some("DP-1".into()),
                output: Some("DP-1".into()),
                ..WindowRuleMatch::default()
            },
        ),
        true,
        true,
    );
    assert!(resolve_placement(std::slice::from_ref(&all_three), hdmi1_sn1).is_none());
    assert!(resolve_placement(std::slice::from_ref(&all_three), dp1_sn1).is_some());
}
