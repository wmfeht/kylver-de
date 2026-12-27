// SPDX-License-Identifier: MIT

use super::*;
use kylver_core::StashSuspendState;
use kylver_tokens::presets::{bundled_presets, kylver_dark, kylver_light};
use rune::render::KIND_RECT;

fn theme_with_shape(mut tokens: SemanticTokens, roundness: f32, mono_ui: bool) -> SemanticTokens {
    tokens.roundness = roundness;
    if mono_ui {
        tokens.typography.sans = "FiraCode Nerd Font".to_owned();
        tokens.typography.mono = "FiraCode Nerd Font".to_owned();
    } else {
        tokens.typography.sans = "Inter".to_owned();
    }
    tokens
}

fn find_outer_rect(
    instances: &[rune::render::Instance],
    (w, h): (u32, u32),
) -> Option<&rune::render::Instance> {
    instances.iter().find(|inst| {
        inst.params[1] == KIND_RECT
            && (inst.rect[2] - w as f32).abs() < 1.0
            && (inst.rect[3] - h as f32).abs() < 1.0
    })
}

fn has_border_width(instances: &[rune::render::Instance], width: f32) -> bool {
    instances.iter().any(|inst| {
        inst.params[1] == KIND_RECT && (inst.params[0] - width).abs() < 0.25 && inst.border[3] > 0.5
    })
}

#[test]
fn opaque_caption_and_text_meet_wcag_aa_across_dark_light_and_all_presets() {
    for preset in bundled_presets() {
        let look = KylverLook::from_tokens(&preset);
        for (selected, hovered) in [(false, false), (false, true), (true, false)] {
            let (bg, border_w, border_color) = caption_surface_and_border(&look, selected, hovered);
            assert!(
                (bg.a - 1.0).abs() < 1e-4,
                "preset `{}` caption bg must be opaque (a={})",
                preset.name,
                bg.a
            );
            let (title_fg, subtitle_fg, focused_fg) = caption_text_colors(&look, bg);
            let title_cr = contrast_ratio(title_fg, bg);
            let sub_cr = contrast_ratio(subtitle_fg, bg);
            let foc_cr = contrast_ratio(focused_fg, bg);
            assert!(
                title_cr >= CAPTION_TITLE_TARGET_CONTRAST,
                "preset `{}` selected={selected} hovered={hovered} title contrast {title_cr:.2} < {CAPTION_TITLE_TARGET_CONTRAST}",
                preset.name
            );
            assert!(
                sub_cr >= CAPTION_AA_TARGET_CONTRAST,
                "preset `{}` selected={selected} hovered={hovered} subtitle contrast {sub_cr:.2} < {CAPTION_AA_TARGET_CONTRAST}",
                preset.name
            );
            assert!(
                foc_cr >= CAPTION_AA_TARGET_CONTRAST,
                "preset `{}` selected={selected} hovered={hovered} focused contrast {foc_cr:.2} < {CAPTION_AA_TARGET_CONTRAST}",
                preset.name
            );
            if selected {
                assert!((border_w - 2.0).abs() < 1e-3);
                let border_cr = contrast_ratio(border_color, bg);
                assert!(
                    border_cr >= MIN_CAPTION_NON_TEXT_CONTRAST,
                    "preset `{}` focused border contrast {border_cr:.2} < 3.0",
                    preset.name
                );
            }
        }
        let (privacy_bg, lock_fg) = protected_preview_surface_and_icon(&look);
        assert!((privacy_bg.a - 1.0).abs() < 1e-4);
        let lock_cr = contrast_ratio(lock_fg, privacy_bg);
        assert!(
            lock_cr >= MIN_CAPTION_NON_TEXT_CONTRAST,
            "preset `{}` lock icon contrast {lock_cr:.2} < 3.0",
            preset.name
        );
    }
}

