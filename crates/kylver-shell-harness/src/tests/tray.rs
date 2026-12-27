// SPDX-License-Identifier: MIT

use super::*;

const CHEVRON: &str = "luau-bar:kylver.tray:tray-chevron";
const ITEM: &str = "luau-bar:kylver.tray:tray-item:";

fn bar(edge: BarEdge, height: f32) -> HeadlessHarness {
    HeadlessHarness::new(config(edge, height)).expect("tray bar")
}

fn config(edge: BarEdge, height: f32) -> HarnessConfig {
    HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Stress),
        bar_mode: BarMode::LuauStatusBar,
        viewport_size: (1280.0, height),
        edge: Some(edge),
        embedded_fonts: true,
        extensions_dir: Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")),
        ..HarnessConfig::default()
    }
}

fn hover(harness: &mut HeadlessHarness, key: &str) {
    let (x, y) = harness.runtime.find(key).expect("hover target");
    harness.runtime.pointer_move(x, y);
    harness.advance(Duration::from_millis(500));
}

fn keys(harness: &HeadlessHarness, prefix: &str) -> Vec<String> {
    harness
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .filter_map(|el| el.key)
        .filter(|key| key.contains(prefix))
        .collect()
}

fn same_app() -> HeadlessHarness {
    let mut harness = bar(BarEdge::Top, 720.0);
    harness.trigger_event(
        "tray.changed",
        serde_json::json!({"items": [
            {"id":"same", "service_key":":1.1/sni", "title":"A"},
            {"id":"same", "service_key":":1.2/sni", "title":"Much longer B title"}
        ]}),
    );
    hover(&mut harness, CHEVRON);
    harness
}

#[test]
fn each_instance_shows_its_own_tooltip() {
    let mut harness = same_app();
    let items = keys(&harness, ITEM);
    assert_eq!(items.len(), 2);
    for (key, title) in items.iter().zip(["A", "Much longer B title"]) {
        hover(&mut harness, key);
        assert!(
            harness
                .elements()
                .iter()
                .any(|el| el.text.as_deref() == Some(title)),
            "missing tooltip {title} for {key}"
        );
    }
    assert_ne!(items[0], items[1]);
}

fn assert_names(harness: &HeadlessHarness, names: &[&str]) {
    let tree = harness.runtime.accessibility_tree();
    for &name in names {
        assert!(
            tree.nodes
                .iter()
                .any(|(_, node)| node.label() == Some(name)),
            "missing accessible name {name}"
        );
    }
}

#[test]
fn manager_names_instances_but_changes_preferences_for_the_app() {
    let mut harness = same_app();
    assert!(harness.click_key(CHEVRON));
    harness.advance(Duration::from_millis(500));
    assert_names(&harness, &["A", "Much longer B title", "Hide A from tray"]);
    let buttons = keys(&harness, "tray-manage-hide:");
    assert_eq!(buttons.len(), 2);
    assert_ne!(buttons[0], buttons[1]);
    assert!(harness.click_key(&buttons[0]));
    harness.advance(Duration::from_millis(500));
    assert!(keys(&harness, ITEM).is_empty());
    assert_names(
        &harness,
        &["Show A in tray", "Show Much longer B title in tray"],
    );
    let pins = keys(&harness, "tray-manage-pin:");
    assert_ne!(pins[0], pins[1]);
    assert!(harness.click_key(&pins[1]));
    harness.advance(Duration::from_millis(500));
    assert_names(
        &harness,
        &["Unpin A from bar", "Unpin Much longer B title from bar"],
    );
    assert_eq!(keys(&harness, ITEM).len(), 2);
}

