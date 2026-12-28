// SPDX-License-Identifier: MIT

use super::*;
use kylver_settings::ExtensionHealth;

fn system_page_view(state: &SettingsState, _cx: &mut rune::Cx<SettingsState>) -> rune::El {
    rune::col()
        .w_full()
        .h_full()
        .children(pages::system::build(state))
}

#[test]
fn system_diagnostics_disclosures_collapse_by_default_and_expand_on_search() {
    let (_host, mut state_rt) = open_page(SettingsPage::System);
    let state =
        state_rt.inspect_state(|s| SettingsState::new(Arc::clone(&s.host), SettingsPage::System));
    let mut rt = CpuPanelRuntime::new(
        kylver_settings::APP_ID,
        state,
        system_page_view,
        (SETTINGS_WIDTH, SETTINGS_HEIGHT),
        1.0,
    )
    .expect("create system page runtime");
    step_expect_frame(&mut rt, "system merged initial");

    assert_keys(
        &rt,
        &[
            "settings-row-system-preferred-editor",
            "settings-row-system-preferred-terminal",
            "about-reload-all",
            "about-reset-defaults",
            "settings-disclosure-system-config-paths",
            "settings-disclosure-system-advanced-env",
        ],
        true,
    );
    assert_keys(
        &rt,
        &[
            "settings-row-about-path-hdr",
            "settings-row-system-compositor-ipc",
        ],
        false,
    );

    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("hdr.toml");
        true
    });
    step_expect_frame(&mut rt, "system search hdr.toml");
    assert!(has_element_key(&rt, "settings-row-about-path-hdr"));

    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("ipc");
        true
    });
    step_expect_frame(&mut rt, "system search ipc");
    assert!(has_element_key(&rt, "settings-row-system-compositor-ipc"));
}

#[test]
fn system_extension_error_links_cover_zero_one_many_and_offline_shell() {
    verify_zero_extension_errors();
    verify_single_extension_error_link();
    verify_multiple_extension_error_links();
    verify_offline_shell_with_error_stays_distinct();
}

fn verify_zero_extension_errors() {
    let (_host, mut rt) = open_page(SettingsPage::System);
    let _ = rt.update_state(|s, _| {
        for ext in &mut s.extensions {
            if matches!(ext.health, ExtensionHealth::Error(_)) {
                ext.health = ExtensionHealth::Active;
            }
        }
        true
    });
    step_expect_frame(&mut rt, "system zero errors");
    assert_rendered_text(&rt, "0 errors");
    assert!(!has_element_key(&rt, "about-extension-errors-link"));

    let _ = rt.update_state(|s, _| {
        assert!(s.open_extension_errors().is_none());
        s.navigate_to(SettingsPage::Extensions);
        s.search_query.replace_text("error");
        true
    });
    step_expect_frame(&mut rt, "extensions zero errors search");
    assert_keys(
        &rt,
        &[
            "extensions-row-kylver.clock",
            "extensions-row-kylver.broken",
        ],
        false,
    );
}

fn verify_single_extension_error_link() {
    let (_host, mut rt) = open_page(SettingsPage::System);
    step_expect_frame(&mut rt, "system one error");
    assert_rendered_text(&rt, "1 error");
    assert!(has_element_key(&rt, "about-extension-errors-link"));

    click_control(&mut rt, "about-extension-errors-link", "open 1 error");
    assert_error_filter_state(&mut rt, "kylver.broken");
    step_expect_frame(&mut rt, "extensions filtered from 1 error link");
    assert_keys(
        &rt,
        &[
            "extensions-row-kylver.broken",
            "extensions-traceback-box-kylver.broken",
        ],
        true,
    );
}

fn verify_multiple_extension_error_links() {
    let (_host, mut rt) = open_page(SettingsPage::System);
    let _ = rt.update_state(|s, _| {
        if let Some(ext) = s.extensions.iter_mut().find(|e| e.id == "kylver.perf") {
            ext.health = ExtensionHealth::Error("attempt to index nil value".to_owned());
        }
        true
    });
    step_expect_frame(&mut rt, "system multiple errors");
    assert_rendered_text(&rt, "2 errors");

    click_control(&mut rt, "about-extension-errors-link", "open 2 errors");
    assert_error_filter_state(&mut rt, "kylver.perf");
    step_expect_frame(&mut rt, "extensions filtered from 2 errors link");
    assert_keys(
        &rt,
        &[
            "extensions-row-kylver.perf",
            "extensions-row-kylver.broken",
            "extensions-traceback-box-kylver.perf",
        ],
        true,
    );
    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in(
            "settings-page-scroll",
            "extensions-traceback-toggle-kylver.broken",
        );
        true
    });
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    step_expect_frame(&mut rt, "scroll second traceback toggle into view");
    click_control(
        &mut rt,
        "extensions-traceback-toggle-kylver.broken",
        "expand second failing traceback",
    );
    assert!(has_element_key(
        &rt,
        "extensions-traceback-box-kylver.broken"
    ));
}

