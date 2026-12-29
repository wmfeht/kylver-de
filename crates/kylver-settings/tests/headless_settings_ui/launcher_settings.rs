// SPDX-License-Identifier: MIT

use super::*;
use kylver_settings::pages::launcher::{PIN_FILTER_EDIT_KEY, pin_move_down_key, pin_move_up_key};

struct UiStep {
    key: &'static str,
    label: &'static str,
}

impl UiStep {
    const fn new(key: &'static str, label: &'static str) -> Self {
        Self { key, label }
    }

    fn click(&self, rt: &mut Panel) {
        rt.runtime_mut().settle_all();
        let _ = step_expect_frame(rt, self.label);
        let (x, y) = rt
            .runtime()
            .find(self.key)
            .unwrap_or_else(|| panic!("{}", self.key));
        rt.pointer_move(x, y);
        rt.pointer_button(x, y, rune::PointerButton::Primary, true);
        rt.pointer_button(x, y, rune::PointerButton::Primary, false);
        let _ = step_expect_frame(rt, self.label);
    }
}

struct ViewportCase {
    label: &'static str,
    size: (f32, f32),
}

fn has_live_text(rt: &Panel, expected: &str) -> bool {
    rt.runtime()
        .elements()
        .iter()
        .any(|el| !el.exiting && el.text.as_deref() == Some(expected))
}

fn has_text_containing(rt: &Panel, needle: &str) -> bool {
    rt.runtime()
        .elements()
        .iter()
        .any(|el| !el.exiting && el.text.as_deref().is_some_and(|t| t.contains(needle)))
}

fn row_contains_text(rt: &Panel, row_key: &str, expected: &str) -> bool {
    let rect = rt
        .runtime()
        .presented(row_key)
        .unwrap_or_else(|| panic!("missing row `{row_key}`"))
        .0;
    rt.runtime().elements().into_iter().any(|el| {
        let [x, y, w, h] = el.rect;
        let (cx, cy) = (x + w * 0.5, y + h * 0.5);
        !el.exiting
            && cx >= rect[0]
            && cx <= rect[0] + rect[2]
            && cy >= rect[1]
            && cy <= rect[1] + rect[3]
            && el.text.as_deref() == Some(expected)
    })
}

fn pin_rects_disjoint_and_bounded(rt: &Panel, pin_id: &str, case: &ViewportCase) {
    let els = rt.runtime().elements();
    let row_key = format!("launcher-pin-{pin_id}");
    let drag_key = format!("launcher-pin-drag-{pin_id}");
    let ctx = case.label;
    let row_rect = els
        .iter()
        .find(|e| e.key.as_deref() == Some(row_key.as_str()))
        .unwrap_or_else(|| panic!("{ctx}: missing `{row_key}`"))
        .rect;
    let drag_rect = els
        .iter()
        .find(|e| e.key.as_deref() == Some(drag_key.as_str()))
        .unwrap_or_else(|| panic!("{ctx}: missing `{drag_key}`"))
        .rect;
    for key in [
        pin_move_up_key(pin_id),
        pin_move_down_key(pin_id),
        format!("launcher-unpin-{pin_id}"),
    ] {
        let rect = els
            .iter()
            .find(|e| e.key.as_deref() == Some(key.as_str()))
            .unwrap_or_else(|| panic!("{ctx}: missing `{key}`"))
            .rect;
        let eps = 1.5;
        assert!(
            rect[0] >= row_rect[0] - eps && rect[0] + rect[2] <= row_rect[0] + row_rect[2] + eps,
            "{ctx}: `{key}` ({rect:?}) spills outside `{row_key}` ({row_rect:?})"
        );
        assert!(
            drag_rect[0] + drag_rect[2] <= rect[0] + eps,
            "{ctx}: drag area ({drag_rect:?}) overlaps `{key}` ({rect:?})"
        );
    }
}

fn assert_custom_inset_readout(rt: &Panel, value: &str) {
    assert!(
        has_live_text(rt, value) && row_contains_text(rt, "launcher-top-inset-px-field", "px"),
        "expected editable custom top inset value `{value}` with unit `px`"
    );
}