#[test]
fn protected_preview_frame_and_caption_stay_opaque_and_redact_sensitive_titles() {
    for tokens in [kylver_dark(), kylver_light()] {
        let mut engine = SsdEngine::new(&tokens, 1);
        let look = KylverLook::from_tokens(&tokens);
        let (privacy_bg, _) = protected_preview_surface_and_icon(&look);

        let public_frame = OverviewCardFrameSpec {
            cell_size: 260,
            selected: false,
            hovered: false,
            stashed: false,
            protected: false,
            suspend_state: StashSuspendState::Active,
        };
        let protected_frame = OverviewCardFrameSpec {
            protected: true,
            ..public_frame
        };
        let c_public = engine.compile_overview_card_frame(&public_frame, ThemeRef::new(&tokens, 1));
        let c_protected =
            engine.compile_overview_card_frame(&protected_frame, ThemeRef::new(&tokens, 1));
        assert_ne!(c_public.cache_key, c_protected.cache_key);
        assert!(
            c_protected.instances.len() > c_public.instances.len(),
            "protected frame must emit centered lock icon instance"
        );
        let frame_rect = find_outer_rect(
            &c_protected.instances,
            (c_protected.width, c_protected.height),
        )
        .expect("protected card frame outer rect");
        assert!(
            (frame_rect.fill[3] - 1.0).abs() < 1e-3,
            "protected preview surface must be fully opaque, got alpha {}",
            frame_rect.fill[3]
        );
        let expected_fill = privacy_bg.premul_srgb(1.0);
        assert!(
            (frame_rect.fill[0] - expected_fill[0]).abs() < 0.02
                && (frame_rect.fill[1] - expected_fill[1]).abs() < 0.02
                && (frame_rect.fill[2] - expected_fill[2]).abs() < 0.02
        );

        let label_a = engine.compile_window_label(
            &WindowLabelSpec {
                window_id: WindowId(50),
                title: "Secret bank routing number 123456789".to_owned(),
                app_id: "discord".to_owned(),
                protected: true,
                max_width: 260,
                ..WindowLabelSpec::default()
            },
            &tokens,
            1,
        );
        let label_b = engine.compile_window_label(
            &WindowLabelSpec {
                window_id: WindowId(51),
                title: "Completely different private DM message".to_owned(),
                app_id: "discord".to_owned(),
                protected: true,
                max_width: 260,
                ..WindowLabelSpec::default()
            },
            &tokens,
            1,
        );
        assert_eq!(label_a.cache_key, label_b.cache_key);
        assert_eq!(label_a.instances.len(), label_b.instances.len());
    }
}

#[test]
fn similar_terminal_titles_and_independent_focus_indicator_are_distinguishable() {
    for tokens in [kylver_dark(), kylver_light()] {
        let mut engine = SsdEngine::new(&tokens, 1);
        let dir_de = WindowLabelSpec {
            window_id: WindowId(1),
            title: "~/kylver-de".to_owned(),
            app_id: "foot".to_owned(),
            max_width: 260,
            selected: false,
            ..WindowLabelSpec::default()
        };
        let dir_shell = WindowLabelSpec {
            window_id: WindowId(2),
            title: "~/kylver-shell".to_owned(),
            ..dir_de.clone()
        };
        let dir_de_focused = WindowLabelSpec {
            selected: true,
            ..dir_de.clone()
        };

        let c_de = engine.compile_window_label(&dir_de, &tokens, 1);
        let c_shell = engine.compile_window_label(&dir_shell, &tokens, 1);
        let c_focused = engine.compile_window_label(&dir_de_focused, &tokens, 1);

        assert_ne!(c_de.cache_key, c_shell.cache_key);
        assert_ne!(c_de.cache_key, c_focused.cache_key);
        assert!(
            c_focused.instances.len() > c_de.instances.len(),
            "focused caption must add explicit check + Focused indicator instances"
        );
        assert!(has_border_width(&c_focused.instances, 2.0));
        let outer = find_outer_rect(&c_focused.instances, (c_focused.width, c_focused.height))
            .expect("focused caption outer rect");
        assert!((outer.fill[3] - 1.0).abs() < 1e-3);
        assert_clipped(
            &c_focused.instances,
            (c_focused.width, c_focused.height),
            "focused terminal caption",
        );
    }
}

