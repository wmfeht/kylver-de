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
        tag: "",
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
fn parentless_and_parented_xdg_dialog_signals_resolve_placement() {
    let parentless_gtk_window = DialogSignals {
        has_dialog_role: true,
        ..DialogSignals::default()
    };
    assert!(!parentless_gtk_window.is_dialog());
    assert_eq!(
        resolve_initial_placement(parentless_gtk_window, None),
        InitialPlacement::Tiled
    );

    let parented_dialog = DialogSignals {
        has_dialog_role: true,
        has_parent: true,
        ..DialogSignals::default()
    };
    assert!(parented_dialog.is_dialog());
    assert_eq!(
        resolve_initial_placement(parented_dialog, None),
        InitialPlacement::Float {
            centered: true,
            center_on_parent: true,
            initial_size: None,
        }
    );
}

#[test]
fn explicit_floating_false_overrides_heuristics_but_not_modal() {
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
                is_modal: true,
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

    for heuristic in [
        DialogSignals {
            cross_client_parent: true,
            ..DialogSignals::default()
        },
        DialogSignals {
            has_dialog_role: true,
            has_parent: true,
            ..DialogSignals::default()
        },
        DialogSignals {
            fixed_size: true,
            ..DialogSignals::default()
        },
    ] {
        assert_eq!(
            resolve_initial_placement(heuristic, None),
            InitialPlacement::Float {
                centered: true,
                center_on_parent: true,
                initial_size: None,
            }
        );
        assert_eq!(
            resolve_initial_placement(heuristic, Some(&deny_float)),
            InitialPlacement::Tiled
        );
    }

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
        tag: "",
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
        tag: "",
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
        tag: "",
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

#[test]
fn unruled_window_is_strictly_opaque_with_no_blur() {
    let ctx = TransparencyContext {
        is_focused: false,
        is_fullscreen: false,
        is_rune_surface: false,
        active_sync_plugins: &[],
        theme_surface_opacity: 0.75,
        theme_unfocused_multiplier: 0.8,
        theme_backdrop_blur_px: 24,
    };
    let eff = resolve_effective_transparency(None, "org.mozilla.firefox", &ctx);
    assert_eq!(eff, EffectiveWindowTransparency::OPAQUE);
    assert!(!eff.ruled);
    assert!((eff.opacity_multiplier - 1.0).abs() < 1e-6);
    assert!(!eff.blur_enabled);
    assert_eq!(eff.blur_px, 0);
    assert!(!eff.forces_compositing());
}

#[test]
fn three_layer_native_transparency_detection_and_override() {
    let active_sync = vec!["kylver.foot".to_owned(), "kylver.strata".to_owned()];
    let auto_rule = TransparencyRuleSection {
        mode: None,
        opacity: Some(0.8),
        unfocused_multiplier: Some(0.9),
        blur: Some(true),
        fullscreen_exempt: true,
    };
    let native_rule = TransparencyRuleSection {
        mode: Some(kylver_tokens::rules::TransparencyMode::Native),
        ..auto_rule.clone()
    };
    let compositor_rule = TransparencyRuleSection {
        mode: Some(kylver_tokens::rules::TransparencyMode::Compositor),
        ..auto_rule.clone()
    };

    let base_ctx = TransparencyContext {
        is_focused: true,
        is_fullscreen: false,
        is_rune_surface: false,
        active_sync_plugins: &active_sync,
        theme_surface_opacity: 0.9,
        theme_unfocused_multiplier: 0.95,
        theme_backdrop_blur_px: 20,
    };

    // Layer 1: Rune surface skips opacity multiplication in auto mode while keeping opt-in blur.
    let rune_ctx = TransparencyContext {
        is_rune_surface: true,
        ..base_ctx
    };
    let rune_eff = resolve_effective_transparency(Some(&auto_rule), "kylver-settings", &rune_ctx);
    assert_eq!(
        rune_eff.native_source,
        NativeTransparencySource::RuneSurface
    );
    assert!((rune_eff.opacity_multiplier - 1.0).abs() < 1e-6);
    assert!(rune_eff.blur_enabled);
    assert_eq!(rune_eff.blur_px, 20);

    // Layer 2: Active sync plugin (foot & strata) skips opacity multiplication in auto mode.
    assert_eq!(sync_plugin_for_app_id("footclient"), Some("kylver.foot"));
    assert_eq!(
        sync_plugin_for_app_id("com.mitchellh.ghostty"),
        Some("kylver.ghostty")
    );
    assert_eq!(sync_plugin_for_app_id("kitty"), Some("kylver.kitty"));
    assert_eq!(
        sync_plugin_for_app_id("Alacritty"),
        Some("kylver.alacritty")
    );
    assert_eq!(sync_plugin_for_app_id("strata"), Some("kylver.strata"));
    let foot_eff = resolve_effective_transparency(Some(&auto_rule), "foot", &base_ctx);
    assert_eq!(
        foot_eff.native_source,
        NativeTransparencySource::SyncPlugin("kylver.foot")
    );
    assert!((foot_eff.opacity_multiplier - 1.0).abs() < 1e-6);
    assert!(foot_eff.blur_enabled);

    // Inactive sync plugin (kitty not in active_sync) applies compositor opacity.
    let kitty_eff = resolve_effective_transparency(Some(&auto_rule), "kitty", &base_ctx);
    assert_eq!(kitty_eff.native_source, NativeTransparencySource::None);
    assert!((kitty_eff.opacity_multiplier - 0.8).abs() < 1e-6);

    // Layer 3: Explicit mode = "native" skips opacity multiplication while allowing opt-in blur.
    let native_eff =
        resolve_effective_transparency(Some(&native_rule), "org.example.App", &base_ctx);
    assert_eq!(
        native_eff.native_source,
        NativeTransparencySource::RuleNative
    );
    assert!((native_eff.opacity_multiplier - 1.0).abs() < 1e-6);
    assert!(native_eff.blur_enabled);

    // Explicit mode = "compositor" overrides Layer 1 and Layer 2 and clears native_source.
    let forced_eff = resolve_effective_transparency(Some(&compositor_rule), "foot", &rune_ctx);
    assert_eq!(forced_eff.native_source, NativeTransparencySource::None);
    assert!((forced_eff.opacity_multiplier - 0.8).abs() < 1e-6);
    assert!(forced_eff.blur_enabled);
}

#[test]
fn unfocused_multiplier_theme_fallback_and_fullscreen_exemption() {
    let rule = TransparencyRuleSection {
        mode: Some(kylver_tokens::rules::TransparencyMode::Compositor),
        opacity: None,
        unfocused_multiplier: None,
        blur: Some(true),
        fullscreen_exempt: true,
    };
    let focused_ctx = TransparencyContext {
        is_focused: true,
        is_fullscreen: false,
        is_rune_surface: false,
        active_sync_plugins: &[],
        theme_surface_opacity: 0.9,
        theme_unfocused_multiplier: 0.8,
        theme_backdrop_blur_px: 18,
    };
    let focused = resolve_effective_transparency(Some(&rule), "app", &focused_ctx);
    assert!((focused.opacity_multiplier - 0.9).abs() < 1e-6);
    assert!((focused.combined_opacity(0.5) - 0.45).abs() < 1e-6);

    let unfocused = resolve_effective_transparency(
        Some(&rule),
        "app",
        &TransparencyContext {
            is_focused: false,
            ..focused_ctx
        },
    );
    assert!((unfocused.opacity_multiplier - 0.72).abs() < 1e-6);

    let fs_exempt = resolve_effective_transparency(
        Some(&rule),
        "app",
        &TransparencyContext {
            is_fullscreen: true,
            ..focused_ctx
        },
    );
    assert!(fs_exempt.fullscreen_exempted);
    assert!((fs_exempt.opacity_multiplier - 1.0).abs() < 1e-6);
    assert!(!fs_exempt.blur_enabled);
    assert!(!fs_exempt.forces_compositing());

    let fs_opt_in = TransparencyRuleSection {
        fullscreen_exempt: false,
        ..rule
    };
    let fs_active = resolve_effective_transparency(
        Some(&fs_opt_in),
        "app",
        &TransparencyContext {
            is_fullscreen: true,
            ..focused_ctx
        },
    );
    assert!(!fs_active.fullscreen_exempted);
    assert!((fs_active.opacity_multiplier - 0.9).abs() < 1e-6);
    assert!(fs_active.blur_enabled);
    assert!(fs_active.forces_compositing());
}

#[test]
fn user_override_floating_false_wins_over_lower_priority_default_and_clamps_size() {
    let input = WindowRuleInput {
        app_id: "org.kylver.Settings",
        title: "Kylver Settings",
        ..WindowRuleInput::default()
    };
    let mut default_rule = with_placement(
        make_rule(
            "kylver-settings.toml",
            -100,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("org.kylver.Settings".into())),
                ..WindowRuleMatch::default()
            },
        ),
        true,
        true,
    );
    default_rule
        .config
        .placement
        .as_mut()
        .expect("placement")
        .initial_size = Some([1200, 760]);

    let default_placement = resolve_placement(std::slice::from_ref(&default_rule), input)
        .expect("default placement")
        .1;
    assert_eq!(
        resolve_initial_placement(DialogSignals::default(), Some(default_placement)),
        InitialPlacement::Float {
            centered: true,
            center_on_parent: true,
            initial_size: Some(Size::new(1200, 760)),
        }
    );

    let mut user_override = with_placement(
        make_rule(
            "a-settings-tiled.toml",
            0,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("org.kylver.Settings".into())),
                ..WindowRuleMatch::default()
            },
        ),
        false,
        false,
    );
    user_override.layer = RuleSourceLayer::User;

    let rules = vec![default_rule, user_override];
    let (winner, section) = resolve_placement(&rules, input).expect("override winner");
    assert_eq!(winner.filename, "a-settings-tiled.toml");
    assert_eq!(winner.layer, RuleSourceLayer::User);
    assert_eq!(
        resolve_initial_placement(DialogSignals::default(), Some(section)),
        InitialPlacement::Tiled
    );

    let small_usable = Rect::new(0.0, 36.0, 1280.0, 684.0);
    let small_rect = centered_floating_rect(small_usable, small_usable, (1200.0, 796.0));
    assert_eq!(small_rect.y, 36.0);
    assert_eq!(small_rect.height, 684.0);
    assert!(small_rect.width <= 1280.0);

    let ultrawide_usable = Rect::new(0.0, 36.0, 3440.0, 1404.0);
    let ultrawide_rect =
        centered_floating_rect(ultrawide_usable, ultrawide_usable, (1200.0, 796.0));
    assert_eq!(ultrawide_rect.width, 1200.0);
    assert_eq!(ultrawide_rect.height, 796.0);
    assert_eq!(ultrawide_rect.x, (3440.0 - 1200.0) * 0.5);
    assert_eq!(ultrawide_rect.y, 36.0 + (1404.0 - 796.0) * 0.5);
}