#[test]
fn hidden_app_keeps_a_legible_restore_button() {
    let mut harness = bar(BarEdge::Top, 720.0);
    assert!(harness.click_key(CHEVRON));
    harness.advance(Duration::from_millis(500));
    let restore = &keys(&harness, "tray-manage-hide:")[0];
    assert!(harness.click_key(restore));
    harness.runtime.pointer_move(100.0, 650.0);
    harness.advance(Duration::from_millis(500));
    let [x, y, w, h] = harness.element_rect(restore).expect("restore button");
    let (left, top) = (x.ceil() as u32, y.ceil() as u32);
    let png = harness.render_software_png().expect("render panel");
    let image = image::load_from_memory(&png).expect("decode PNG").to_rgb8();
    let pixel = |x, y| {
        let [r, g, b] = image.get_pixel(x, y).0;
        kylver_tokens::Rgba::from_rgb8(r, g, b)
    };
    let bg = pixel(left + 2, top + 2);
    let mut contrast = 0.0_f32;
    for row in top..(y + h) as u32 {
        for col in left..(x + w) as u32 {
            contrast = contrast.max(pixel(col, row).contrast_ratio(bg));
        }
    }
    assert!(contrast >= 3.0, "restore contrast {contrast}:1");
    assert_names(&harness, &["Show Discord in tray", "Pin Discord to bar"]);
}

#[test]
fn vertical_drawer_leaves_the_workspace_strip_and_clock_neighbors_intact() {
    for edge in [BarEdge::Left, BarEdge::Right] {
        let mut harness = bar(edge, 720.0);
        let heights = |h: &HeadlessHarness| {
            ["workspaces", "media", "clock", "indicators"].map(|id| {
                h.element_rect(&format!("luau-bar-anchor:kylver.{id}"))
                    .expect("bar anchor")[3]
            })
        };
        let closed = heights(&harness);
        hover(&mut harness, CHEVRON);
        assert_eq!(heights(&harness), closed, "{edge:?}");
        assert!(harness.click_key("luau-bar:kylver.workspaces:ws-8"));
        assert_eq!(harness.telemetry()["active_workspace"], 8);
    }
}

#[test]
fn scrolling_the_chevron_reaches_all_six_live_targets() {
    let mut harness = bar(BarEdge::Left, 900.0);
    let (x, y) = harness.runtime.find(CHEVRON).expect("chevron");
    hover(&mut harness, CHEVRON);
    let mut visited = HashSet::new();
    for _ in 0..6 {
        for key in keys(&harness, ITEM) {
            hover(&mut harness, &key);
            let state = harness.telemetry();
            let tip = state["dispatched_actions"]
                .as_array()
                .expect("actions")
                .iter()
                .rev()
                .find(|a| a["kind"] == "ShowTooltip")
                .expect("item tooltip");
            assert_eq!(tip["owner"], key);
            visited.insert(tip["text"].as_str().expect("app title").to_owned());
        }
        if visited.len() == 6 {
            break;
        }
        harness.scroll_point(x, y, 0.0, -15.0);
        harness.advance(Duration::from_millis(500));
    }
    assert_eq!(visited.len(), 6, "{visited:?}");
}

#[test]
fn short_bar_can_activate_overflow_from_the_manager() {
    let mut harness = bar(BarEdge::Right, 540.0);
    hover(&mut harness, CHEVRON);
    assert!(harness.click_key(CHEVRON));
    harness.advance(Duration::from_millis(500));
    let apps = keys(&harness, "tray-manage-app:");
    assert_eq!(apps.len(), 6);
    assert_names(&harness, &["Discord", "Dropbox"]);
    assert_eq!(harness.telemetry()["active_popout"], "kylver.tray");
    assert!(harness.click_key(&apps[5]));
    assert!(harness.telemetry()["active_popout"].is_null());
}

#[test]
fn sparse_short_bar_keeps_pins_and_all_drawer_items_at_larger_scales() {
    for (edge, scale, font) in [(BarEdge::Left, 1.0, 12.0), (BarEdge::Right, 1.5, 15.0)] {
        let mut cfg = config(edge, 540.0);
        cfg.only_extensions = Some(vec!["kylver.tray".into()]);
        cfg.bar_height_scale = Some(scale);
        let mut harness = HeadlessHarness::new(cfg).expect("tray only");
        harness.hub().set_text_size(font).expect("text size");
        harness.settle();
        assert!(harness.click_key(CHEVRON));
        harness.advance(Duration::from_millis(500));
        let pins = keys(&harness, "tray-manage-pin:");
        assert!(harness.click_key(&pins[0]));
        harness.press_key(Key::Escape);
        harness.runtime.pointer_move(600.0, 300.0);
        harness.advance(Duration::from_millis(500));
        let [_, y, _, h] = harness.element_rect(CHEVRON).expect("chevron");
        let items = keys(&harness, ITEM);
        assert_eq!(items.len(), 6, "{edge:?}");
        let discord = items.iter().find(|k| k.ends_with("/discord")).expect("pin");
        assert!(harness.element_rect(discord).expect("pin")[1] >= y + h);
        hover(&mut harness, discord);
        assert_names(&harness, &["Discord", "OBS Studio", "Dropbox"]);
    }
}