#[test]
fn section_headers_format_active_badge_and_stash_counts_cleanly() {
    assert_eq!(format_section_header_label("WORKSPACE 1"), "Workspace 1");
    assert_eq!(
        format_section_header_label("WORKSPACE 2 · DP-1"),
        "Workspace 2 · DP-1"
    );
    assert_eq!(format_section_header_label("STASH"), "Stash");
    assert_eq!(format_section_badge_label("ACTIVE"), "Active");
    assert_eq!(format_section_badge_label("1 window"), "1 window");
    assert_eq!(format_section_badge_label("2 windows"), "2 windows");

    for tokens in [kylver_dark(), kylver_light()] {
        let mut engine = SsdEngine::new(&tokens, 1);
        let active = OverviewSectionHeaderSpec {
            label: "WORKSPACE 2".to_owned(),
            badge: Some("ACTIVE".to_owned()),
            width: 800,
            accent: true,
            is_empty_placeholder: false,
        };
        let stash_one = OverviewSectionHeaderSpec {
            label: "STASH".to_owned(),
            badge: Some("1 window".to_owned()),
            width: 800,
            accent: false,
            is_empty_placeholder: false,
        };
        let stash_two = OverviewSectionHeaderSpec {
            badge: Some("2 windows".to_owned()),
            ..stash_one.clone()
        };
        let c_active = engine.compile_overview_section(
            OverviewSectionSpec::Header(&active),
            ThemeRef::new(&tokens, 1),
        );
        let c_one = engine.compile_overview_section(
            OverviewSectionSpec::Header(&stash_one),
            ThemeRef::new(&tokens, 1),
        );
        let c_two = engine.compile_overview_section(
            OverviewSectionSpec::Header(&stash_two),
            ThemeRef::new(&tokens, 1),
        );
        assert_ne!(c_one.cache_key, c_two.cache_key);
        assert_ne!(c_active.cache_key, c_one.cache_key);
        assert!(engine.glyph_atlas().rasterized() > 0);
    }
}

#[test]
fn square_mode_uses_zero_corner_radius_and_rounded_mode_uses_positive_radius() {
    for base in [kylver_dark(), kylver_light()] {
        let square = theme_with_shape(base.clone(), 0.0, true);
        let rounded = theme_with_shape(base, 1.0, false);

        for (tokens, expect_square) in [(&square, true), (&rounded, false)] {
            let mut engine = SsdEngine::new(tokens, 1);
            let label = engine.compile_window_label(
                &WindowLabelSpec {
                    window_id: WindowId(77),
                    title: "~/kylver-de".to_owned(),
                    app_id: "foot".to_owned(),
                    max_width: 260,
                    selected: true,
                    ..WindowLabelSpec::default()
                },
                tokens,
                1,
            );
            let label_outer =
                find_outer_rect(&label.instances, (label.width, label.height)).expect("label rect");
            if expect_square {
                assert!(
                    label_outer.radii.iter().all(|&r| r.abs() < 1e-4),
                    "square caption must have r=0, got {:?}",
                    label_outer.radii
                );
            } else {
                assert!(
                    label_outer.radii.iter().all(|&r| r > 4.0),
                    "rounded caption must have positive radii, got {:?}",
                    label_outer.radii
                );
            }

            let frame = engine.compile_overview_card_frame(
                &OverviewCardFrameSpec {
                    cell_size: 260,
                    selected: true,
                    protected: true,
                    ..OverviewCardFrameSpec::default()
                },
                ThemeRef::new(tokens, 1),
            );
            let frame_outer =
                find_outer_rect(&frame.instances, (frame.width, frame.height)).expect("frame rect");
            if expect_square {
                assert!(frame_outer.radii.iter().all(|&r| r.abs() < 1e-4));
            } else {
                assert!(frame_outer.radii.iter().all(|&r| r > 4.0));
            }
        }
    }
}

fn has_badge_pill(instances: &[rune::render::Instance]) -> bool {
    instances.iter().any(|inst| {
        inst.params[1] == KIND_RECT
            && (inst.rect[3] - 20.0).abs() < 0.5
            && (inst.params[0] - 1.0).abs() < 0.25
            && inst.border[3] > 0.2
    })
}

fn color_eq(a: [f32; 4], b: [f32; 4]) -> bool {
    (a[0] - b[0]).abs() < 1e-2 && (a[1] - b[1]).abs() < 1e-2 && (a[2] - b[2]).abs() < 1e-2
}