#[test]
fn tag_matching_requires_non_empty_tag_and_matches_across_domains() {
    let tag_glob_star = with_placement(
        make_rule(
            "any-tag.toml",
            0,
            WindowRuleMatch {
                tag: Some(MatchPattern::Glob("*".into())),
                ..WindowRuleMatch::default()
            },
        ),
        true,
        true,
    );
    let tag_exact = with_placement(
        make_rule(
            "pip.toml",
            0,
            WindowRuleMatch {
                tag: Some(MatchPattern::Exact("Picture-in-Picture".into())),
                ..WindowRuleMatch::default()
            },
        ),
        true,
        true,
    );
    let tag_trans = with_transparency(
        make_rule(
            "pip-glass.toml",
            0,
            WindowRuleMatch {
                tag: Some(MatchPattern::Exact("picture-in-picture".into())),
                ..WindowRuleMatch::default()
            },
        ),
        0.8,
    );
    let tag_hdr = with_hdr(make_rule(
        "pip-hdr.toml",
        0,
        WindowRuleMatch {
            tag: Some(MatchPattern::Glob("picture-*".into())),
            ..WindowRuleMatch::default()
        },
    ));
    let rules = vec![tag_glob_star, tag_exact, tag_trans, tag_hdr];

    let untagged = WindowRuleInput {
        app_id: "firefox",
        title: "Video",
        ..WindowRuleInput::default()
    };
    let none_resolved = resolve_window_rules(&rules, untagged);
    assert!(none_resolved.placement.is_none());
    assert!(none_resolved.transparency.is_none());
    assert!(none_resolved.hdr.is_none());

    let tagged = WindowRuleInput {
        app_id: "firefox",
        title: "Video",
        tag: "picture-in-picture",
        ..WindowRuleInput::default()
    };
    let resolved = resolve_window_rules(&rules, tagged);
    assert_eq!(
        resolved.placement.expect("placement").0.filename,
        "pip.toml"
    );
    assert_eq!(
        resolved.transparency.expect("transparency").0.filename,
        "pip-glass.toml"
    );
    assert_eq!(resolved.hdr.expect("hdr").0.filename, "pip-hdr.toml");
}

