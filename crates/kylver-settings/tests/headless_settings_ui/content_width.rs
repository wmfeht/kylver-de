// SPDX-License-Identifier: MIT

use kylver_settings::{STANDARD_CONTENT_MAX_WIDTH, WIDE_CONTENT_MAX_WIDTH, page_content_max_width};

use super::*;

const EPS: f32 = 1.5;

fn element_rect(rt: &Panel, key: &str, ctx: &str) -> [f32; 4] {
    rt.runtime()
        .elements()
        .iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .map(|el| el.rect)
        .unwrap_or_else(|| panic!("{ctx}: missing element `{key}`"))
}

fn assert_centered_in_pane(inner: [f32; 4], pane: [f32; 4], expected_w: f32, ctx: &str) {
    assert!(
        (inner[2] - expected_w).abs() <= EPS,
        "{ctx}: expected width {expected_w}, got {} (inner={inner:?}, pane={pane:?})",
        inner[2]
    );
    let left_gap = inner[0] - pane[0];
    let right_gap = (pane[0] + pane[2]) - (inner[0] + inner[2]);
    assert!(
        (left_gap - right_gap).abs() <= EPS,
        "{ctx}: expected centered horizontally (left_gap={left_gap}, right_gap={right_gap}, inner={inner:?}, pane={pane:?})"
    );
}

fn assert_page_tier_centered(page: SettingsPage, size: (f32, f32), expected_w: f32) {
    let (_host, mut rt) = open_page_at_size(page, size);
    let ctx = format!("{}x{}/{page:?}", size.0, size.1);
    step_expect_frame(&mut rt, &ctx);
    let pane = element_rect(&rt, "settings-main", &ctx);
    let scroll = element_rect(&rt, "settings-page-scroll", &ctx);
    assert!(
        (scroll[2] - pane[2]).abs() <= EPS,
        "{ctx}: scroll viewport must span full right pane (scroll={scroll:?}, pane={pane:?})"
    );
    let body = element_rect(&rt, &format!("settings-page-body-{}", page.key()), &ctx);
    assert_centered_in_pane(body, pane, expected_w, &ctx);
    assert_top_strip_alignment(&rt, page, pane, expected_w);
}

fn assert_top_strip_alignment(rt: &Panel, page: SettingsPage, pane: [f32; 4], expected_w: f32) {
    let (bar_key, inner_key) = match page {
        SettingsPage::Keybinds => ("keybinds-toolbar-bar", "keybinds-toolbar"),
        SettingsPage::Displays => ("displays-target-bar", "displays-target-bar-inner"),
        _ => return,
    };
    let ctx = format!("{page:?}/top-strip");
    let bar = element_rect(rt, bar_key, &ctx);
    let inner = element_rect(rt, inner_key, &ctx);
    assert!(
        (bar[2] - pane[2]).abs() <= EPS,
        "{ctx}: `{bar_key}` must span pane"
    );
    assert_centered_in_pane(inner, pane, expected_w, &format!("{ctx}/{inner_key}"));
}

#[test]
fn issue_731_wide_viewports_cap_and_center_both_content_tiers() {
    let standard_pages = [
        SettingsPage::Appearance,
        SettingsPage::Windows,
        SettingsPage::Keybinds,
        SettingsPage::Notifications,
        SettingsPage::System,
    ];
    let wide_pages = [
        SettingsPage::Displays,
        SettingsPage::Bar,
        SettingsPage::Audio,
        SettingsPage::WindowStyles,
    ];

    for size in [(1920.0, 1080.0), (2560.0, 1080.0)] {
        for page in standard_pages {
            assert_page_tier_centered(page, size, STANDARD_CONTENT_MAX_WIDTH);
        }
        for page in wide_pages {
            assert_page_tier_centered(page, size, WIDE_CONTENT_MAX_WIDTH);
        }
    }
}

#[test]
fn issue_731_window_styles_editor_and_search_tier_switching() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Windows, (1920.0, 1080.0));
    step_expect_frame(&mut rt, "windows overview");
    let pane = element_rect(&rt, "settings-main", "windows overview");
    assert_eq!(
        rt.inspect_state(|s| page_content_max_width(s)),
        STANDARD_CONTENT_MAX_WIDTH
    );
    assert_centered_in_pane(
        element_rect(&rt, "settings-page-body-windows", "windows overview"),
        pane,
        STANDARD_CONTENT_MAX_WIDTH,
        "windows overview",
    );

    let _ = rt.update_state(|s, _| {
        s.open_window_styles(kylver_tokens::WindowStyleState::Focused);
        true
    });
    settle_drawer(&mut rt);
    assert_eq!(
        rt.inspect_state(|s| page_content_max_width(s)),
        WIDE_CONTENT_MAX_WIDTH
    );
    assert_centered_in_pane(
        element_rect(
            &rt,
            "settings-page-body-window-styles",
            "window styles page",
        ),
        pane,
        WIDE_CONTENT_MAX_WIDTH,
        "window styles page",
    );

    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("gap");
        true
    });
    settle_drawer(&mut rt);
    assert_centered_in_pane(
        element_rect(&rt, "settings-search-body", "search results"),
        pane,
        STANDARD_CONTENT_MAX_WIDTH,
        "search results",
    );
}

#[test]
fn issue_731_mid_and_narrow_viewports_remain_fluid() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (1440.0, 900.0));
    step_expect_frame(&mut rt, "1440 appearance");
    let pane_1440 = element_rect(&rt, "settings-main", "1440 appearance");
    assert_centered_in_pane(
        element_rect(&rt, "settings-page-body-appearance", "1440 appearance"),
        pane_1440,
        STANDARD_CONTENT_MAX_WIDTH,
        "1440 appearance",
    );

    let _ = rt.update_state(|s, _| {
        s.navigate_to(SettingsPage::Displays);
        true
    });
    settle_drawer(&mut rt);
    let displays_1440 = element_rect(&rt, "settings-page-body-displays", "1440 displays");
    assert_centered_in_pane(
        displays_1440,
        pane_1440,
        pane_1440[2] - 64.0,
        "1440 displays fluid",
    );

    for (w, h, h_pad_total) in [
        (MIN_WIDTH, MIN_HEIGHT, 40.0),
        (SETTINGS_WIDTH, SETTINGS_HEIGHT, 64.0),
        (1200.0, 800.0, 64.0),
    ] {
        for page in [SettingsPage::Appearance, SettingsPage::Displays] {
            let (_host, mut rt) = open_page_at_size(page, (w, h));
            let ctx = format!("{w}x{h}/{page:?}");
            step_expect_frame(&mut rt, &ctx);
            let pane = element_rect(&rt, "settings-main", &ctx);
            let body = element_rect(&rt, &format!("settings-page-body-{}", page.key()), &ctx);
            assert_centered_in_pane(body, pane, pane[2] - h_pad_total, &ctx);
        }
    }
}