fn verify_offline_shell_with_error_stays_distinct() {
    let (_host, mut rt) = open_page(SettingsPage::System);
    let _ = rt.update_state(|s, _| {
        for ext in &mut s.extensions {
            if ext.health == ExtensionHealth::Active {
                ext.health = ExtensionHealth::Configured;
            }
        }
        true
    });
    step_expect_frame(&mut rt, "system offline with error");
    assert_rendered_text(&rt, "Shell unavailable");
    assert_rendered_text(&rt, "Shell: Unavailable");
    assert_rendered_text(&rt, "1 error");
    let texts = rendered_texts(&rt);
    assert!(texts.iter().any(|t| t.ends_with(" configured")));
    assert!(!texts.iter().any(|t| t.ends_with(" active")));
}

fn assert_error_filter_state(rt: &mut Panel, expected_ext: &str) {
    rt.inspect_state(|s| {
        assert_eq!(s.page, SettingsPage::Extensions);
        assert!(s.search_query.text.is_empty());
        assert_eq!(s.selected_extension_id.as_deref(), Some(expected_ext));
        assert!(s.expanded_tracebacks.contains(expected_ext));
    });
}

fn has_element_key(rt: &Panel, key: &str) -> bool {
    rt.runtime()
        .elements()
        .iter()
        .any(|el| !el.exiting && el.key.as_deref() == Some(key))
}

fn assert_keys(rt: &Panel, keys: &[&str], expected: bool) {
    for &key in keys {
        assert_eq!(
            has_element_key(rt, key),
            expected,
            "element key `{key}` expected present={expected}"
        );
    }
}

fn rendered_texts(rt: &Panel) -> Vec<String> {
    rt.runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .filter_map(|el| el.text)
        .collect()
}

fn assert_rendered_text(rt: &Panel, expected: &str) {
    let texts = rendered_texts(rt);
    assert!(
        texts.iter().any(|text| text == expected),
        "expected rendered text `{expected}`, got: {texts:?}"
    );
}

const EXPECTED_FALLBACK_HELP: &str = "Leave blank to use $VISUAL, then $EDITOR, then xdg-open.";
const LONG_EDITOR_CMD: &str =
    "/usr/local/bin/my-custom-editor --wait --reuse-window --profile=wayland-dev-environment";

fn element_rect(rt: &Panel, key: &str, ctx: &str) -> [f32; 4] {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("{ctx}: missing element `{key}`"))
        .rect
}

fn assert_contained_x(inner: [f32; 4], outer: [f32; 4], ctx: &str) {
    let eps = 1.5;
    assert!(
        inner[0] >= outer[0] - eps && inner[0] + inner[2] <= outer[0] + outer[2] + eps,
        "{ctx}: inner {inner:?} overflows outer {outer:?} horizontally"
    );
}

fn assert_no_rect_overlap(a: [f32; 4], b: [f32; 4], ctx: &str) {
    let eps = 1.0;
    let sep = a[0] + a[2] <= b[0] + eps
        || b[0] + b[2] <= a[0] + eps
        || a[1] + a[3] <= b[1] + eps
        || b[1] + b[3] <= a[1] + eps;
    assert!(sep, "{ctx}: rects overlap: {a:?} vs {b:?}");
}

fn assert_below_rect(lower: [f32; 4], upper: [f32; 4], ctx: &str) {
    assert!(
        lower[1] >= upper[1] + upper[3] - 1.5,
        "{ctx}: expected {lower:?} below {upper:?}"
    );
}

