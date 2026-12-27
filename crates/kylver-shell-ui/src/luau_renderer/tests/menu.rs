// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn menu_shortcut_without_a_checked_state_uses_the_full_row() {
    let back = serde_json::from_value(json!({
        "node": "menu_row", "label": "‹ Back", "trailing_text": "Settings"
    }))
    .expect("plain menu row");
    let state = TestRuntimeState {
        tree: Some(back),
        ..Default::default()
    };
    let mut rt = CpuPanelRuntime::new("menu", state, render_audio, (300.0, 40.0), 1.0)
        .expect("menu runtime");
    rt.step_frame(0.0, Default::default()).expect("layout");
    let elements = rt.runtime().elements();
    let text_rect = |name| {
        elements
            .iter()
            .find(|el| el.text.as_deref() == Some(name))
            .expect("menu text")
            .rect
    };
    let [x, _, w, _] = text_rect("Settings");
    let left = text_rect("‹ Back")[0];
    let right = 300.0 - x - w;
    assert!((left - right).abs() < 0.5, "insets: {left} vs {right}");
}

fn render_menu_row(row: ViewNode) -> Vec<rune::ElementInfo> {
    let state = TestRuntimeState {
        tree: Some(row),
        ..Default::default()
    };
    let mut rt = CpuPanelRuntime::new("menu", state, render_audio, (300.0, 48.0), 1.0)
        .expect("menu runtime");
    rt.step_frame(0.0, Default::default()).expect("layout");
    rt.runtime().elements()
}

#[test]
fn checked_detailed_row_with_empty_subtitle_omits_accent_bar() {
    let empty_sub = serde_json::from_value(json!({
        "node": "menu_row",
        "label": "Spotify",
        "subtitle": "",
        "checked": true
    }))
    .expect("checked row with empty subtitle");
    let elements = render_menu_row(empty_sub);
    assert!(
        !elements.iter().any(|el| (el.rect[2] - 3.0).abs() < 0.5),
        "empty subtitle must not render a 3px accent bar: {elements:?}"
    );
    let label = elements
        .iter()
        .find(|el| el.text.as_deref() == Some("Spotify"))
        .expect("row label");
    assert!(
        (label.rect[0] - 10.0).abs() < 0.5,
        "empty subtitle must keep full 10px left inset, got {}",
        label.rect[0]
    );

    let with_sub = serde_json::from_value(json!({
        "node": "menu_row",
        "label": "Spotify",
        "subtitle": "Midnight City",
        "checked": true
    }))
    .expect("checked row with subtitle");
    let with_sub_elements = render_menu_row(with_sub);
    assert!(
        with_sub_elements
            .iter()
            .any(|el| (el.rect[2] - 3.0).abs() < 0.5),
        "non-empty subtitle must render the 3px accent bar"
    );
}
