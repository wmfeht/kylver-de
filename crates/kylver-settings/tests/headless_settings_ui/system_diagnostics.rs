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
