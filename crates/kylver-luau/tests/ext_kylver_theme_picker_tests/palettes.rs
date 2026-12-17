// SPDX-License-Identifier: MIT

use super::*;

fn bar_monitor(vertical: bool) -> MonitorCtx {
    MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        vertical,
        ..MonitorCtx::default()
    }
}

#[test]
fn bar_widget_horizontal_vertical_and_ipc_targets() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));

    let horiz_ctx = bar_monitor(false);
    let vert_ctx = bar_monitor(true);

    for (monitor_ctx, expect_vertical) in [(&horiz_ctx, false), (&vert_ctx, true)] {
        let Some(node) = mgr.render_bar("kylver.theme-picker", monitor_ctx) else {
            panic!("render_bar must return a ViewNode");
        };
        assert_bar_widget(&node, expect_vertical);
        assert_eq!(bar_background(&node), Some("#1a1b26"));
        assert_box_color(&node, "theme-picker-bar-swatch-accent", "#7aa2f7");
        assert_box_color(&node, "theme-picker-bar-swatch-fg", "#c0caf5");
    }

    check_ipc_targets(&mut mgr, &bridge);
}

fn assert_bar_widget(node: &ViewNode, expect_vertical: bool) {
    let props = match (node, expect_vertical) {
        (ViewNode::Row { props, .. }, false) | (ViewNode::Col { props, .. }, true) => props,
        (other, _) => panic!(
            "expected {} container for render_bar (vertical={expect_vertical}), got {other:?}",
            if expect_vertical { "Col" } else { "Row" }
        ),
    };
    assert_eq!(props.events.key.as_deref(), Some("theme-picker-bar-widget"));
    assert_eq!(
        props.events.tooltip.as_deref(),
        Some("Theme Picker — Tokyo Night, active")
    );
    assert!(props.events.on_press.is_some());

    match find_node_by_key(node, "theme-picker-bar-icon") {
        Some(ViewNode::Icon {
            source: IconSource::Named(name),
            ..
        }) => assert_eq!(name, "palette"),
        other => panic!("expected palette icon in bar widget, got {other:?}"),
    }
}

fn check_ipc_targets(mgr: &mut ExtensionManager, bridge: &ThemeMockBridge) {
    for target in ["kylver.theme-picker", "theme-picker"] {
        bridge.clear_records();
        let open_res = match mgr.on_ipc(target, "open", vec![json!({ "filter": "tokyo" })]) {
            Ok(v) => v,
            Err(err) => panic!("IPC open on '{target}' failed: {err}"),
        };
        assert_eq!(open_res["ok"], json!(true));
        assert!(bridge.ui_commands().iter().any(|cmd| {
            matches!(
                cmd,
                UiCommand::OpenModal { modal_id, .. } if modal_id == "kylver.theme-picker"
            )
        }));

        let status_res = ipc_status(mgr, target);
        assert_eq!(status_res["ok"], json!(true));
        assert_eq!(status_res["count"], json!(5));

        bridge.clear_records();
        let close_res = match mgr.on_ipc(target, "close", Vec::new()) {
            Ok(v) => v,
            Err(err) => panic!("IPC close on '{target}' failed: {err}"),
        };
        assert_eq!(close_res["ok"], json!(true));
        assert_closed(bridge, "ipc");
    }
}

#[track_caller]
fn bar_background(node: &ViewNode) -> Option<&str> {
    match find_node_by_key(node, "theme-picker-bar-swatch") {
        Some(ViewNode::Row { props, .. }) => props.style.bg.as_deref(),
        other => panic!("expected bar swatch Row, got {other:?}"),
    }
}

#[track_caller]
fn assert_box_color(node: &ViewNode, key: &str, expected: &str) {
    match find_node_by_key(node, key) {
        Some(ViewNode::Box { props, .. }) => {
            assert_eq!(
                props.style.bg.as_deref(),
                Some(expected),
                "color mismatch for {key}"
            );
        }
        other => panic!("expected Box '{key}', got {other:?}"),
    }
}