fn assert_launcher_mockup_copy(rt: &Panel) {
    for expected in [
        "SEARCH RESULTS",
        "Show open windows",
        "Max recent files",
        "Index up to 50 recently used files.",
        "LAYOUT & APPEARANCE",
        "Automatic top inset from bar",
        "Use the bar height. Turn this off to edit your saved inset.",
        "Custom top inset",
        "Distance from the top of the screen (0\u{2013}120 px).",
        "Menu backdrop dimming",
        "PINNED ITEMS",
        "pins.toml",
        "Shortcut numbers follow the full pin order, even when filtered.",
    ] {
        assert!(has_live_text(rt, expected), "missing text `{expected}`");
    }
    assert_custom_inset_readout(rt, "36");
}

fn assert_custom_inset_indented(rt: &Panel) {
    let els = rt.runtime().elements();
    let auto_title = els
        .iter()
        .find(|e| e.key.as_deref() == Some("settings-row-title-launcher-top-inset-auto"))
        .expect("auto inset title")
        .rect;
    let custom_title = els
        .iter()
        .find(|e| e.key.as_deref() == Some("settings-row-title-launcher-top-inset-custom"))
        .expect("custom inset title")
        .rect;
    assert!(
        (custom_title[0] - auto_title[0] - 20.0).abs() <= 1.5,
        "custom inset ({custom_title:?}) must be indented 20 px below auto inset ({auto_title:?})"
    );
}

fn find_el<'a>(els: &'a [rune::ElementInfo], key: &str, ctx: &str) -> &'a rune::ElementInfo {
    els.iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("{ctx}: missing `{key}`"))
}

fn assert_control_inside_row(els: &[rune::ElementInfo], row_key: &str, ctrl_key: &str, ctx: &str) {
    let row_rect = find_el(els, row_key, ctx).rect;
    let ctrl_rect = find_el(els, ctrl_key, ctx).rect;
    let eps = 1.5;
    assert!(
        ctrl_rect[0] >= row_rect[0] - eps
            && ctrl_rect[0] + ctrl_rect[2] <= row_rect[0] + row_rect[2] + eps
            && ctrl_rect[1] >= row_rect[1] - eps
            && ctrl_rect[1] + ctrl_rect[3] <= row_rect[1] + row_rect[3] + eps,
        "{ctx}: `{ctrl_key}` ({ctrl_rect:?}) spills outside `{row_key}` ({row_rect:?})"
    );
}

fn assert_stepper_and_keycap_geometry(rt: &Panel, ctx: &str) {
    let els = rt.runtime().elements();
    let recent_stepper = find_el(&els, "launcher-max-recent-stepper", ctx);
    let inset_stepper = find_el(&els, "launcher-top-inset-px-stepper", ctx);
    assert!(
        (recent_stepper.rect[2] - inset_stepper.rect[2]).abs() <= 1.0,
        "{ctx}: stepper widths differ: recent={} inset={}",
        recent_stepper.rect[2],
        inset_stepper.rect[2]
    );
    let recent_dec = find_el(&els, "launcher-max-recent-dec", ctx);
    let inset_dec = find_el(&els, "launcher-top-inset-px-dec", ctx);
    let recent_inc = find_el(&els, "launcher-max-recent-inc", ctx);
    let inset_inc = find_el(&els, "launcher-top-inset-px-inc", ctx);
    assert!((recent_dec.rect[0] - inset_dec.rect[0]).abs() <= 1.0);
    assert!((recent_inc.rect[0] - inset_inc.rect[0]).abs() <= 1.0);
    for key in [
        "launcher-max-recent-stepper",
        "launcher-top-inset-px-stepper",
    ] {
        let prefix = key.strip_suffix("-stepper").unwrap_or(key);
        let parent = find_el(&els, key, ctx).rect;
        for btn_key in [format!("{prefix}-dec"), format!("{prefix}-inc")] {
            let b = find_el(&els, &btn_key, ctx).rect;
            assert!(
                b[0] >= parent[0] + 0.5
                    && b[0] + b[2] <= parent[0] + parent[2] - 0.5
                    && b[1] >= parent[1] + 0.5
                    && b[1] + b[3] <= parent[1] + parent[3] - 0.5,
                "{ctx}: `{btn_key}` ({b:?}) is not inset inside `{key}` border ({parent:?})"
            );
        }
    }
}

