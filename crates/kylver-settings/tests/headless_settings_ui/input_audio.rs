// SPDX-License-Identifier: MIT

use super::*;
use kylver_tokens::AccelProfile;

#[test]
fn input_page_xkb_layouts_pointer_profile_touchpad_dwt_and_cursor_size() {
    let (host, mut rt) = open_page(SettingsPage::Input);
    let _ = step_expect_frame(&mut rt, "input initial");

    // 1. Add XKB layout `fr` to default `us,de` -> `us,de,fr`.
    let _ = rt.update_state(|state, _| {
        state.update_input_config(|cfg| {
            cfg.keyboard.layout = "us,de,fr".to_owned();
            cfg.keyboard.variant = ",,".to_owned();
        });
        true
    });
    assert_eq!(host.load_input_config().config.keyboard.layout, "us,de,fr");
    let _ = step_expect_frame(&mut rt, "input after add layout");

    // 2. Reorder XKB layouts (`us,de,fr` -> `us,fr,de`).
    let _ = rt.update_state(|state, _| {
        state.update_input_config(|cfg| {
            cfg.keyboard.layout = "us,fr,de".to_owned();
        });
        true
    });
    assert_eq!(host.load_input_config().config.keyboard.layout, "us,fr,de");
    let _ = step_expect_frame(&mut rt, "input after reorder layout");

    // 3. Remove XKB layout `de` -> `us,fr`.
    let _ = rt.update_state(|state, _| {
        state.update_input_config(|cfg| {
            cfg.keyboard.layout = "us,fr".to_owned();
            cfg.keyboard.variant = ",".to_owned();
        });
        true
    });
    assert_eq!(host.load_input_config().config.keyboard.layout, "us,fr");
    let _ = step_expect_frame(&mut rt, "input after remove layout");

    // 4. Toggle flat mouse profile, toggle touchpad DWT off -> on, and change cursor size.
    let initial_dwt = rt.inspect_state(|s| s.input_config.config.touchpad.dwt);
    let _ = rt.update_state(|state, _| {
        state.update_input_config(|cfg| {
            cfg.pointer.accel_profile = AccelProfile::Flat;
            cfg.touchpad.dwt = !initial_dwt;
            cfg.cursor.size = Some(32);
        });
        true
    });
    let persisted = host.load_input_config().config;
    assert_eq!(persisted.pointer.accel_profile, AccelProfile::Flat);
    assert_eq!(persisted.touchpad.dwt, !initial_dwt);
    assert_eq!(persisted.cursor.size, Some(32));
    let _ = step_expect_frame(&mut rt, "input after pointer/touchpad/cursor updates");

    // Toggle touchpad DWT back to verify bidirectional persistence & clean redraw.
    let _ = rt.update_state(|state, _| {
        state.update_input_config(|cfg| {
            cfg.touchpad.dwt = initial_dwt;
        });
        true
    });
    assert_eq!(host.load_input_config().config.touchpad.dwt, initial_dwt);
    let _ = step_expect_frame(&mut rt, "input after restoring touchpad dwt");
}

fn find_el_rect(rt: &Panel, key: &str) -> [f32; 4] {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing laid-out element `{key}`"))
        .rect
}

fn find_el_radius(rt: &Panel, key: &str) -> f32 {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element `{key}`"))
        .radius
}

fn live_focused_key(rt: &Panel) -> Option<String> {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

fn has_exact_text(rt: &Panel, needle: &str) -> bool {
    rt.runtime()
        .elements()
        .into_iter()
        .any(|e| !e.exiting && e.text.as_deref() == Some(needle))
}

fn has_text_matching(rt: &Panel, needle: &str) -> bool {
    rt.runtime()
        .elements()
        .into_iter()
        .any(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.contains(needle)))
}

fn assert_wide_dual_summary(rt: &Panel) {
    assert_eq!(
        (
            has_exact_text(rt, "Mozc"),
            has_exact_text(rt, "Active input method"),
            has_exact_text(rt, "German (de)"),
            has_exact_text(rt, "Underlying XKB layout"),
        ),
        (true, true, true, true),
        "expected wide dual CURRENT INPUT copy"
    );
    let im_rect = find_el_rect(rt, "input-current-im");
    let xkb_rect = find_el_rect(rt, "input-current-xkb");
    assert!(
        im_rect[0] < xkb_rect[0] && (im_rect[1] - xkb_rect[1]).abs() <= 4.0,
        "expected side-by-side CURRENT INPUT at 1440x900: im={im_rect:?}, xkb={xkb_rect:?}"
    );
    assert!(
        (im_rect[2] - xkb_rect[2]).abs() <= 1.0,
        "expected equal 50/50 CURRENT INPUT widths at 1440x900: im={im_rect:?}, xkb={xkb_rect:?}"
    );
    assert!(has_exact_text(rt, "Active layout"));
    assert!(rt.runtime().find("input-xkb-active-layout-badge").is_some());
}