fn find_text_present(harness: &HeadlessHarness, needle: &str) -> bool {
    harness
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .any(|el| el.text.as_deref() == Some(needle))
}

fn open_dropbox_pause_one_hour(harness: &mut HeadlessHarness) {
    let expands = keys(harness, "tray-manage-expand:");
    let dropbox = expands
        .iter()
        .find(|k| k.ends_with("/dropbox"))
        .expect("dropbox expand button")
        .clone();
    assert!(harness.click_key(&dropbox));
    harness.advance(Duration::from_millis(200));
    harness.press_key(Key::Down);
    harness.press_key(Key::Right);
    harness.press_key(Key::Down);
    harness.advance(Duration::from_millis(200));
}

#[test]
fn nested_submenu_focus_return_and_footer_hints() {
    let mut harness = bar(BarEdge::Top, 720.0);
    assert!(harness.click_key(CHEVRON));
    harness.advance(Duration::from_millis(300));
    open_dropbox_pause_one_hour(&mut harness);

    assert!(find_text_present(&harness, "Open Dropbox folder"));
    assert!(find_text_present(&harness, "Pause syncing"));
    assert!(find_text_present(&harness, "30 minutes"));
    assert!(find_text_present(&harness, "1 hour"));
    assert!(find_text_present(&harness, "Until tomorrow"));
    assert!(find_text_present(&harness, "Esc"));
    assert!(find_text_present(&harness, "Dropbox"));

    // Esc returns one level from the duration submenu to Dropbox menu.
    harness.press_key(Key::Escape);
    harness.advance(Duration::from_millis(200));
    assert!(!find_text_present(&harness, "1 hour"));
    assert!(find_text_present(&harness, "Pause syncing"));
    assert!(find_text_present(&harness, "System Tray"));
    assert_eq!(harness.telemetry()["active_popout"], "kylver.tray");

    // Right re-enters submenu; Left returns one level cleanly.
    harness.press_key(Key::Right);
    harness.advance(Duration::from_millis(200));
    assert!(find_text_present(&harness, "1 hour"));
    harness.press_key(Key::Left);
    harness.advance(Duration::from_millis(200));
    assert!(!find_text_present(&harness, "1 hour"));
    assert!(find_text_present(&harness, "Pause syncing"));

    // Second Left collapses Dropbox back to System Tray root.
    harness.press_key(Key::Left);
    harness.advance(Duration::from_millis(200));
    assert!(!find_text_present(&harness, "Pause syncing"));
    assert!(find_text_present(&harness, "Close"));
    assert_eq!(harness.telemetry()["active_popout"], "kylver.tray");

    // Esc at root dismisses popout.
    harness.press_key(Key::Escape);
    harness.advance(Duration::from_millis(200));
    assert!(harness.telemetry()["active_popout"].is_null());
}