fn assert_inset_preserved_across_auto_toggle(rt: &mut Panel) {
    UiStep::new(
        "settings-switch-launcher-top-inset-auto",
        "toggle auto inset on",
    )
    .click(rt);
    assert!(rt.inspect_state(|s| s.shell_config.launcher.top_inset_auto));
    assert_eq!(
        rt.inspect_state(|s| s.shell_config.launcher.top_inset_px),
        36.0
    );
    assert!(has_text_containing(
        rt,
        "Turn this off to edit Custom top inset (36 px saved)."
    ));
    assert!(
        rt.runtime()
            .find("settings-row-launcher-top-inset-custom")
            .is_none()
    );

    UiStep::new(
        "settings-switch-launcher-top-inset-auto",
        "toggle auto inset off again",
    )
    .click(rt);
    assert!(!rt.inspect_state(|s| s.shell_config.launcher.top_inset_auto));
    assert_eq!(
        rt.inspect_state(|s| s.shell_config.launcher.top_inset_px),
        36.0
    );
    assert_custom_inset_readout(rt, "36");
}

fn set_roundness_and_step(rt: &mut Panel, roundness: f32) {
    let _ = rt.update_state(|s, _| {
        s.patch_theme(ThemeOverride {
            roundness: Some(roundness),
            ..ThemeOverride::default()
        });
        true
    });
    let _ = step_expect_frame(rt, "launcher roundness update");
    rt.runtime_mut().settle_all();
    let _ = step_expect_frame(rt, "launcher roundness settled");
}

#[test]
fn launcher_settings_sections_copy_inset_preservation_and_roundness() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Launcher, (1440.0, 900.0));
    let _ = rt.update_state(|s, _| {
        s.update_shell_config(|cfg| {
            cfg.launcher.top_inset_auto = false;
            cfg.launcher.top_inset_px = 36.0;
            cfg.launcher.max_recent = 8;
            cfg.launcher.backdrop_dim = 36;
        });
        true
    });
    let _ = step_expect_frame(&mut rt, "launcher 1440x900 manual inset");
    set_roundness_and_step(&mut rt, 1.0);

    assert_launcher_mockup_copy(&rt);
    assert_custom_inset_indented(&rt);
    assert_stepper_and_keycap_geometry(&rt, "1440x900");
    let els = rt.runtime().elements();
    let keycap = find_el(&els, "launcher-pin-keycap-apps.foot", "roundness=1.0");
    assert!(
        (keycap.radius - 3.0).abs() < 1e-3,
        "keycap radius={}",
        keycap.radius
    );

    assert_inset_preserved_across_auto_toggle(&mut rt);

    set_roundness_and_step(&mut rt, 0.0);
    assert_eq!(rt.inspect_state(|s| s.look.round(8.0)), 0.0);
    assert_eq!(rt.inspect_state(|s| s.look.round(3.0)), 0.0);
    let els = rt.runtime().elements();
    let keycap = find_el(&els, "launcher-pin-keycap-apps.foot", "roundness=0.0");
    assert_eq!(keycap.radius, 0.0);
    set_roundness_and_step(&mut rt, 1.0);
    assert!((rt.inspect_state(|s| s.look.round(8.0)) - 8.0).abs() < 1e-4);
}

fn set_pin_filter(rt: &mut Panel, value: &str) {
    let owned = value.to_owned();
    let _ = rt.update_state(|s, _| {
        s.draft_edits
            .entry(PIN_FILTER_EDIT_KEY.to_owned())
            .or_insert_with(|| rune::TextEdit::new(""))
            .replace_text(owned.clone());
        true
    });
    let _ = step_expect_frame(rt, "pin filter update");
}