fn assert_single_summary(rt: &Panel, expected_layout: &str) {
    assert!(rt.runtime().find("input-current-single").is_some());
    assert!(
        rt.runtime().find("input-current-im").is_none()
            && rt.runtime().find("input-current-xkb").is_none(),
        "single summary must hide dual IM/XKB blocks"
    );
    assert!(
        has_exact_text(rt, "Active keyboard layout") && has_exact_text(rt, expected_layout),
        "expected single summary label for `{expected_layout}`"
    );
}

fn assert_conflict_visible(rt: &Panel) {
    assert!(
        rt.runtime()
            .find("input-xkb-layout-switch-conflicts")
            .is_some()
            && rt
                .runtime()
                .find("input-layout-switch-conflict-launcher_toggle")
                .is_some(),
        "expected layout switch conflict warning row and launcher conflict link"
    );
    assert!(
        has_text_matching(rt, "Mod is Super")
            && has_exact_text(rt, "Conflicts with")
            && has_exact_text(rt, "Toggle Launcher"),
        "expected complete conflict explanation copy"
    );
}

#[test]
fn input_current_card_reconciles_im_vs_xkb_wide_compact_and_single() {
    let (_host, mut wide) = open_page_at_size(SettingsPage::Input, (1440.0, 900.0));
    let _ = wide.update_state(|s, _| {
        s.input_config.active_input_method = Some("mozc".to_owned());
        s.input_config.active_layout_index = 1;
        true
    });
    let _ = step_expect_frame(&mut wide, "input current wide with Mozc + de");
    assert_wide_dual_summary(&wide);

    let (_host_c, mut compact) = open_page_at_size(SettingsPage::Input, (760.0, 720.0));
    let _ = compact.update_state(|s, _| {
        s.input_config.active_input_method = Some("mozc".to_owned());
        s.input_config.active_layout_index = 1;
        true
    });
    let _ = step_expect_frame(&mut compact, "input current compact stacked");
    let im_c = find_el_rect(&compact, "input-current-im");
    let xkb_c = find_el_rect(&compact, "input-current-xkb");
    assert!(
        im_c[1] + im_c[3] <= xkb_c[1] + 2.0,
        "expected stacked CURRENT INPUT below 880px: im={im_c:?}, xkb={xkb_c:?}"
    );

    for raw_im in [None, Some("keyboard-de")] {
        let _ = wide.update_state(|s, _| {
            s.input_config.active_input_method = raw_im.map(ToOwned::to_owned);
            true
        });
        let _ = step_expect_frame(&mut wide, "input current single summary");
        assert_single_summary(&wide, "German (de)");
    }

    let _ = wide.update_state(|s, _| {
        s.input_config.active_layout_index = 0;
        true
    });
    let _ = step_expect_frame(&mut wide, "input current single summary for us");
    assert_single_summary(&wide, "English (US)");
    assert!(!has_text_matching(&wide, "(us)"));
}

#[test]
fn input_conflict_explanation_persists_across_layout_reorder() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Input, (1440.0, 900.0));
    let _ = step_expect_frame(&mut rt, "input initial conflict warning");
    assert_conflict_visible(&rt);

    click_control(
        &mut rt,
        "input-xkb-down-0",
        "reorder English down past German",
    );
    assert_eq!(
        rt.inspect_state(|s| s.input_config.config.keyboard.layout.clone()),
        "de,us"
    );
    let _ = step_expect_frame(&mut rt, "input after reorder preserves conflict");
    assert_conflict_visible(&rt);
}