fn dark_theme() -> Value {
    let mut theme = tokyo_night();
    theme["palette"] = json!({
        "background": "#1a1b26",
        "dark_background": "#16161e",
        "darker_background": "#101118",
        "lighter_background": "#292e42",
        "foreground": "#c0caf5",
        "accent": "#7aa2f7",
        "selection": "#33467c",
        "muted": "#8890b0",
        "red": "#f7768e",
        "orange": "#ee927a",
        "yellow": "#e0af68",
        "green": "#9ece6a",
        "cyan": "#8ab6b8",
        "blue": "#7aa2f7",
        "magenta": "#b68cc4"
    });
    theme
}

fn palette_themes() -> Vec<Value> {
    vec![
        dark_theme(),
        json!({
            "slug": "kylver-light",
            "name": "Kylver Light",
            "dir": "",
            "is_user": false,
            "is_stock": true,
            "deletable": false,
            "is_active": false,
            "is_light": true,
            "preview_path": null,
            "preview_file_size": null,
            "thumbnail_path": null,
            "background_count": 0,
            "palette": {
                "background": "#f5f7fa",
                "dark_background": "#e1e5eb",
                "darker_background": "#ced4de",
                "lighter_background": "#ffffff",
                "foreground": "#1e293b",
                "accent": "#2563eb",
                "selection": "#bcccf5",
                "muted": "#64748b",
                "red": "#dc2626",
                "orange": "#d25814",
                "yellow": "#ca8a04",
                "green": "#16a34a",
                "cyan": "#1e80a2",
                "blue": "#2563eb",
                "magenta": "#7d458c"
            }
        }),
        json!({
            "slug": "my-sunset",
            "name": "My Sunset",
            "dir": "/home/tester/.config/kylver/themes",
            "is_user": true,
            "is_stock": false,
            "deletable": true,
            "is_active": false,
            "is_light": false,
            "preview_path": null,
            "preview_file_size": null,
            "thumbnail_path": null,
            "background_count": 0,
            "palette": {
                "background": "#1c1418",
                "dark_background": "#150f12",
                "darker_background": "#100b0d",
                "lighter_background": "#2f2229",
                "foreground": "#f5e6d3",
                "accent": "#e87a5d",
                "selection": "#55322b",
                "muted": "#a88f86",
                "red": "#e05a6d",
                "orange": "#ea8b54",
                "yellow": "#f2c14e",
                "green": "#7bc47f",
                "cyan": "#b49e6d",
                "blue": "#e87a5d",
                "magenta": "#e46b65"
            }
        }),
    ]
}