#[test]
fn overflow_tray_nested_menu_returns_to_more_bar_items_and_dismisses() {
    let mut cfg = config(BarEdge::Top, 720.0);
    cfg.viewport_size = (800.0, 720.0);
    let mut harness = HeadlessHarness::new(cfg).expect("overflow tray bar");
    harness.settle();
    assert!(harness.click_key("bar-overflow-btn"));
    harness.settle();
    assert_eq!(harness.telemetry()["active_popout"], "kylver.bar-overflow");

    assert!(harness.click_key("bar-overflow-item:kylver.tray"));
    harness.settle();
    assert_eq!(harness.telemetry()["active_popout"], "kylver.tray");
    assert!(
        harness
            .elements()
            .iter()
            .any(|el| el.key.as_deref() == Some("luau-panel-return-overflow"))
    );
    assert!(find_text_present(&harness, "More Bar Items"));

    open_dropbox_pause_one_hour(&mut harness);
    assert!(find_text_present(&harness, "1 hour"));

    harness.press_key(Key::Escape);
    harness.advance(Duration::from_millis(200));
    assert!(!find_text_present(&harness, "1 hour"));
    assert!(find_text_present(&harness, "Pause syncing"));

    harness.press_key(Key::Left);
    harness.advance(Duration::from_millis(200));
    assert!(!find_text_present(&harness, "Pause syncing"));
    assert_eq!(harness.telemetry()["active_popout"], "kylver.tray");
    assert!(find_text_present(&harness, "More Bar Items"));

    // Escape at root returns to More Bar Items, then Escape again closes.
    harness.press_key(Key::Escape);
    harness.settle();
    assert_eq!(harness.telemetry()["active_popout"], "kylver.bar-overflow");

    harness.press_key(Key::Escape);
    harness.settle();
    assert!(harness.telemetry()["active_popout"].is_null());
}

#[test]
fn short_output_keeps_footer_visible_and_scaled_text_fits() {
    for (height, font_size) in [(360.0, 12.0), (420.0, 15.0)] {
        let mut harness = bar(BarEdge::Top, height);
        harness.hub().set_text_size(font_size).expect("text size");
        harness.settle();
        assert!(harness.click_key(CHEVRON));
        harness.advance(Duration::from_millis(300));
        open_dropbox_pause_one_hour(&mut harness);

        let footer_key = keys(&harness, "tray-manage-footer")
            .into_iter()
            .find(|k| k.ends_with("tray-manage-footer"))
            .expect("footer row");
        let [_, fy, _, fh] = harness.element_rect(&footer_key).expect("footer rect");
        assert!(
            fy + fh <= height,
            "height={height} font={font_size}: footer bottom {} exceeds {height}",
            fy + fh
        );
    }
}

fn measure_max_contrast(png: &[u8], rect: [f32; 4]) -> f32 {
    let image = image::load_from_memory(png).expect("decode PNG").to_rgb8();
    let (x, y, w, h) = (
        rect[0].max(0.0).ceil() as u32,
        rect[1].max(0.0).ceil() as u32,
        rect[2].max(1.0) as u32,
        rect[3].max(1.0) as u32,
    );
    let x1 = (x + w).min(image.width().saturating_sub(1));
    let y1 = (y + h).min(image.height().saturating_sub(1));
    let pixel = |px, py| {
        let [r, g, b] = image.get_pixel(px, py).0;
        kylver_tokens::Rgba::from_rgb8(r, g, b)
    };
    let bg = pixel(x.min(x1), y.min(y1));
    let mut best = 0.0_f32;
    for row in y..=y1 {
        for col in x..=x1 {
            best = best.max(pixel(col, row).contrast_ratio(bg));
        }
    }
    best
}

struct SubmenuTheme {
    label: &'static str,
    toml: &'static str,
    sans: &'static str,
    mono: &'static str,
}

fn render_overflow_submenu(theme: &SubmenuTheme) -> (Vec<u8>, HeadlessHarness) {
    let mut cfg = config(BarEdge::Top, 720.0);
    cfg.viewport_size = (800.0, 720.0);
    cfg.embedded_fonts = false;
    let mut harness = HeadlessHarness::new(cfg).expect("overflow tray bar");
    harness
        .hub()
        .apply_theme_toml(theme.toml)
        .expect("apply theme");
    harness.runtime.set_font_families(theme.sans, theme.mono);
    harness.settle();
    assert!(harness.click_key("bar-overflow-btn"));
    harness.settle();
    assert!(harness.click_key("bar-overflow-item:kylver.tray"));
    harness.settle();
    open_dropbox_pause_one_hour(&mut harness);
    harness.runtime.pointer_move(10.0, 680.0);
    harness.advance(Duration::from_millis(250));
    harness.settle();
    let png = harness.render_software_png().expect("render submenu png");
    (png, harness)
}

