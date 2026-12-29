// SPDX-License-Identifier: MIT

use super::*;

struct KeybindsView {
    rt: Panel,
}

impl KeybindsView {
    fn open(size: (f32, f32)) -> Self {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let state = SettingsState::new(trait_host, SettingsPage::Keybinds);
        let rt = CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, size, 1.0)
            .expect("create keybinds panel");
        Self { rt }
    }

    fn settle(&mut self) {
        self.rt.runtime_mut().settle_all();
        self.rt.mark_dirty();
        step_expect_frame(&mut self.rt, "keybinds search frame");
    }

    fn set_query(&mut self, query: &str) {
        let owned = query.to_owned();
        let _ = self.rt.update_state(|s, _| {
            s.keybind_query_mut().replace_text(owned.clone());
            true
        });
        self.settle();
    }

    fn click(&mut self, key: &str) {
        click_control(&mut self.rt, key, key);
        self.settle();
    }

    fn press_escape(&mut self) {
        let _ = self.rt.key_event(KeyEvent::from(Key::Escape), true, false);
        self.settle();
    }

    fn has(&self, key: &str) -> bool {
        self.rt.runtime().find(key).is_some()
    }

    fn empty_texts(&self) -> Vec<String> {
        let elements = self.rt.runtime().elements();
        let row_path = find_rect_el(&elements, "settings-row-keybinds-empty-filters")
            .path
            .clone();
        let prefix = format!("{row_path}/");
        elements
            .iter()
            .filter(|el| !el.exiting && el.path.starts_with(&prefix))
            .filter_map(|el| el.text.clone())
            .collect()
    }
}

fn find_rect_el<'a>(elements: &'a [rune::ElementInfo], key: &str) -> &'a rune::ElementInfo {
    elements
        .iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element `{key}`"))
}

fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    let eps = 0.5;
    a[0] < b[0] + b[2] - eps
        && b[0] < a[0] + a[2] - eps
        && a[1] < b[1] + b[3] - eps
        && b[1] < a[1] + a[3] - eps
}

#[test]
fn local_search_matches_label_description_category_and_shortcuts() {
    let mut kv = KeybindsView::open((1200.0, 760.0));
    kv.settle();

    kv.set_query("terminal");
    assert!(kv.has("settings-row-terminal_open"));
    assert!(!kv.has("settings-row-launcher_toggle"));

    kv.set_query("cheatsheet");
    assert!(kv.has("settings-row-keybinds_cheatsheet"));
    assert!(!kv.has("settings-row-terminal_open"));

    kv.set_query("hardware");
    assert!(kv.has("keybinds-section-hardware-media"));
    assert!(!kv.has("settings-row-terminal_open"));

    kv.set_query("mod+q");
    assert!(kv.has("settings-row-window_close"));
    assert!(!kv.has("settings-row-terminal_open"));

    kv.set_query("super+space");
    assert!(kv.has("settings-row-launcher_toggle"));
    assert!(!kv.has("settings-row-terminal_open"));
}