#[test]
fn tag_tier_outranks_app_id_and_title_including_bundled_defaults() {
    let input = WindowRuleInput {
        app_id: "org.kylver.Settings",
        title: "Kylver Settings",
        tag: "main window",
        ..WindowRuleInput::default()
    };
    let settings_default = with_placement(
        make_rule(
            "kylver-settings.toml",
            -100,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("org.kylver.Settings".into())),
                ..WindowRuleMatch::default()
            },
        ),
        true,
        true,
    );
    let app_and_title = with_placement(
        make_rule(
            "settings-title.toml",
            50,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("org.kylver.Settings".into())),
                title: Some(MatchPattern::Exact("Kylver Settings".into())),
                ..WindowRuleMatch::default()
            },
        ),
        true,
        true,
    );
    let tag_glob = with_placement(
        make_rule(
            "main-glob.toml",
            0,
            WindowRuleMatch {
                tag: Some(MatchPattern::Glob("main*".into())),
                ..WindowRuleMatch::default()
            },
        ),
        false,
        false,
    );
    let tag_exact = with_placement(
        make_rule(
            "main-exact.toml",
            0,
            WindowRuleMatch {
                tag: Some(MatchPattern::Exact("main window".into())),
                ..WindowRuleMatch::default()
            },
        ),
        false,
        false,
    );
    let app_and_tag = with_placement(
        make_rule(
            "settings-main.toml",
            0,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("org.kylver.Settings".into())),
                tag: Some(MatchPattern::Exact("main window".into())),
                ..WindowRuleMatch::default()
            },
        ),
        true,
        false,
    );

    let rules_no_app_tag = vec![
        settings_default.clone(),
        app_and_title.clone(),
        tag_glob.clone(),
    ];
    assert_eq!(
        resolve_placement(&rules_no_app_tag, input)
            .expect("tag glob wins over app+title")
            .0
            .filename,
        "main-glob.toml"
    );

    let rules_with_exact = vec![
        settings_default.clone(),
        app_and_title,
        tag_glob,
        tag_exact.clone(),
    ];
    assert_eq!(
        resolve_placement(&rules_with_exact, input)
            .expect("tag exact wins over tag glob")
            .0
            .filename,
        "main-exact.toml"
    );

    let rules_all = vec![settings_default, tag_exact, app_and_tag];
    assert_eq!(
        resolve_placement(&rules_all, input)
            .expect("app+tag wins over tag alone")
            .0
            .filename,
        "settings-main.toml"
    );
}

