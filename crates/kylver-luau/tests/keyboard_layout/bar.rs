// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn auto_hide_single_layout_and_always_show_override() {
    let bridge = Arc::new(KeyboardMockBridge::new(
        KeyboardMockState::single_layout_us(),
    ));
    let mut mgr = load_manager(bridge);
    let ctx = monitor_ctx("DP-1", false, false);

    // 1. Single XKB layout + Fcitx5 unavailable -> auto-hide (None).
    assert!(
        mgr.render_bar(EXT_ID, &ctx).is_none(),
        "single-layout setup without Fcitx5 must auto-hide by default"
    );

    // 2. Fcitx5 available with only 1 IM -> still auto-hidden.
    let _ = mgr.deliver_event(
        "fcitx5.changed",
        json!({
            "available": true,
            "active_im": "keyboard-us",
            "short_label": "US",
            "is_ime_active": false,
            "input_methods": [
                { "name": "keyboard-us", "layout": "us", "short_label": "US", "is_keyboard": true }
            ]
        }),
    );
    assert!(
        mgr.render_bar(EXT_ID, &ctx).is_none(),
        "single-layout setup with only 1 Fcitx5 IM must remain hidden"
    );

    // 3. Enabling `always_show = true` makes the single-layout indicator visible.
    config_changed_ok(&mut mgr, json!({ "always_show": true }));
    let bar = render_bar_some(&mut mgr, &ctx);
    match &bar {
        ViewNode::BarIconButton { label, color, .. } => {
            assert_eq!(label.as_deref(), Some("US"));
            assert_eq!(color.as_deref(), Some("bar.fg"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // 4. Disabling `always_show` hides it again.
    config_changed_ok(&mut mgr, json!({ "always_show": false }));
    assert!(mgr.render_bar(EXT_ID, &ctx).is_none());

    // 5. Adding a second Fcitx5 IM unhides even with a single XKB layout.
    let _ = mgr.deliver_event(
        "fcitx5.changed",
        json!({
            "available": true,
            "active_im": "keyboard-us",
            "short_label": "US",
            "is_ime_active": false,
            "input_methods": [
                { "name": "keyboard-us", "layout": "us", "short_label": "US", "is_keyboard": true },
                { "name": "mozc", "layout": "", "short_label": "あ", "is_keyboard": false }
            ]
        }),
    );
    let visible_bar = render_bar_some(&mut mgr, &ctx);
    match &visible_bar {
        ViewNode::BarIconButton { label, .. } => {
            assert_eq!(label.as_deref(), Some("US"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    assert_zero_runtime_errors(&mgr);
}

#[test]
fn multi_layout_xkb_live_updates_fallback_codes_and_orientations() {
    let bridge = Arc::new(KeyboardMockBridge::new(
        KeyboardMockState::multi_layout_us_de_fr(),
    ));
    let mut mgr = load_manager(bridge);
    let horiz_ctx = monitor_ctx("DP-1", false, false);
    let vert_ctx = monitor_ctx("DP-1", true, false);

    check_us_to_german_update(&mut mgr, &horiz_ctx);

    // Fallback short-code normalization when `active_short_code` is empty (Japanese -> JP).
    let _ = mgr.deliver_event(
        "compositor.keyboard_layout_changed",
        json!({
            "active_index": 2,
            "active_name": "Japanese",
            "active_short_code": "",
            "layouts": [
                { "index": 0, "code": "", "variant": "", "name": "English (US)", "short_code": "" },
                { "index": 1, "code": "", "variant": "", "name": "French", "short_code": "" },
                { "index": 2, "code": "", "variant": "", "name": "Japanese", "short_code": "" }
            ]
        }),
    );
    let bar_jp = render_bar_some(&mut mgr, &horiz_ctx);
    match &bar_jp {
        ViewNode::BarIconButton { label, .. } => {
            assert_eq!(label.as_deref(), Some("JP"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Fallback `snap.xkb` via `compositor.changed` updates cleanly to FR.
    let _ = mgr.deliver_event(
        "compositor.changed",
        json!({
            "xkb": {
                "active_index": 1,
                "active_name": "French",
                "active_short_code": "",
                "layouts": [
                    { "index": 0, "code": "us", "variant": "", "name": "English (US)", "short_code": "US" },
                    { "index": 1, "code": "fr", "variant": "", "name": "French", "short_code": "FR" }
                ]
            }
        }),
    );

    // Vertical orientation renders compact dimensions and font_size = 10.
    let bar_vert = render_bar_some(&mut mgr, &vert_ctx);
    match &bar_vert {
        ViewNode::BarIconButton { props, label, .. } => {
            assert_eq!(label.as_deref(), Some("FR"));
            assert_eq!(props.style.font_size, Some(10.0));
            assert_eq!(props.style.height, Some(24.0));
            assert_eq!(props.style.width, Some(30.0));
        }
        other => panic!("expected vertical BarIconButton, got {other:?}"),
    }

    assert_zero_runtime_errors(&mgr);
}

fn check_us_to_german_update(mgr: &mut ExtensionManager, horiz_ctx: &MonitorCtx) {
    // Initial render shows US with descriptive tooltip.
    let bar_us = render_bar_some(mgr, horiz_ctx);
    match &bar_us {
        ViewNode::BarIconButton {
            props,
            label,
            color,
            ..
        } => {
            assert_eq!(label.as_deref(), Some("US"));
            assert_eq!(color.as_deref(), Some("bar.fg"));
            let tooltip = props.events.tooltip.as_deref().unwrap_or("");
            assert!(
                tooltip.contains("English (US)") && tooltip.contains("Click to cycle"),
                "unexpected tooltip: {tooltip}"
            );
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Live `compositor.keyboard_layout_changed` switches directly to DE.
    let touched = mgr.deliver_event(
        "compositor.keyboard_layout_changed",
        json!({
            "active_index": 1,
            "active_name": "German",
            "active_short_code": "DE",
            "layouts": [
                { "index": 0, "code": "us", "variant": "", "name": "English (US)", "short_code": "US" },
                { "index": 1, "code": "de", "variant": "nodeadkeys", "name": "German", "short_code": "DE" },
                { "index": 2, "code": "fr", "variant": "", "name": "French", "short_code": "FR" }
            ]
        }),
    );
    assert!(
        touched.iter().any(|id| id == EXT_ID),
        "compositor.keyboard_layout_changed must notify {EXT_ID}"
    );

    let bar_de = render_bar_some(mgr, horiz_ctx);
    match &bar_de {
        ViewNode::BarIconButton {
            props,
            label,
            color,
            ..
        } => {
            assert_eq!(label.as_deref(), Some("DE"));
            assert_eq!(color.as_deref(), Some("bar.fg"));
            let tooltip = props.events.tooltip.as_deref().unwrap_or("");
            assert!(tooltip.contains("German"), "unexpected tooltip: {tooltip}");
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }
}
#[test]
fn fcitx5_ime_precedence_accent_tint_and_fallback_to_xkb() {
    let mut state = KeyboardMockState::multi_layout_us_de_fr();
    state.xkb_active_index = 1; // DE active underneath
    state.fcitx5_available = true;
    state.fcitx5_ims = vec![
        MockFcitx5Im::new("keyboard-us", "us", "US", true),
        MockFcitx5Im::new("mozc", "", "あ", false),
        MockFcitx5Im::new("hangul", "", "한", false),
        MockFcitx5Im::new("pinyin", "", "拼", false),
        MockFcitx5Im::new("chewing", "", "注", false),
    ];
    state.apply_fcitx5_im("mozc");

    let bridge = Arc::new(KeyboardMockBridge::new(state));
    let mut mgr = load_manager(bridge);
    let ctx = monitor_ctx("DP-1", false, false);

    // 1. Mozc active -> "あ" with accent tint.
    let bar_mozc = render_bar_some(&mut mgr, &ctx);
    match &bar_mozc {
        ViewNode::BarIconButton {
            props,
            label,
            color,
            ..
        } => {
            assert_eq!(label.as_deref(), Some("あ"));
            assert_eq!(color.as_deref(), Some("accent"));
            let tooltip = props.events.tooltip.as_deref().unwrap_or("");
            assert!(tooltip.contains("Mozc"), "expected Mozc tooltip: {tooltip}");
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    check_ime_glyph_changes(&mut mgr, &ctx);

    // 5. Switching to raw keyboard IM (`is_ime_active = false`) falls back to XKB (`DE`) with `bar.fg`.
    let _ = mgr.deliver_event(
        "fcitx5.changed",
        json!({
            "available": true,
            "active_im": "keyboard-us",
            "short_label": "US",
            "is_ime_active": false
        }),
    );
    match render_bar_some(&mut mgr, &ctx) {
        ViewNode::BarIconButton { label, color, .. } => {
            assert_eq!(label.as_deref(), Some("DE"));
            assert_eq!(color.as_deref(), Some("bar.fg"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    assert_zero_runtime_errors(&mgr);
}

fn check_ime_glyph_changes(mgr: &mut ExtensionManager, ctx: &MonitorCtx) {
    // 2. Hangul -> "한" with accent tint.
    let _ = mgr.deliver_event(
        "fcitx5.changed",
        json!({
            "available": true,
            "active_im": "hangul",
            "short_label": "한",
            "is_ime_active": true
        }),
    );
    match render_bar_some(mgr, ctx) {
        ViewNode::BarIconButton { label, color, .. } => {
            assert_eq!(label.as_deref(), Some("한"));
            assert_eq!(color.as_deref(), Some("accent"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // 3. Pinyin (even with empty short_label -> falls back to built-in glyph "拼") with accent tint.
    let _ = mgr.deliver_event(
        "fcitx5.changed",
        json!({
            "available": true,
            "active_im": "pinyin",
            "short_label": "",
            "is_ime_active": true
        }),
    );
    match render_bar_some(mgr, ctx) {
        ViewNode::BarIconButton { label, color, .. } => {
            assert_eq!(label.as_deref(), Some("拼"));
            assert_eq!(color.as_deref(), Some("accent"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // 4. Chewing -> "注" with accent tint.
    let _ = mgr.deliver_event(
        "fcitx5.changed",
        json!({
            "available": true,
            "active_im": "chewing",
            "short_label": "注",
            "is_ime_active": true
        }),
    );
    match render_bar_some(mgr, ctx) {
        ViewNode::BarIconButton { label, color, .. } => {
            assert_eq!(label.as_deref(), Some("注"));
            assert_eq!(color.as_deref(), Some("accent"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }
}