#[test]
fn local_search_skips_page_wide_keywords_while_global_search_keeps_them() {
    let mut kv = KeybindsView::open((1200.0, 760.0));
    kv.settle();

    // "hotkeys" is a page-wide keyword and does not appear in any keybind entry field.
    kv.set_query("hotkeys");
    assert!(kv.has("keybinds-toolbar-bar"));
    assert!(kv.has("keybinds-search-box"));
    assert!(kv.has("settings-row-keybinds-empty-filters"));
    assert!(!kv.has("settings-row-terminal_open"));
    let empty_texts = kv.empty_texts();
    assert!(
        empty_texts.iter().any(|t| t.contains("hotkeys")),
        "expected query in empty state, got {empty_texts:?}"
    );
    assert!(
        empty_texts.iter().any(|t| t == "Clear search"),
        "expected Clear search action when only local search is active, got {empty_texts:?}"
    );

    kv.set_query("shortcuts");
    assert!(kv.has("settings-row-keybinds_cheatsheet"));
    assert!(!kv.has("settings-row-terminal_open"));

    kv.set_query("keybinds");
    assert!(!kv.has("settings-row-terminal_open"));
    assert!(!kv.has("settings-row-window_close"));

    // Global search still treats "hotkeys" as matching all keybinds on the Keybinds page.
    let _ = kv.rt.update_state(|s, _| {
        s.keybind_query_mut().clear();
        s.search_query.replace_text("hotkeys".to_owned());
        true
    });
    assert!(
        kv.rt
            .inspect_state(|s| pages::keybinds::matches_search(s, "hotkeys"))
    );
    let global_els = kv.rt.inspect_state(|s| pages::keybinds::build(s));
    assert!(
        global_els.len() >= 10,
        "expected all category sections for global hotkeys query, got {}",
        global_els.len()
    );
}

#[test]
fn local_search_combines_with_view_filter_and_shortcut_capture() {
    let mut kv = KeybindsView::open((1200.0, 760.0));
    let _ = kv.rt.update_state(|s, _| {
        s.set_keybind("window_close", "Mod+Shift+W");
        true
    });
    kv.settle();

    kv.click("keybinds-filter-1");
    kv.set_query("terminal");
    assert!(kv.has("keybinds-toolbar-bar"));
    assert!(!kv.has("settings-row-window_close"));
    let changed_empty = kv.empty_texts();
    assert!(
        changed_empty
            .iter()
            .any(|t| t.contains("No changed shortcuts match")),
        "unexpected Changed empty state: {changed_empty:?}"
    );
    assert!(
        changed_empty.iter().any(|t| t == "Clear filters"),
        "expected Clear filters when combined with Changed, got {changed_empty:?}"
    );

    kv.set_query("close");
    assert!(kv.has("settings-row-window_close"));

    kv.click("keybinds-filter-2");
    kv.set_query("terminal");
    assert!(!kv.has("settings-row-launcher_toggle"));
    assert!(!kv.has("keybinds-layout-switch-card"));
    assert!(
        kv.empty_texts()
            .iter()
            .any(|t| t.contains("No conflicting shortcuts match"))
    );

    kv.set_query("launcher");
    assert!(kv.has("settings-row-launcher_toggle"));

    kv.click("keybinds-filter-0");
    let _ = kv.rt.update_state(|s, _| {
        s.set_keybind_search_chord(Some("Mod+Space".to_owned()));
        true
    });
    kv.set_query("terminal");
    assert!(kv.has("keybinds-toolbar-bar"));
    assert!(!kv.has("settings-row-launcher_toggle"));
    assert!(kv.empty_texts().iter().any(|t| t.contains("Mod + Space")));

    kv.set_query("launcher");
    assert!(kv.has("settings-row-launcher_toggle"));
}