#[test]
fn input_tap_off_shows_indented_disabled_drag_and_search_focuses_tap_without_enabling() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Input, (1440.0, 900.0));
    let _ = rt.update_state(|s, _| {
        s.update_input_config(|cfg| {
            cfg.touchpad.tap = false;
            cfg.touchpad.tap_and_drag = true;
        });
        true
    });
    let _ = step_expect_frame(
        &mut rt,
        "input touchpad tap off with indented disabled drag",
    );

    let tap_title = find_el_rect(&rt, "settings-row-title-input-touchpad-tap");
    let drag_title = find_el_rect(&rt, "settings-row-title-input-touchpad-tap-and-drag");
    assert!(
        drag_title[0] > tap_title[0] + 10.0,
        "expected Tap-and-Drag indented under Tap-to-Click: tap={tap_title:?}, drag={drag_title:?}"
    );
    assert!(has_exact_text(
        &rt,
        "Turn on Tap-to-Click to drag with a double-tap and hold."
    ));
    let drag_switch = rt
        .runtime()
        .elements()
        .into_iter()
        .find(|e| {
            e.key.as_deref() == Some("settings-switch-input-touchpad-tap-and-drag") && !e.exiting
        })
        .expect("missing Tap-and-Drag switch");
    assert!(drag_switch.disabled);
    assert!(!drag_switch.focusable);

    let (dx, dy) = rt
        .runtime()
        .find("settings-switch-input-touchpad-tap-and-drag")
        .expect("drag switch coords");
    dispatch_pointer_button(&mut rt, dx, dy, PointerButton::Primary, true);
    dispatch_pointer_button(&mut rt, dx, dy, PointerButton::Primary, false);
    let _ = step_expect_frame(&mut rt, "clicking disabled drag switch is noop");
    assert!(!host.load_input_config().config.touchpad.tap);
    assert!(host.load_input_config().config.touchpad.tap_and_drag);

    let _ = rt.update_state(|s, _| {
        s.navigate_to(SettingsPage::Appearance);
        s.search_query.replace_text("drag");
        s.search_query.focused = true;
        true
    });
    let _ = step_expect_frame(&mut rt, "search drag from Appearance");
    click_control(
        &mut rt,
        "settings-search-result-input-touchpad-tap-and-drag",
        "open drag match",
    );
    let _ = step_expect_frame(&mut rt, "drag match focuses Tap-to-Click");
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Input);
    assert_eq!(
        live_focused_key(&rt).as_deref(),
        Some("settings-switch-input-touchpad-tap")
    );
    assert!(!host.load_input_config().config.touchpad.tap);
}

#[test]
fn input_page_respects_square_and_rounded_corner_radii() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Input, (1440.0, 900.0));
    let _ = rt.update_state(|s, _| {
        s.input_config.active_input_method = Some("mozc".to_owned());
        s.patch_theme(ThemeOverride {
            roundness: Some(1.0),
            ..ThemeOverride::default()
        });
        true
    });
    let _ = step_expect_frame(&mut rt, "input rounded mode");
    rt.runtime_mut().settle_all();
    let _ = step_expect_frame(&mut rt, "input rounded settled");
    let keys = [
        "input-current-card",
        "settings-choice-input-xkb-add-layout-toggle",
        "settings-switch-input-touchpad-tap",
        "input-touchpad-click-method-0",
    ];
    for key in keys {
        assert!(
            find_el_radius(&rt, key) > 0.0,
            "expected rounded radius > 0.0 for `{key}`"
        );
    }

    let _ = rt.update_state(|s, _| {
        s.patch_theme(ThemeOverride {
            roundness: Some(0.0),
            ..ThemeOverride::default()
        });
        true
    });
    let _ = step_expect_frame(&mut rt, "input square mode");
    rt.runtime_mut().settle_all();
    let _ = step_expect_frame(&mut rt, "input square settled");
    for key in keys {
        assert_eq!(
            find_el_radius(&rt, key),
            0.0,
            "expected square radius == 0.0 for `{key}`"
        );
    }
}

#[test]
fn input_page_exposes_clipboard_and_emoji_picker_settings_and_search_metadata() {
    let (_host, mut rt) = open_page(SettingsPage::Input);
    let _ = step_expect_frame(&mut rt, "input with clipboard and emoji sections");

    assert!(has_exact_text(&rt, "CLIPBOARD HISTORY"));
    assert!(has_exact_text(&rt, "EMOJI PICKER"));
    assert!(has_exact_text(&rt, "Maximum visible entries"));
    assert!(has_exact_text(&rt, "Preview decode size"));
    assert!(has_exact_text(&rt, "Grid columns"));
    assert!(has_exact_text(&rt, "Recent history size"));

    let _ = rt.update_state(|s, _| {
        s.update_shell_config(|cfg| {
            cfg.clipboard.max_visible = 120;
            cfg.clipboard.decode_max_px = 448;
            cfg.emoji.columns = 8;
            cfg.emoji.max_recents = 48;
        });
        true
    });
    let _ = step_expect_frame(&mut rt, "input after clipboard/emoji config update");
    rt.inspect_state(|s| {
        assert_eq!(s.shell_config.clipboard.max_visible, 120);
        assert_eq!(s.shell_config.clipboard.decode_max_px, 448);
        assert_eq!(s.shell_config.emoji.columns, 8);
        assert_eq!(s.shell_config.emoji.max_recents, 48);
    });

    for query in ["clipboard", "decode size", "emoji", "recent history"] {
        let _ = rt.update_state(|s, _| {
            s.search_query.replace_text(query);
            true
        });
        assert!(
            rt.inspect_state(|s| s.page_matches_search(SettingsPage::Input)),
            "expected Input page to match query `{query}`"
        );
    }
}
