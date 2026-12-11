//! Headless CPU-only integration tests verifying Kylver's status bar, built-in shell overlays,
//! and all bundled Luau widgets through [`HeadlessHarness`].

use std::path::PathBuf;
use std::time::Duration;

use kylver_shell_core::BarEdge;
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};
use rune::Key;
use serde_json::json;

fn bundled_extensions_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("extensions")
}

fn offline_config(profile: FixtureProfile) -> HarnessConfig {
    HarnessConfig {
        mode: HarnessMode::Offline(profile),
        extensions_dir: Some(bundled_extensions_path()),
        embedded_fonts: true,
        install_tree_hook: false,
        ..HarnessConfig::default()
    }
}

#[test]
fn bundled_extensions_load_without_errors_and_record_positive_anchors() {
    let harness = HeadlessHarness::new(offline_config(FixtureProfile::Rich))
        .expect("initialize headless harness");

    let telem = harness.telemetry();
    let errors = telem["extension_load_errors"]
        .as_array()
        .expect("extension_load_errors array");
    assert!(
        errors.is_empty(),
        "expected zero Luau extension load errors, got: {errors:?}"
    );

    let loaded = telem["loaded_extensions"]
        .as_array()
        .expect("loaded_extensions array");
    assert!(
        loaded.len() >= 10,
        "expected bundled extensions to load, got {}",
        loaded.len()
    );

    let bar_rect = harness
        .element_rect("status-bar-root")
        .expect("status-bar-root must be laid out");
    assert!(bar_rect[2] >= 1400.0 && bar_rect[3] >= 24.0);

    for ext_id in [
        "kylver.audio",
        "kylver.network",
        "kylver.power",
        "kylver.notifications",
        "kylver.capture",
        "kylver.monitor",
        "kylver.perf",
    ] {
        let anchor = harness
            .anchor_rect(ext_id)
            .unwrap_or_else(|| panic!("expected recorded anchor for `{ext_id}`"));
        assert!(
            anchor.width > 0.0 && anchor.height > 0.0,
            "anchor for `{ext_id}` must have positive dimensions: {anchor:?}"
        );
        assert!(
            anchor.x >= 0.0 && anchor.x + anchor.width <= 1440.5,
            "anchor for `{ext_id}` must fit within 1440px viewport: {anchor:?}"
        );
    }

    assert!(harness.instance_count() > 0);
}

#[test]
fn right_zone_bar_widgets_do_not_overlap_horizontally() {
    for (width, profile) in [
        (1024.0, FixtureProfile::Stress),
        (1440.0, FixtureProfile::Rich),
        (2560.0, FixtureProfile::Rich),
    ] {
        let mut cfg = offline_config(profile);
        cfg.viewport_size = (width, 900.0);
        let harness = HeadlessHarness::new(cfg).expect("initialize harness");

        let telem = harness.telemetry();
        let anchors_obj = telem["bar_anchors"].as_object().expect("bar_anchors map");
        let mut rects: Vec<(String, f32, f32)> = anchors_obj
            .iter()
            .filter_map(|(id, v)| {
                let x = v.get("x")?.as_f64()? as f32;
                let w = v.get("width")?.as_f64()? as f32;
                (w > 0.0).then(|| (id.clone(), x, x + w))
            })
            .collect();
        rects.sort_by(|a, b| a.1.total_cmp(&b.1));

        assert!(
            rects.len() >= 5,
            "expected at least 5 laid-out bar widgets at width {width}, got {}",
            rects.len()
        );
        for (id, x0, x1) in &rects {
            assert!(
                *x0 >= -0.5 && *x1 <= width + 0.5,
                "widget `{id}` ({x0:.1}..{x1:.1}) overflowed bar width {width}"
            );
        }
        for pair in rects.windows(2) {
            let (id_a, _a0, a1) = &pair[0];
            let (id_b, b0, _b1) = &pair[1];
            assert!(
                *a1 <= *b0 + 0.5,
                "widgets `{id_a}` (right={a1:.1}) and `{id_b}` (left={b0:.1}) overlapped at width {width}"
            );
        }
    }
}

#[test]
fn bar_renders_cleanly_across_all_edges_floating_and_notch() {
    for (edge, floating) in [
        (BarEdge::Top, false),
        (BarEdge::Top, true),
        (BarEdge::Bottom, false),
        (BarEdge::Left, false),
        (BarEdge::Right, false),
    ] {
        let mut cfg = offline_config(FixtureProfile::Rich);
        cfg.edge = Some(edge);
        cfg.floating = Some(floating);
        let harness = HeadlessHarness::new(cfg).expect("initialize edge harness");
        let bar_rect = harness
            .element_rect("status-bar-root")
            .unwrap_or_else(|| panic!("status-bar-root missing for {edge:?} floating={floating}"));
        assert!(
            bar_rect[2] > 0.0 && bar_rect[3] > 0.0,
            "invalid bar rect for {edge:?} floating={floating}: {bar_rect:?}"
        );
    }

    let mut harness = HeadlessHarness::new(offline_config(FixtureProfile::Rich))
        .expect("initialize harness for notch and luau bar");
    harness.set_scene("bar-notch");
    assert!(harness.element_rect("status-bar-root").is_some());

    harness.set_scene("bar-luau-full");
    assert!(harness.element_rect("harness-bar-layer").is_some());
    assert_eq!(harness.telemetry()["bar_mode"], "luau-status-bar");
}