fn assert_editor_row_layout(rt: &mut Panel, ctx: &str, expect_wide: bool, has_override: bool) {
    let row = element_rect(rt, "settings-row-system-preferred-editor", ctx);
    let title = element_rect(rt, "settings-row-title-system-preferred-editor", ctx);
    let detected = element_rect(rt, "system-preferred-editor-detected", ctx);
    let frame = element_rect(rt, "settings-text-system-preferred-editor-frame", ctx);
    let apply = element_rect(rt, "settings-text-system-preferred-editor-apply", ctx);
    let help = element_rect(rt, "system-preferred-editor-help", ctx);

    for (name, rect) in [
        ("title", title),
        ("detected", detected),
        ("frame", frame),
        ("apply", apply),
        ("help", help),
    ] {
        assert_contained_x(rect, row, &format!("{ctx} {name}"));
    }
    assert_no_rect_overlap(title, detected, &format!("{ctx} title vs detected"));
    assert_below_rect(frame, title, &format!("{ctx} frame below title"));
    assert_below_rect(frame, detected, &format!("{ctx} frame below detected"));
    assert_below_rect(help, frame, &format!("{ctx} help below frame"));
    assert_no_rect_overlap(frame, apply, &format!("{ctx} frame vs apply"));
    assert_no_rect_overlap(help, frame, &format!("{ctx} help vs frame"));
    assert_no_rect_overlap(help, apply, &format!("{ctx} help vs apply"));

    let clear = has_override.then(|| {
        let rect = element_rect(rt, "system-preferred-editor-clear", ctx);
        assert_contained_x(rect, row, &format!("{ctx} clear"));
        assert_no_rect_overlap(apply, rect, &format!("{ctx} apply vs clear"));
        rect
    });
    if expect_wide {
        assert_wide_editor_alignment(&[title, detected, frame, apply, help], clear, ctx);
    } else if let Some(clear_rect) = clear {
        assert_below_rect(help, clear_rect, &format!("{ctx} help below clear"));
    }
}

fn assert_wide_editor_alignment(rects: &[[f32; 4]; 5], clear: Option<[f32; 4]>, ctx: &str) {
    let [title, detected, frame, apply, help] = *rects;
    assert!(
        frame[2] > 600.0,
        "{ctx}: expected expanded editor field > 600px, got {}",
        frame[2]
    );
    assert!(
        (title[0] - frame[0]).abs() <= 1.5,
        "{ctx}: title left {} and frame left {} misaligned",
        title[0],
        frame[0]
    );
    assert!(
        (help[0] - frame[0]).abs() <= 1.5,
        "{ctx}: help left {} and frame left {} misaligned",
        help[0],
        frame[0]
    );
    let frame_cy = frame[1] + frame[3] * 0.5;
    let apply_cy = apply[1] + apply[3] * 0.5;
    assert!(
        (frame_cy - apply_cy).abs() <= 1.5,
        "{ctx}: frame center {frame_cy} and apply center {apply_cy} misaligned"
    );
    let right_edge = clear.map_or(apply[0] + apply[2], |c| {
        let clear_cy = c[1] + c[3] * 0.5;
        assert!(
            (frame_cy - clear_cy).abs() <= 1.5,
            "{ctx}: frame center {frame_cy} and clear center {clear_cy} misaligned"
        );
        c[0] + c[2]
    });
    assert!(
        ((detected[0] + detected[2]) - right_edge).abs() <= 2.0,
        "{ctx}: detected right {} misaligned with control right {right_edge}",
        detected[0] + detected[2]
    );
}

fn settle_frame(rt: &mut Panel, ctx: &str) {
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    step_expect_frame(rt, ctx);
}