#[test]
fn clear_actions_escape_and_recording_yield_work_with_local_search() {
    let mut kv = KeybindsView::open((1200.0, 760.0));
    kv.settle();

    kv.set_query("zzzz-no-match");
    assert!(kv.has("keybinds-toolbar-bar"));
    assert!(!kv.has("keybinds-layout-switch-card"));
    kv.click("keybinds-clear-filters");
    assert!(kv.rt.inspect_state(|s| s.keybind_query().text.is_empty()));
    assert!(kv.rt.inspect_state(|s| s.keybind_query().focused));
    assert!(kv.has("settings-row-terminal_open"));

    kv.click("keybinds-filter-1");
    kv.set_query("zzzz-no-match");
    kv.click("keybinds-clear-filters");
    assert!(kv.rt.inspect_state(|s| s.keybind_query().text.is_empty()));
    assert!(
        kv.rt
            .runtime()
            .elements()
            .iter()
            .any(|el| !el.exiting && el.key.as_deref() == Some("keybinds-filter-0") && el.focused),
        "clearing combined filters must focus keybinds-filter-0"
    );

    kv.set_query("terminal");
    kv.click("keybinds-search-clear");
    assert!(kv.rt.inspect_state(|s| s.keybind_query().text.is_empty()));
    assert!(kv.has("settings-row-launcher_toggle"));

    // Toolbar stays visible even when global search matches nothing, if local query is active.
    let _ = kv.rt.update_state(|s, _| {
        s.search_query.replace_text("zzzz-global-miss".to_owned());
        s.keybind_query_mut().replace_text("terminal".to_owned());
        true
    });
    assert!(
        kv.rt
            .inspect_state(|s| pages::keybinds::toolbar_bar(s).is_some())
    );

    // Focus local search, type, and press Escape to clear while keeping focus.
    let _ = kv.rt.update_state(|s, _| {
        s.search_query.clear();
        s.keybind_query_mut().replace_text("terminal".to_owned());
        true
    });
    kv.settle();
    kv.click("keybinds-search");
    assert!(kv.rt.inspect_state(|s| s.has_focused_text_input()));
    kv.press_escape();
    assert!(kv.rt.inspect_state(|s| s.keybind_query().text.is_empty()));
    assert!(kv.rt.inspect_state(|s| s.keybind_query().focused));

    // Active keybind recording yields when local search is focused.
    let _ = kv.rt.update_state(|s, tx| {
        s.start_recording_keybind("window_close");
        assert!(s.poll(tx));
        assert!(s.recording_keybind.is_none());
        true
    });
}

#[test]
fn local_search_layout_switch_match_avoids_contradictory_empty_state() {
    let mut kv = KeybindsView::open((1200.0, 760.0));
    kv.set_query("layout switch");
    assert!(kv.has("settings-row-keybinds-layout-switch-row"));
    assert!(
        !kv.has("settings-row-keybinds-empty-filters"),
        "empty state must not appear below a matching layout switch card"
    );
}

#[test]
fn local_search_resolving_conflict_does_not_match_all_on_conflict_keyword() {
    let mut kv = KeybindsView::open((1200.0, 760.0));
    let _ = kv.rt.update_state(|s, _| {
        s.set_keybind("launcher_toggle", "Mod+D");
        true
    });
    kv.set_query("conflict");
    assert!(!kv.has("settings-row-terminal_open"));
    assert!(kv.has("settings-row-keybinds-empty-filters"));
}

#[test]
fn local_search_fits_inside_toolbar_across_settings_widths() {
    for size in [
        (1440.0, 940.0),
        (1200.0, 760.0),
        (860.0, 640.0),
        (620.0, 560.0),
    ] {
        let mut kv = KeybindsView::open(size);
        kv.set_query("terminal");
        let elements = kv.rt.runtime().elements();
        let bar = find_rect_el(&elements, "keybinds-toolbar-bar").rect;
        let search = find_rect_el(&elements, "keybinds-search-box").rect;
        let clear = find_rect_el(&elements, "keybinds-search-clear").rect;
        let capture = find_rect_el(&elements, "keybinds-search-capture").rect;
        assert!(
            search[0] >= bar[0] - 0.5 && search[0] + search[2] <= bar[0] + bar[2] + 0.5,
            "{size:?}: search box {search:?} overflows toolbar {bar:?}"
        );
        assert!(
            search[1] >= bar[1] - 0.5 && search[1] + search[3] <= bar[1] + bar[3] + 0.5,
            "{size:?}: search box {search:?} vertically clips toolbar {bar:?}"
        );
        assert!(
            clear[0] >= search[0] - 0.5 && clear[0] + clear[2] <= search[0] + search[2] + 0.5,
            "{size:?}: clear button {clear:?} overflows search box {search:?}"
        );
        assert!(
            !rects_overlap(search, capture),
            "{size:?}: search box {search:?} overlaps capture button {capture:?}"
        );
    }
}