#[test]
fn clicking_panel_extensions_opens_anchored_popup_within_viewport_and_escape_dismisses() {
    let mut harness = HeadlessHarness::new(offline_config(FixtureProfile::Rich))
        .expect("initialize headless harness");

    for ext_id in [
        "kylver.audio",
        "kylver.network",
        "kylver.power",
        "kylver.notifications",
        "kylver.monitor",
    ] {
        assert!(
            harness.click_extension(ext_id),
            "failed to locate/click bar widget `{ext_id}`"
        );
        assert_eq!(
            harness.telemetry()["active_popout"].as_str(),
            Some(ext_id),
            "clicking `{ext_id}` should open its popup panel"
        );

        let card_key = format!("luau-panel-card:{ext_id}");
        let card_rect = harness
            .element_rect(&card_key)
            .unwrap_or_else(|| panic!("expected popup card element `{card_key}`"));
        assert!(
            card_rect[0] >= 0.0
                && card_rect[1] >= 0.0
                && card_rect[0] + card_rect[2] <= 1440.5
                && card_rect[1] + card_rect[3] <= 900.5,
            "popup `{card_key}` exceeded viewport bounds: {card_rect:?}"
        );

        harness.press_key(Key::Escape);
        assert!(
            harness.telemetry()["active_popout"].is_null(),
            "Escape must dismiss `{ext_id}` popup"
        );
    }

    // `kylver.capture` exposes primary-click quick-capture buttons and right-click panel toggle.
    let capture_anchor = harness
        .anchor_rect("kylver.capture")
        .expect("capture anchor");
    harness.secondary_click_point(
        capture_anchor.x + capture_anchor.width - 8.0,
        capture_anchor.y + capture_anchor.height * 0.5,
    );
    assert_eq!(
        harness.telemetry()["active_popout"].as_str(),
        Some("kylver.capture"),
        "right-clicking kylver.capture button should open its popup panel"
    );
    assert!(
        harness
            .element_rect("luau-panel-card:kylver.capture")
            .is_some()
    );
    harness.press_key(Key::Escape);
    assert!(harness.telemetry()["active_popout"].is_null());
}

#[test]
fn workspace_pill_click_switches_workspace_and_active_click_cycles_layout() {
    let mut harness = HeadlessHarness::new(offline_config(FixtureProfile::Rich))
        .expect("initialize headless harness");

    assert_eq!(harness.telemetry()["active_workspace"], 1);
    assert_eq!(harness.telemetry()["active_layout"], "kylver.dwindle");

    assert!(harness.click_key("bar-ws-3"), "workspace 3 pill must exist");
    assert_eq!(harness.telemetry()["active_workspace"], 3);

    // Clicking the already-active workspace cycles its layout.
    assert!(harness.click_key("bar-ws-3"));
    assert_ne!(
        harness.telemetry()["active_layout"],
        "kylver.scroll",
        "clicking active workspace should cycle away from its current layout"
    );
}

#[test]
fn osd_hud_renders_on_event_and_auto_dismisses_on_virtual_clock() {
    let mut harness = HeadlessHarness::new(offline_config(FixtureProfile::Rich))
        .expect("initialize headless harness");

    harness.trigger_event(
        "osd.volume",
        json!({ "percent": 65, "muted": false, "label": "Volume" }),
    );
    let visible_texts: Vec<String> = harness
        .elements()
        .into_iter()
        .filter_map(|el| el.text)
        .collect();
    assert!(
        visible_texts.iter().any(|t| t.contains("65%")),
        "expected OSD HUD to show 65%, found texts: {visible_texts:?}"
    );

    // Default kylver.osd timeout_ms is 1500ms; advancing virtual time by 2s must auto-dismiss it.
    harness.advance(Duration::from_millis(2100));
    let texts_after: Vec<String> = harness
        .elements()
        .into_iter()
        .filter_map(|el| el.text)
        .collect();
    assert!(
        !texts_after.iter().any(|t| t.contains("65%")),
        "expected OSD HUD to auto-dismiss after virtual timeout"
    );
}

#[test]
fn overlays_scenes_and_only_ext_filter_work_cleanly() {
    let mut harness = HeadlessHarness::new(offline_config(FixtureProfile::Rich))
        .expect("initialize headless harness");

    harness.set_scene("toasts");
    assert_eq!(harness.telemetry()["toasts_visible"], true);

    harness.set_scene("launcher");
    assert_eq!(harness.telemetry()["launcher_visible"], true);
    assert!(harness.element_rect("startmenu-panel").is_some());
    assert!(harness.element_rect("startmenu-menu-col").is_some());
    assert!(harness.element_rect("startmenu-pinned-col").is_some());
    let launcher_texts: Vec<String> = harness
        .elements()
        .into_iter()
        .filter_map(|el| el.text)
        .collect();
    assert!(
        launcher_texts.iter().any(|t| t == "Apps")
            && launcher_texts.iter().any(|t| t == "Open Windows")
            && launcher_texts.iter().any(|t| t == "Foot Terminal"),
        "expected populated Start Menu items and pinned tiles, got: {launcher_texts:?}"
    );

    harness.set_scene("modal-wallpaper");
    assert_eq!(
        harness.telemetry()["active_modal"],
        "kylver.wallpaper-picker"
    );

    harness.set_scene("recording");
    assert_eq!(harness.telemetry()["capture_hud_visible"], true);
    assert_eq!(
        harness.hub().snapshot().notifications.unread_count,
        5,
        "switching to recording scene must reset notification history rather than doubling count"
    );

    // Isolated single-extension loading via `only_extensions`.
    let mut isolated_cfg = offline_config(FixtureProfile::Minimal);
    isolated_cfg.bar_mode = BarMode::StatusBar;
    isolated_cfg.only_extensions = Some(vec!["kylver.audio".to_owned()]);
    let isolated = HeadlessHarness::new(isolated_cfg).expect("initialize isolated harness");
    assert_eq!(
        isolated.telemetry()["loaded_extensions"],
        json!(["kylver.audio"])
    );
}