#[test]
fn issue_630_preferred_editor_empty_long_scaled_and_responsive() {
    for (vp_label, size, expect_wide) in [
        ("1440x900", (1440.0, 900.0), true),
        ("879x640", (879.0, 640.0), false),
        ("760x640", (760.0, 640.0), false),
        ("620x560", (620.0, 560.0), false),
    ] {
        let (_host, mut rt) = open_page_at_size(SettingsPage::System, size);
        let ctx = format!("{vp_label}/empty");
        step_expect_frame(&mut rt, &ctx);
        assert_rendered_text(&rt, "Detected: nvim (foot)");
        assert_rendered_text(&rt, EXPECTED_FALLBACK_HELP);
        let texts = rendered_texts(&rt);
        assert!(
            !texts.iter().any(|t| t.contains("Auto ($VISUAL")),
            "{ctx}: old clipped placeholder must not render"
        );
        assert!(!has_element_key(&rt, "system-preferred-editor-clear"));
        assert_editor_row_layout(&mut rt, &ctx, expect_wide, false);

        let _ = rt.update_state(|s, _| {
            s.set_preferred_editor(Some(LONG_EDITOR_CMD.to_owned()));
            true
        });
        let long_ctx = format!("{vp_label}/long-cmd");
        settle_frame(&mut rt, &long_ctx);
        assert_rendered_text(&rt, &format!("Detected: {LONG_EDITOR_CMD}"));
        assert_rendered_text(&rt, EXPECTED_FALLBACK_HELP);
        assert!(has_element_key(&rt, "system-preferred-editor-clear"));
        assert!(has_element_key(
            &rt,
            "settings-override-dot-system-preferred-editor"
        ));
        assert_editor_row_layout(&mut rt, &long_ctx, expect_wide, true);

        let _ = rt.update_state(|_, tx| {
            tx.scroll_into_view_in("settings-page-scroll", "system-preferred-editor-clear");
            true
        });
        settle_frame(&mut rt, &format!("{long_ctx} scroll clear into view"));
        click_control(&mut rt, "system-preferred-editor-clear", &long_ctx);
        assert!(rt.inspect_state(|s| s.shell_config.general.editor.is_none()));
        assert_rendered_text(&rt, "Detected: nvim (foot)");
        assert!(!has_element_key(&rt, "system-preferred-editor-clear"));
    }

    for (vp_label, size) in [("760x640", (760.0, 640.0)), ("620x560", (620.0, 560.0))] {
        let (_host, mut rt) = open_page_at_size(SettingsPage::System, size);
        let _ = rt.update_state(|s, _| {
            s.set_base_font_size(18.0);
            true
        });
        let ctx = format!("{vp_label}/font-18");
        settle_frame(&mut rt, &ctx);
        assert_rendered_text(&rt, EXPECTED_FALLBACK_HELP);
        assert_rendered_text(&rt, "Detected: nvim (foot)");
        assert_editor_row_layout(&mut rt, &ctx, false, false);
        let scaled_h = element_rect(&rt, "settings-text-system-preferred-editor-frame", &ctx)[3];
        assert!(
            scaled_h >= 32.0,
            "{ctx}: scaled editor field must remain tall enough without clipping: {scaled_h}"
        );
    }
}

#[test]
fn issue_630_preferred_editor_radii_and_contrast_across_presets() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::System, (1440.0, 900.0));
    for (label, roundness, expected_r, sans, mono) in [
        ("rounded-inter", 1.0_f32, 8.0_f32, "Inter", "Inter"),
        (
            "square-firacode",
            0.0_f32,
            0.0_f32,
            "FiraCode Nerd Font",
            "FiraCode Nerd Font",
        ),
        (
            "sixty-percent",
            0.6_f32,
            4.8_f32,
            "Inter",
            "FiraCode Nerd Font",
        ),
    ] {
        let _ = rt.update_state(|s, tx| {
            s.patch_theme_tx(
                ThemeOverride {
                    roundness: Some(roundness),
                    typography: Some(kylver_tokens::TypeOverride {
                        sans: Some(sans.to_owned()),
                        mono: Some(mono.to_owned()),
                        ..kylver_tokens::TypeOverride::default()
                    }),
                    ..ThemeOverride::default()
                },
                tx,
            );
            true
        });
        step_expect_frame(&mut rt, label);
        let actual_r = rt.inspect_state(|s| s.look.round(8.0));
        assert!(
            (actual_r - expected_r).abs() <= 0.01,
            "{label}: expected look.round(8.0) == {expected_r}, got {actual_r}"
        );
        assert_editor_row_layout(&mut rt, label, true, false);
    }

    for preset in kylver_tokens::bundled_presets() {
        let look = kylver_kit::KylverLook::from_tokens_with_focus(&preset, true);
        let backdrop = kylver_settings::controls::card_surface(&look);
        let base_bg = look.transparency.opaque(look.kit.c.bg_base);
        let surface = composite_over(backdrop, base_bg);
        for preferred in [look.kit.c.text_muted, look.kit.c.text_strong] {
            let ink = kylver_settings::controls::readable_body_ink(
                &look,
                backdrop,
                rune::Color::TRANSPARENT,
                preferred,
            );
            let ratio = contrast_ratio(composite_over(ink, surface), surface);
            assert!(
                ratio >= 4.5,
                "{}: editor help/detected contrast {ratio:.2} < 4.5",
                preset.name
            );
        }
    }
}

