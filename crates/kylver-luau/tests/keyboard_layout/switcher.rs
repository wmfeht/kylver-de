// SPDX-License-Identifier: MIT

use super::*;

#[derive(Debug)]
struct MenuRowSnapshot {
    key: Option<String>,
    label: String,
    subtitle: Option<String>,
    trailing_text: Option<String>,
    checked: bool,
    color: Option<String>,
    on_press: Option<ActionRef>,
}

fn collect_menu_rows(node: &ViewNode, out: &mut Vec<MenuRowSnapshot>) {
    match node {
        ViewNode::MenuRow {
            props,
            label,
            subtitle,
            trailing_text,
            checked,
            ..
        } => {
            out.push(MenuRowSnapshot {
                key: props.events.key.clone(),
                label: label.clone(),
                subtitle: subtitle.clone(),
                trailing_text: trailing_text.clone(),
                checked: *checked,
                color: props.style.color.clone(),
                on_press: props.events.on_press.clone(),
            });
        }
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_menu_rows(child, out);
            }
        }
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => {
            if let Some(tr) = trailing {
                collect_menu_rows(tr, out);
            }
        }
        _ => {}
    }
}

fn collect_section_titles(node: &ViewNode, out: &mut Vec<String>) {
    match node {
        ViewNode::SectionHeader { title, .. } => out.push(title.clone()),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_section_titles(child, out);
            }
        }
        _ => {}
    }
}

#[test]
fn quick_switcher_panel_lists_and_selects_xkb_and_fcitx5() {
    let bridge = Arc::new(KeyboardMockBridge::new(
        KeyboardMockState::multi_layout_us_de_fr(),
    ));
    let mut mgr = load_manager(bridge.clone());

    // 1. Without Fcitx5, panel shows only Keyboard Layouts section.
    let panel_xkb_only = render_panel_some(&mut mgr);
    let mut sections = Vec::new();
    collect_section_titles(&panel_xkb_only, &mut sections);
    assert_eq!(sections, vec!["Keyboard Layouts".to_owned()]);

    let mut rows = Vec::new();
    collect_menu_rows(&panel_xkb_only, &mut rows);
    assert_eq!(rows.len(), 3);
    check_initial_layout_rows(&rows);

    // Clicking German row invokes `set_xkb_layout(1)` (0-based index -> `set_keyboard_layout` with 1).
    match &rows[1].on_press {
        Some(action_ref) => dispatch_action_ref(&mut mgr, action_ref),
        None => panic!("expected German menu_row on_press"),
    }
    bridge.with_state(|s| {
        assert!(
            s.compositor_calls
                .iter()
                .any(|(m, p)| m == "set_keyboard_layout" && *p == json!(1)),
            "clicking German must call set_xkb_layout(1): {:?}",
            s.compositor_calls
        );
    });

    // Re-rendering panel shows German checked now.
    let panel_after_de = render_panel_some(&mut mgr);
    let mut rows_de = Vec::new();
    collect_menu_rows(&panel_after_de, &mut rows_de);
    assert!(!rows_de[0].checked);
    assert!(rows_de[1].checked);
    assert!(!rows_de[2].checked);

    enable_and_select_mozc(&mut mgr, &bridge);

    assert_zero_runtime_errors(&mgr);
}

fn check_initial_layout_rows(rows: &[MenuRowSnapshot]) {
    assert_eq!(rows[0].label, "English (US)");
    assert_eq!(rows[0].trailing_text.as_deref(), Some("US"));
    assert!(rows[0].checked);
    assert_eq!(rows[1].label, "German");
    assert_eq!(rows[1].subtitle.as_deref(), Some("de (nodeadkeys)"));
    assert_eq!(rows[1].trailing_text.as_deref(), Some("DE"));
    assert!(!rows[1].checked);
    assert_eq!(rows[2].label, "French");
    assert_eq!(rows[2].trailing_text.as_deref(), Some("FR"));
    assert!(!rows[2].checked);
}

