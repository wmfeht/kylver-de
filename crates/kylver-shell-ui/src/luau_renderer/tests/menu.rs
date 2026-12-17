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