#[test]
fn issue_734_preferred_terminal_override_clear_search_and_responsive_layout() {
    const TERMINAL_HELP: &str = "Leave blank to use $TERMINAL, then installed terminals on $PATH.";
    const LONG_TERM_CMD: &str = "ghostty --gtk-single-instance=false --window-decoration=auto";

    for (vp_label, size) in [("1440x900", (1440.0, 900.0)), ("620x560", (620.0, 560.0))] {
        let (_host, mut rt) = open_page_at_size(SettingsPage::System, size);
        let ctx = format!("{vp_label}/terminal-empty");
        step_expect_frame(&mut rt, &ctx);
        assert_rendered_text(&rt, "Detected: foot");
        assert_rendered_text(&rt, TERMINAL_HELP);
        assert!(!has_element_key(&rt, "system-preferred-terminal-clear"));

        let _ = rt.update_state(|s, _| {
            s.set_preferred_terminal(Some(LONG_TERM_CMD.to_owned()));
            true
        });
        let custom_ctx = format!("{vp_label}/terminal-custom");
        settle_frame(&mut rt, &custom_ctx);
        assert_rendered_text(&rt, &format!("Detected: {LONG_TERM_CMD}"));
        assert!(has_element_key(&rt, "system-preferred-terminal-clear"));
        assert!(has_element_key(
            &rt,
            "settings-override-dot-system-preferred-terminal"
        ));

        let row = element_rect(&rt, "settings-row-system-preferred-terminal", &custom_ctx);
        let frame = element_rect(
            &rt,
            "settings-text-system-preferred-terminal-frame",
            &custom_ctx,
        );
        assert!(
            frame[0] >= row[0] - 0.5 && frame[0] + frame[2] <= row[0] + row[2] + 0.5,
            "{custom_ctx}: terminal input must stay inside row bounds"
        );

        let _ = rt.update_state(|_, tx| {
            tx.scroll_into_view_in("settings-page-scroll", "system-preferred-terminal-clear");
            true
        });
        settle_frame(&mut rt, &format!("{custom_ctx} scroll clear into view"));
        click_control(&mut rt, "system-preferred-terminal-clear", &custom_ctx);
        assert!(rt.inspect_state(|s| s.shell_config.general.terminal.is_none()));
        assert_rendered_text(&rt, "Detected: foot");
        assert!(!has_element_key(&rt, "system-preferred-terminal-clear"));
    }

    assert_terminal_search_matches();
}

fn assert_terminal_search_matches() {
    let (_host, mut state_rt) = open_page(SettingsPage::System);
    let state =
        state_rt.inspect_state(|s| SettingsState::new(Arc::clone(&s.host), SettingsPage::System));
    assert!(pages::system::matches_search(&state, "terminal"));
    let results = kylver_settings::search_results::collect_search_results(
        &state,
        &kylver_settings::search::SearchQuery::parse("terminal"),
    );
    let hit = results
        .iter()
        .find(|item| item.id == "system-preferred-terminal")
        .expect("global search must surface direct Preferred terminal hit");
    assert!(!hit.is_fallback);
    assert_eq!(hit.page, SettingsPage::System);
    assert_eq!(hit.focus_key, "settings-text-system-preferred-terminal");
    let mut rt = CpuPanelRuntime::new(
        kylver_settings::APP_ID,
        state,
        system_page_view,
        (SETTINGS_WIDTH, SETTINGS_HEIGHT),
        1.0,
    )
    .expect("create system page runtime for terminal search");
    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("terminal".to_owned());
        true
    });
    step_expect_frame(&mut rt, "search preferred terminal");
    assert!(has_element_key(
        &rt,
        "settings-row-system-preferred-terminal"
    ));
}

fn composite_over(fg: rune::Color, bg: rune::Color) -> rune::Color {
    let a = fg.a.clamp(0.0, 1.0);
    let blend = |f: f32, b: f32| {
        let out = rune::color::srgb_encode(f.clamp(0.0, 1.0)) * a
            + rune::color::srgb_encode(b.clamp(0.0, 1.0)) * (1.0 - a);
        rune::color::srgb_decode(out)
    };
    rune::Color {
        r: blend(fg.r, bg.r),
        g: blend(fg.g, bg.g),
        b: blend(fg.b, bg.b),
        a: 1.0,
    }
}

fn contrast_ratio(a: rune::Color, b: rune::Color) -> f32 {
    let lum = |c: rune::Color| {
        0.2126 * c.r.clamp(0.0, 1.0) + 0.7152 * c.g.clamp(0.0, 1.0) + 0.0722 * c.b.clamp(0.0, 1.0)
    };
    let (hi, lo) = {
        let la = lum(a);
        let lb = lum(b);
        if la >= lb { (la, lb) } else { (lb, la) }
    };
    (hi + 0.05) / (lo + 0.05)
}