fn enable_and_select_mozc(mgr: &mut ExtensionManager, bridge: &KeyboardMockBridge) {
    // 2. Enable Fcitx5 with configured IMs -> `Input Methods` section appears before `Keyboard Layouts`.
    bridge.with_state(|s| {
        s.fcitx5_available = true;
        s.fcitx5_ims = vec![
            MockFcitx5Im::new("keyboard-us", "us", "US", true),
            MockFcitx5Im::new("mozc", "", "あ", false),
            MockFcitx5Im::new("hangul", "", "한", false),
        ];
        s.apply_fcitx5_im("keyboard-us");
    });
    let fcitx_snap = bridge.with_state(|s| s.fcitx5_snapshot());
    let _ = mgr.deliver_event("fcitx5.changed", fcitx_snap);

    let panel_both = render_panel_some(mgr);
    let mut sections_both = Vec::new();
    collect_section_titles(&panel_both, &mut sections_both);
    assert_eq!(
        sections_both,
        vec!["Input Methods".to_owned(), "Keyboard Layouts".to_owned(),]
    );

    let mut rows_both = Vec::new();
    collect_menu_rows(&panel_both, &mut rows_both);
    assert_eq!(rows_both.len(), 6);

    let mozc_row = rows_both
        .iter()
        .find(|r| r.key.as_deref() == Some("kbd-fcitx5-row:mozc"));
    let mozc = match mozc_row {
        Some(r) => r,
        None => panic!("expected Mozc row in panel: {rows_both:?}"),
    };
    assert_eq!(mozc.label, "Mozc");
    assert_eq!(mozc.trailing_text.as_deref(), Some("あ"));
    assert!(!mozc.checked);

    // Clicking Mozc invokes `shell.fcitx5.set_im("mozc")` -> `ServiceDomain::Fcitx5` `"set_current_im"`.
    match &mozc.on_press {
        Some(action_ref) => dispatch_action_ref(mgr, action_ref),
        None => panic!("expected Mozc menu_row on_press"),
    }
    bridge.with_state(|s| {
        assert!(
            s.fcitx5_calls
                .iter()
                .any(|(m, p)| m == "set_current_im" && *p == json!("mozc")),
            "clicking Mozc must invoke fcitx5.set_im(\"mozc\"): {:?}",
            s.fcitx5_calls
        );
    });

    // Re-rendering panel shows Mozc checked with accent color.
    let panel_after_mozc = render_panel_some(mgr);
    let mut rows_after_mozc = Vec::new();
    collect_menu_rows(&panel_after_mozc, &mut rows_after_mozc);
    let mozc_after = rows_after_mozc
        .iter()
        .find(|r| r.key.as_deref() == Some("kbd-fcitx5-row:mozc"));
    match mozc_after {
        Some(r) => {
            assert!(r.checked);
            assert_eq!(r.color.as_deref(), Some("accent"));
        }
        None => panic!("expected Mozc row after selection"),
    }
}
#[test]
fn out_of_range_set_layout_preserves_checked_panel_row_when_layouts_populated() {
    let bridge = Arc::new(KeyboardMockBridge::new(
        KeyboardMockState::multi_layout_us_de_fr(),
    ));
    let mut mgr = load_manager(bridge);

    // Select valid layout 1 (DE).
    let set_de = ipc_ok(&mut mgr, EXT_ID, "set_layout", vec![json!(1)]);
    assert_eq!(set_de.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(set_de.get("active_index").and_then(Value::as_u64), Some(1));

    // Out-of-range IPC `set_layout 99` must NOT overwrite `active_index` or uncheck all panel rows.
    let set_oor = ipc_ok(&mut mgr, EXT_ID, "set_layout", vec![json!(99)]);
    assert_eq!(set_oor.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        set_oor.get("active_index").and_then(Value::as_u64),
        Some(1),
        "out-of-range set_layout must not optimistically clobber active_index when layouts are known"
    );

    let panel = render_panel_some(&mut mgr);
    let mut rows = Vec::new();
    collect_menu_rows(&panel, &mut rows);
    assert_eq!(rows.len(), 3);
    check_german_still_selected(&rows);

    assert_zero_runtime_errors(&mgr);
}

fn check_german_still_selected(rows: &[MenuRowSnapshot]) {
    assert!(!rows[0].checked);
    assert!(
        rows[1].checked,
        "German row must remain checked after out-of-range set_layout"
    );
    assert!(!rows[2].checked);
}

#[test]
fn close_panel_clears_return_label_for_subsequent_direct_open() {
    let bridge = Arc::new(KeyboardMockBridge::new(
        KeyboardMockState::multi_layout_us_de_fr(),
    ));
    let mut mgr = load_manager(bridge);
    let handle = mgr.extension_handle(EXT_ID).expect("extension handle");
    let escape = || {
        handle
            .try_dispatch_key_with_reveal(json!({ "key": "Escape" }))
            .expect("dispatch Escape")
            .0
    };

    let _ = render_panel_some(&mut mgr);
    dispatch_action_ok(
        &mut mgr,
        "opened_from",
        json!({ "id": "kylver.bar-overflow", "label": "More Bar Items" }),
    );
    assert!(
        !escape(),
        "Escape must yield to overflow return while return_label is set"
    );

    dispatch_action_ok(&mut mgr, "close_panel", Value::Null);
    let _ = render_panel_some(&mut mgr);
    assert!(
        escape(),
        "close_panel must clear stale return_label so subsequent direct open handles Escape"
    );

    dispatch_action_ok(
        &mut mgr,
        "opened_from",
        json!({ "id": "kylver.bar-overflow", "label": "More Bar Items" }),
    );
    let _ = render_bar_some(&mut mgr, &monitor_ctx("DP-1", false, true));
    let _ = render_bar_some(&mut mgr, &monitor_ctx("DP-1", false, false));
    let _ = render_panel_some(&mut mgr);
    assert!(
        escape(),
        "external dismiss must clear stale return_label so subsequent direct open handles Escape"
    );

    assert_zero_runtime_errors(&mgr);
}