fn text_width(harness: &HeadlessHarness, needle: &str) -> f32 {
    harness
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.text.as_deref() == Some(needle))
        .unwrap_or_else(|| panic!("missing text element `{needle}`"))
        .rect[2]
}

#[test]
fn inline_submenu_pointer_click_triggers_callback_and_closes_popup() {
    let mut harness = bar(BarEdge::Top, 720.0);
    assert!(harness.click_key(CHEVRON));
    harness.advance(Duration::from_millis(300));
    open_dropbox_pause_one_hour(&mut harness);

    let one_hour_key = keys(&harness, "tray-inline-menu-item:22")
        .into_iter()
        .find(|k| k.ends_with("tray-inline-menu-item:22"))
        .expect("1 hour leaf item");
    assert!(harness.click_key(&one_hour_key));
    harness.settle();

    let clicks = harness.hub().tray().take_offline_menu_clicks();
    assert_eq!(
        clicks.len(),
        1,
        "expected one DBusMenu click, got {clicks:?}"
    );
    assert_eq!(
        clicks[0].1, 22,
        "expected menu_id 22 (1 hour), got {clicks:?}"
    );
    assert!(
        clicks[0].0.contains("dropbox"),
        "expected dropbox target id, got {clicks:?}"
    );
    assert!(
        harness.telemetry()["active_popout"].is_null(),
        "popup must close after clicking inline leaf item"
    );
}

fn assert_aa_contrast(h: &HeadlessHarness, png: &[u8], (contains, ends): (&str, &str), name: &str) {
    let key = keys(h, contains)
        .into_iter()
        .find(|k| k.ends_with(ends))
        .unwrap_or_else(|| panic!("missing element `{contains}`..`{ends}`"));
    let rect = h.element_rect(&key).expect("element rect");
    let ratio = measure_max_contrast(png, rect);
    assert!(ratio >= 4.5, "{name}: contrast {ratio:.2}:1 < 4.5:1");
}

fn assert_submenu_style(label: &str, png: &[u8], h: &HeadlessHarness) {
    assert_aa_contrast(
        h,
        png,
        ("tray-manage-label:", "/dropbox"),
        &format!("{label} Dropbox label"),
    );
    assert_aa_contrast(
        h,
        png,
        ("tray-inline-menu-item:22", "tray-inline-menu-item:22"),
        &format!("{label} focused item"),
    );
    assert_aa_contrast(
        h,
        png,
        ("tray-manage-footer", "tray-manage-footer"),
        &format!("{label} footer hint"),
    );
    if let Some(dir) = std::env::var_os("KYLVER_SNAP_DIR").map(PathBuf::from) {
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join(format!("submenu-{label}.png")), png).expect("write png");
    }
}

#[test]
fn nested_submenu_renders_rounded_and_square_styles_with_aa_contrast() {
    let rounded = SubmenuTheme {
        label: "rounded",
        toml: "roundness = 1.0\n[typography]\nsans = \"Inter\"\nmono = \"JetBrainsMono Nerd Font\"\n",
        sans: "Inter",
        mono: "JetBrainsMono Nerd Font",
    };
    let square = SubmenuTheme {
        label: "square",
        toml: "roundness = 0.0\n[typography]\nsans = \"FiraCode Nerd Font Propo\"\nmono = \"FiraCode Nerd Font Propo\"\n",
        sans: "FiraCode Nerd Font Propo",
        mono: "FiraCode Nerd Font Propo",
    };

    let (rounded_png, rounded_h) = render_overflow_submenu(&rounded);
    let (square_png, square_h) = render_overflow_submenu(&square);

    assert_ne!(rounded_png, square_png, "rounded and square must differ");
    for sample in ["System Tray", "Open Dropbox folder"] {
        let r_w = text_width(&rounded_h, sample);
        let s_w = text_width(&square_h, sample);
        assert_ne!(
            r_w, s_w,
            "expected different `{sample}` glyph widths (Inter={r_w}, FiraCode={s_w})"
        );
    }

    assert_submenu_style(rounded.label, &rounded_png, &rounded_h);
    assert_submenu_style(square.label, &square_png, &square_h);
}
