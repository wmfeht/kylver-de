// SPDX-License-Identifier: MIT

//! Exercise the bundled tray with real Rune hover, clipping and popup actions.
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
    let mut harness = bar(BarEdge::Left, 720.0);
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