#[test]
fn printable_navigation_letters_start_filters_and_enter_applies_the_indicated_theme() {
    let bridge = Arc::new(ThemeMockBridge::new(palette_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();
    open_theme_picker(&mut mgr, &ctx);
    type_filter(&mut mgr, &["h"]);
    assert_eq!(ipc_status(&mut mgr, "theme-picker")["filter"], "h");
    press(&mut mgr, "ArrowRight");
    assert_selected(&mut mgr, "kylver-light");
    press(&mut mgr, "Escape");
    press(&mut mgr, "Home");

    type_filter(&mut mgr, &["l", "i", "g", "h", "t"]);
    let status = ipc_status(&mut mgr, "theme-picker");
    assert_eq!(status["filter"], "light");
    assert_eq!(status["filtered"], 1);
    assert_eq!(status["selected_slug"], "kylver-light");
    let tree = render_theme_modal(&mut mgr, &ctx);
    assert!(find_node_by_key(&tree, "theme-card:kylver-light").is_some());
    assert!(find_node_by_key(&tree, "theme-card:tokyo-night").is_none());
    press(&mut mgr, "Enter");
    assert_eq!(
        bridge.theme_calls("apply"),
        vec![status["selected_slug"].clone()]
    );
    assert_closed(&bridge, "apply");
}

#[test]
fn theme_cards_and_bar_swatch_reflect_exact_dark_light_and_custom_palettes() {
    let bridge = Arc::new(ThemeMockBridge::new(palette_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();
    let bar_ctx = bar_monitor(false);

    open_theme_picker(&mut mgr, &ctx);
    let tree = render_theme_modal(&mut mgr, &ctx);

    assert_card_palettes(&tree);

    // Live-previewing the light theme updates the bar swatch preview to Kylver Light's palette.
    press(&mut mgr, "ArrowRight");
    let bar_light = mgr
        .render_bar("kylver.theme-picker", &bar_ctx)
        .expect("bar node during light preview");
    assert_eq!(bar_background(&bar_light), Some("#f5f7fa"));
    assert_box_color(&bar_light, "theme-picker-bar-swatch-accent", "#2563eb");
    assert_box_color(&bar_light, "theme-picker-bar-swatch-fg", "#1e293b");

    // Stepping to custom user theme updates bar swatch to My Sunset; Escape reverts to Tokyo Night.
    press(&mut mgr, "ArrowRight");
    let bar_custom = mgr
        .render_bar("kylver.theme-picker", &bar_ctx)
        .expect("bar node during custom preview");
    assert_eq!(bar_background(&bar_custom), Some("#1c1418"));
    assert_box_color(&bar_custom, "theme-picker-bar-swatch-accent", "#e87a5d");

    press(&mut mgr, "Escape");
    let bar_reverted = mgr
        .render_bar("kylver.theme-picker", &bar_ctx)
        .expect("bar node after revert");
    assert_eq!(bar_background(&bar_reverted), Some("#1a1b26"));
}

fn assert_card_palettes(tree: &ViewNode) {
    let expected_cards = [
        (
            "tokyo-night",
            "#1a1b26",
            "#c0caf5",
            [
                "#1a1b26", "#292e42", "#c0caf5", "#7aa2f7", "#f7768e", "#e0af68", "#9ece6a",
                "#8ab6b8", "#b68cc4",
            ],
        ),
        (
            "kylver-light",
            "#f5f7fa",
            "#1e293b",
            [
                "#f5f7fa", "#ffffff", "#1e293b", "#2563eb", "#dc2626", "#ca8a04", "#16a34a",
                "#1e80a2", "#7d458c",
            ],
        ),
        (
            "my-sunset",
            "#1c1418",
            "#f5e6d3",
            [
                "#1c1418", "#2f2229", "#f5e6d3", "#e87a5d", "#e05a6d", "#f2c14e", "#7bc47f",
                "#b49e6d", "#e46b65",
            ],
        ),
    ];

    for (slug, exp_bg, exp_fg, exp_swatches) in expected_cards {
        assert_footer(tree, slug, exp_bg, exp_fg);
        assert_swatches(tree, slug, exp_swatches);
    }
}

fn assert_footer(tree: &ViewNode, slug: &str, exp_bg: &str, exp_fg: &str) {
    let footer_key = format!("theme-footer:{slug}");
    match find_node_by_key(tree, &footer_key) {
        Some(ViewNode::Col { props, .. }) => {
            assert_eq!(
                props.style.bg.as_deref(),
                Some(exp_bg),
                "footer bg mismatch for {slug}"
            );
        }
        other => panic!("expected footer Col '{footer_key}', got {other:?}"),
    }

    let name_key = format!("theme-name:{slug}");
    match find_node_by_key(tree, &name_key) {
        Some(ViewNode::Text { props, .. }) => {
            assert_eq!(
                props.style.color.as_deref(),
                Some(exp_fg),
                "theme name fg mismatch for {slug}"
            );
        }
        other => panic!("expected theme name Text '{name_key}', got {other:?}"),
    }
}

fn assert_swatches(tree: &ViewNode, slug: &str, exp_swatches: [&str; 9]) {
    for (i, exp_hex) in exp_swatches.iter().enumerate() {
        let swatch_key = format!("theme-swatch:{slug}:{}", i + 1);
        match find_node_by_key(tree, &swatch_key) {
            Some(ViewNode::Box { props, .. }) => {
                assert_eq!(
                    props.style.bg.as_deref(),
                    Some(*exp_hex),
                    "swatch {swatch_key} bg mismatch"
                );
                assert!(
                    props.style.border_color.is_some(),
                    "swatch {swatch_key} must carry a contrast border"
                );
            }
            other => panic!("expected swatch Box '{swatch_key}', got {other:?}"),
        }
    }
}

fn malformed_themes() -> Vec<Value> {
    vec![
        json!({
            "slug": "bad-dark",
            "name": "Bad Dark",
            "dir": "",
            "is_user": true,
            "is_stock": false,
            "deletable": true,
            "is_active": true,
            "is_light": false,
            "preview_path": "/usr/share/kylver/themes/bad-dark/bg.png",
            "preview_file_size": 100_000,
            "thumbnail_path": "/cache/thumbs/bad-dark.jpg",
            "background_count": 1,
            "palette": {
                "background": "   ",
                "foreground": "not-a-hex",
                "accent": "#zzzzzz",
                "lighter_background": "#12345",
                "red": "#€",
                "yellow": "rgb(1,2,3)",
                "green": "  #9ece6a  "
            }
        }),
        json!({
            "slug": "bad-light",
            "name": "Bad Light",
            "dir": "",
            "is_user": true,
            "is_stock": false,
            "deletable": true,
            "is_active": false,
            "is_light": true,
            "preview_path": null,
            "preview_file_size": null,
            "thumbnail_path": null,
            "background_count": 0,
            "palette": {
                "background": "#😀",
                "foreground": "   ",
                "accent": "bad"
            }
        }),
    ]
}

#[test]
fn malformed_and_missing_palette_strings_fall_back_cleanly_for_dark_and_light_themes() {
    let bridge = Arc::new(ThemeMockBridge::new(malformed_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();
    let bar_ctx = bar_monitor(false);

    open_theme_picker(&mut mgr, &ctx);
    let tree = render_theme_modal(&mut mgr, &ctx);

    // Dark theme malformed fields fall back to distinct dark defaults; trimmed valid hex is preserved.
    assert_footer(&tree, "bad-dark", "#1a1b26", "#c0caf5");
    match find_node_by_key(&tree, "theme-img:bad-dark") {
        Some(ViewNode::Image { placeholder_bg, .. }) => {
            assert_eq!(placeholder_bg.as_deref(), Some("#1a1b26"));
        }
        other => panic!("expected bad-dark Image, got {other:?}"),
    }
    // Swatch 7 is `green` which had valid surrounding-whitespace hex "  #9ece6a  " -> trimmed "#9ece6a".
    assert_box_color(&tree, "theme-swatch:bad-dark:7", "#9ece6a");

    // Light theme malformed/missing fields fall back to distinct light defaults (never dark defaults).
    assert_footer(&tree, "bad-light", "#f5f7fa", "#1f2937");
    assert_box_color(&tree, "theme-swatch:bad-light:4", "#2563eb");

    // Bar swatch falls back cleanly to distinct dark/light defaults too.
    let bar_dark = mgr
        .render_bar("kylver.theme-picker", &bar_ctx)
        .expect("bar node for bad-dark");
    assert_eq!(bar_background(&bar_dark), Some("#1a1b26"));
    assert_box_color(&bar_dark, "theme-picker-bar-swatch-fg", "#c0caf5");

    press(&mut mgr, "ArrowRight");
    let bar_light = mgr
        .render_bar("kylver.theme-picker", &bar_ctx)
        .expect("bar node for bad-light preview");
    assert_eq!(bar_background(&bar_light), Some("#f5f7fa"));
    assert_box_color(&bar_light, "theme-picker-bar-swatch-fg", "#1f2937");
}