#[test]
fn non_accent_origin_badge_stays_a_pill_and_active_title_uses_text_strong() {
    let tokens = kylver_dark();
    let look = KylverLook::from_tokens(&tokens);
    let mut engine = SsdEngine::new(&tokens, 1);

    let origin = OverviewSectionHeaderSpec {
        label: "WORKSPACE 1".to_owned(),
        badge: Some("ORIGIN".to_owned()),
        width: 800,
        accent: false,
        is_empty_placeholder: false,
    };
    let stash = OverviewSectionHeaderSpec {
        label: "STASH".to_owned(),
        badge: Some("2 windows".to_owned()),
        width: 800,
        accent: false,
        is_empty_placeholder: false,
    };
    let active = OverviewSectionHeaderSpec {
        label: "WORKSPACE 2".to_owned(),
        badge: Some("ACTIVE".to_owned()),
        width: 800,
        accent: true,
        is_empty_placeholder: false,
    };

    let c_origin = engine.compile_overview_section(
        OverviewSectionSpec::Header(&origin),
        ThemeRef::new(&tokens, 1),
    );
    let c_stash = engine.compile_overview_section(
        OverviewSectionSpec::Header(&stash),
        ThemeRef::new(&tokens, 1),
    );
    let c_active = engine.compile_overview_section(
        OverviewSectionSpec::Header(&active),
        ThemeRef::new(&tokens, 1),
    );

    assert!(
        has_badge_pill(&c_origin.instances),
        "non-accent ORIGIN badge must render as a bordered 20 px pill"
    );
    assert!(
        !has_badge_pill(&c_stash.instances),
        "stash count badge must render as plain unboxed text"
    );
    assert!(
        has_badge_pill(&c_active.instances),
        "active badge must render as a bordered 20 px pill"
    );

    let strong_rgba = look.text_strong.premul_srgb(1.0);
    let accent_rgba = look.text_accent.premul_srgb(1.0);
    let active_heading_uses_strong = c_active.instances.iter().any(|inst| {
        inst.params[1] != KIND_RECT && inst.rect[0] < 10.0 && color_eq(inst.fill, strong_rgba)
    });
    let active_heading_uses_accent = c_active.instances.iter().any(|inst| {
        inst.params[1] != KIND_RECT && inst.rect[0] < 10.0 && color_eq(inst.fill, accent_rgba)
    });
    assert!(
        active_heading_uses_strong,
        "active section heading must use look.text_strong"
    );
    assert!(
        !active_heading_uses_accent,
        "active section heading must reserve accent strictly for the Active pill badge"
    );
}

#[test]
fn caption_width_quantization_aligns_with_272px_card_and_lock_icon_matches_mockup() {
    assert_eq!(MIN_LABEL_WIDTH % LABEL_WIDTH_BUCKET_PX, 0);
    assert_eq!(quantize_label_width(272), 272);
    assert_eq!(quantize_label_width(256), 256);

    let tokens = kylver_dark();
    let mut engine = SsdEngine::new(&tokens, 1);
    let protected = engine.compile_overview_card_frame(
        &OverviewCardFrameSpec {
            cell_size: 272,
            protected: true,
            ..OverviewCardFrameSpec::default()
        },
        ThemeRef::new(&tokens, 1),
    );
    let public = engine.compile_overview_card_frame(
        &OverviewCardFrameSpec {
            cell_size: 272,
            protected: false,
            ..OverviewCardFrameSpec::default()
        },
        ThemeRef::new(&tokens, 1),
    );
    let lock_inst = protected
        .instances
        .iter()
        .find(|inst| inst.params[1] != KIND_RECT)
        .expect("protected card must emit a lock icon glyph/image instance");
    assert!(protected.instances.len() > public.instances.len());
    assert!(
        (26.0..=32.0).contains(&lock_inst.rect[2]) && (26.0..=32.0).contains(&lock_inst.rect[3]),
        "272 px card lock icon should sit around 28-30 px, got {}x{}",
        lock_inst.rect[2],
        lock_inst.rect[3]
    );
}