#[test]
fn session_restore_precedes_tag_rules_and_defaults_and_blocks_reeval() {
    let default_rule = with_placement(
        make_rule(
            "kylver-settings.toml",
            -100,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("org.kylver.Settings".into())),
                ..WindowRuleMatch::default()
            },
        ),
        true,
        true,
    );
    let tag_rule = with_placement(
        make_rule(
            "tag-tiled.toml",
            0,
            WindowRuleMatch {
                tag: Some(MatchPattern::Exact("main".into())),
                ..WindowRuleMatch::default()
            },
        ),
        false,
        false,
    );

    let (_, default_src) = resolve_initial_placement_with_source(
        DialogSignals::default(),
        default_rule
            .config
            .placement
            .as_ref()
            .map(|s| (&default_rule, s)),
        None,
    );
    assert_eq!(default_src, PlacementSource::Rule);
    assert!(default_src.allows_rule_reevaluation());

    let (tag_placement, tag_src) = resolve_initial_placement_with_source(
        DialogSignals::default(),
        tag_rule.config.placement.as_ref().map(|s| (&tag_rule, s)),
        None,
    );
    assert_eq!(tag_placement, InitialPlacement::Tiled);
    assert_eq!(tag_src, PlacementSource::TagRule);
    assert!(tag_src.allows_rule_reevaluation());

    let restored = InitialPlacement::Float {
        centered: false,
        center_on_parent: false,
        initial_size: Some(Size::new(640, 480)),
    };
    let (final_placement, final_src) = resolve_initial_placement_with_source(
        DialogSignals::default(),
        tag_rule.config.placement.as_ref().map(|s| (&tag_rule, s)),
        Some(restored),
    );
    assert_eq!(final_placement, restored);
    assert_eq!(final_src, PlacementSource::SessionRestore);
    assert!(!final_src.allows_rule_reevaluation());
    assert!(!PlacementSource::UserOverride.allows_rule_reevaluation());
    assert!(PlacementSource::Default < PlacementSource::Rule);
    assert!(PlacementSource::Rule < PlacementSource::TagRule);
    assert!(PlacementSource::TagRule < PlacementSource::UserOverride);
    assert!(PlacementSource::UserOverride < PlacementSource::SessionRestore);
}

#[test]
fn empty_placement_section_does_not_shadow_matching_rule() {
    let input = WindowRuleInput {
        app_id: "org.kylver.Settings",
        title: "Kylver Settings",
        tag: "settings",
        ..WindowRuleInput::default()
    };
    let settings_default = with_placement(
        make_rule(
            "kylver-settings.toml",
            -100,
            WindowRuleMatch {
                app_id: Some(MatchPattern::Exact("org.kylver.Settings".into())),
                ..WindowRuleMatch::default()
            },
        ),
        true,
        true,
    );
    let mut empty_placement = make_rule(
        "empty-placement.toml",
        100,
        WindowRuleMatch {
            tag: Some(MatchPattern::Exact("settings".into())),
            ..WindowRuleMatch::default()
        },
    );
    empty_placement.config.placement = Some(PlacementRuleSection::default());

    let rules = vec![settings_default, empty_placement];
    let (winner, _) = resolve_placement(&rules, input).expect("settings default still wins");
    assert_eq!(winner.filename, "kylver-settings.toml");
}