fn assert_keyboard_reorder_filtered_firefox(rt: &mut Panel) {
    let up_firefox = pin_move_up_key("apps.firefox");
    let down_firefox = pin_move_down_key("apps.firefox");
    let _ = rt.update_state(|_, tx| {
        tx.focus(up_firefox.clone(), true);
        true
    });
    let _ = step_expect_frame(rt, "focus move up firefox");
    let _ = rt.key_event(KeyEvent::from(Key::Enter), true, false);
    let _ = step_expect_frame(rt, "keyboard move firefox up while filtered");
    assert_eq!(
        rt.inspect_state(|s| s.pinned_items[0].id.clone()),
        "apps.firefox"
    );
    assert!(row_contains_text(rt, "launcher-pin-apps.firefox", "Ctrl+1"));
    assert!(
        rt.runtime()
            .elements()
            .iter()
            .any(|e| e.focused && e.key.as_deref() == Some(down_firefox.as_str()))
    );
}

#[test]
fn launcher_pin_filter_preserves_full_shortcuts_keyboard_reorder_and_empty_state() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Launcher, (1440.0, 900.0));
    let _ = step_expect_frame(&mut rt, "launcher pins initial");
    assert!(row_contains_text(&rt, "launcher-pin-apps.foot", "Ctrl+1"));
    assert!(row_contains_text(
        &rt,
        "launcher-pin-apps.firefox",
        "Ctrl+2"
    ));

    set_pin_filter(&mut rt, "firefox");
    assert!(rt.runtime().find("launcher-pin-apps.foot").is_none());
    assert!(row_contains_text(
        &rt,
        "launcher-pin-apps.firefox",
        "Ctrl+2"
    ));
    assert_keyboard_reorder_filtered_firefox(&mut rt);

    set_pin_filter(&mut rt, "nonexistent-app");
    assert!(rt.runtime().find("launcher-pins-filter-empty").is_some());
    UiStep::new("launcher-pin-filter-empty-clear", "clear pin filter").click(&mut rt);
    assert!(row_contains_text(
        &rt,
        "launcher-pin-apps.firefox",
        "Ctrl+1"
    ));
    assert!(row_contains_text(&rt, "launcher-pin-apps.foot", "Ctrl+2"));

    UiStep::new("launcher-unpin-apps.foot", "unpin foot").click(&mut rt);
    UiStep::new("launcher-unpin-apps.firefox", "unpin final pin").click(&mut rt);
    assert!(rt.inspect_state(|s| s.pinned_items.is_empty()));
    assert!(rt.runtime().find("launcher-pins-empty").is_some());
    assert!(rt.runtime().find("launcher-pins-filter-empty").is_none());
    assert!(has_text_containing(&rt, "No pinned items yet."));
}

#[test]
fn launcher_unpin_under_active_filter_shows_filter_empty_and_clear_restores_slot() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Launcher, (1440.0, 900.0));
    let _ = step_expect_frame(&mut rt, "launcher pins initial");
    set_roundness_and_step(&mut rt, 1.0);
    set_pin_filter(&mut rt, "firefox");

    let els = rt.runtime().elements();
    let clear_btn = find_el(&els, "launcher-pin-filter-clear", "inline clear button");
    assert!((clear_btn.rect[2] - 24.0).abs() < 1e-3);
    assert!((clear_btn.rect[3] - 24.0).abs() < 1e-3);
    assert!((clear_btn.radius - 5.0).abs() < 1e-3);
    assert!(clear_btn.focusable);

    UiStep::new("launcher-unpin-apps.firefox", "unpin filtered pin").click(&mut rt);
    assert!(rt.runtime().find("launcher-pins-filter-empty").is_some());
    assert!(rt.runtime().find("launcher-pin-apps.foot").is_none());

    UiStep::new("launcher-pin-filter-empty-clear", "clear pin filter").click(&mut rt);
    assert!(row_contains_text(&rt, "launcher-pin-apps.foot", "Ctrl+1"));
}

const LAYOUT_ROW_CONTROL_PAIRS: [(&str, &str); 6] = [
    (
        "settings-row-launcher-show-open-windows",
        "settings-switch-launcher-show-open-windows",
    ),
    (
        "settings-row-launcher-max-recent",
        "launcher-max-recent-stepper",
    ),
    (
        "settings-row-launcher-top-inset-auto",
        "settings-switch-launcher-top-inset-auto",
    ),
    (
        "settings-row-launcher-top-inset-custom",
        "launcher-top-inset-px-stepper",
    ),
    (
        "settings-row-menu-backdrop-dim",
        "launcher-menu-backdrop-dim",
    ),
    (
        "settings-row-launcher-transparency",
        "settings-switch-launcher-transparency",
    ),
];

fn assert_layout_case_bounds(case: &ViewportCase) {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Launcher, case.size);
    let _ = rt.update_state(|s, _| {
        s.update_shell_config(|cfg| {
            cfg.launcher.top_inset_auto = false;
            cfg.launcher.top_inset_px = 36.0;
        });
        true
    });
    let _ = step_expect_frame(&mut rt, case.label);
    let els = rt.runtime().elements();
    let header = find_el(&els, "launcher-pins-header", case.label).rect;
    let filter = find_el(&els, "launcher-pin-filter-box", case.label).rect;
    assert!(
        filter[0] >= header[0] - 1.5 && filter[0] + filter[2] <= header[0] + header[2] + 1.5,
        "{}: filter box ({filter:?}) spills outside header ({header:?})",
        case.label
    );
    for (row_key, ctrl_key) in LAYOUT_ROW_CONTROL_PAIRS {
        assert_control_inside_row(&els, row_key, ctrl_key, case.label);
    }
    assert_stepper_and_keycap_geometry(&rt, case.label);
    pin_rects_disjoint_and_bounded(&rt, "apps.foot", case);
    pin_rects_disjoint_and_bounded(&rt, "apps.firefox", case);
    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "{}: unexpected live_only warnings: {:?}",
        case.label,
        rt.runtime().live_only_warnings()
    );
}

#[test]
fn launcher_settings_compact_and_wide_layouts_keep_controls_bounded() {
    let cases = [
        ViewportCase {
            label: "1440x900",
            size: (1440.0, 900.0),
        },
        ViewportCase {
            label: "879x640-compact",
            size: (879.0, 640.0),
        },
        ViewportCase {
            label: "760x520-compact",
            size: (MIN_WIDTH, MIN_HEIGHT),
        },
    ];
    for case in &cases {
        assert_layout_case_bounds(case);
    }
}

fn assert_transparency_state(rt: &Panel, host: &InMemorySettingsHost, expected: bool) {
    assert_eq!(
        rt.runtime().state.shell_config.launcher.transparency,
        expected
    );
    assert_eq!(host.shell_config().launcher.transparency, expected);
}

#[test]
fn launcher_transparency_toggle_renders_searches_and_persists() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Launcher, (1200.0, 760.0));
    let _ = step_expect_frame(&mut rt, "launcher-transparency");
    assert_transparency_state(&rt, &host, true);

    let els = rt.runtime().elements();
    assert_control_inside_row(
        &els,
        "settings-row-launcher-transparency",
        "settings-switch-launcher-transparency",
        "launcher-transparency",
    );

    let hits = rt.inspect_state(|s| {
        kylver_settings::pages::launcher::search_hits(
            s,
            &kylver_settings::search::SearchQuery::parse("transparency"),
        )
    });
    let hit = hits
        .iter()
        .find(|h| h.id == "launcher-transparency")
        .expect("launcher-transparency search hit");
    assert_eq!(hit.focus_key, "settings-switch-launcher-transparency");

    UiStep::new(
        "settings-switch-launcher-transparency",
        "toggle launcher transparency off",
    )
    .click(&mut rt);
    assert_transparency_state(&rt, &host, false);

    UiStep::new(
        "settings-switch-launcher-transparency",
        "toggle launcher transparency back on",
    )
    .click(&mut rt);
    assert_transparency_state(&rt, &host, true);
}
