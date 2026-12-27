// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};

use kylver_luau::{ExtensionManager, HostBridge};
use kylver_services::ServiceHub;
use kylver_shell_core::{
    BarAnchorRegistry, BarEdge, OutputInfo, PanelDriver, PopupCoordinator, RealHostBridge,
    RunePanelComponent, ShellDispatcher, SurfaceContext,
};
use kylver_shell_ui::bar::embedded_shell_fonts;
use kylver_shell_ui::bar::overflow::BarOverflowRegistry;
use kylver_shell_ui::{LuauBarExtensions, StatusBar, StatusBarState, bar_panel_id};

use super::*;
use crate::fixtures::apply_fixture;

const PILL: &str = "luau-bar:kylver.capture:capture_rec_pill";
const TIMER: &str = "luau-bar:kylver.capture:capture_rec_timer";
const OVERFLOW_BTN: &str = "bar-overflow-btn";

fn stress_luau_full(width: f32) -> HeadlessHarness {
    let mut harness = HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Stress),
        bar_mode: BarMode::LuauStatusBar,
        viewport_size: (width, 720.0),
        edge: Some(BarEdge::Top),
        embedded_fonts: true,
        extensions_dir: Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")),
        ..HarnessConfig::default()
    })
    .expect("stress bar-luau-full");
    harness.settle();
    harness
}

fn find_el<'a>(elements: &'a [rune::ElementInfo], key: &str) -> &'a rune::ElementInfo {
    elements
        .iter()
        .find(|el| el.key.as_deref() == Some(key) && !el.exiting)
        .unwrap_or_else(|| panic!("missing element `{key}`"))
}

fn assert_unclipped_inside_bar(elements: &[rune::ElementInfo], key: &str, bar_width: f32) {
    let el = find_el(elements, key);
    assert!(el.rect[2] > 0.0 && el.rect[3] > 0.0, "{key}: {:?}", el.rect);
    assert!(
        el.rect[0] >= 0.0 && el.rect[0] + el.rect[2] <= bar_width + 0.5,
        "{key} escaped bar ({bar_width}): {:?}",
        el.rect
    );
    for (actual, expected) in el.visible.into_iter().zip(el.rect) {
        assert!(
            (actual - expected).abs() <= 0.5,
            "{key} clipped: visible={:?} rect={:?}",
            el.visible,
            el.rect
        );
    }
}

fn assert_capture_and_clock(harness: &HeadlessHarness, width: f32) {
    let elements = harness.elements();
    assert_unclipped_inside_bar(&elements, "luau-bar-anchor:kylver.capture", width);
    assert_unclipped_inside_bar(&elements, PILL, width);
    assert_unclipped_inside_bar(&elements, TIMER, width);
    assert_unclipped_inside_bar(&elements, "luau-bar-anchor:kylver.clock", width);

    let capture_anchor = harness
        .anchor_rect("kylver.capture")
        .expect("capture anchor");
    assert_pill_within_anchor(&elements, capture_anchor);
    let clock_anchor = harness.anchor_rect("kylver.clock").expect("clock anchor");
    assert!(
        clock_anchor.width >= 110.0,
        "clock squeezed: {clock_anchor:?}"
    );
    assert_timer_text(&elements);
}

fn assert_pill_within_anchor(
    elements: &[rune::ElementInfo],
    anchor: kylver_shell_core::LogicalRect,
) {
    let pill = find_el(elements, PILL);
    assert!(
        pill.rect[0] >= anchor.x - 0.5
            && pill.rect[0] + pill.rect[2] <= anchor.x + anchor.width + 0.5,
        "pill {:?} escaped capture anchor {:?}",
        pill.rect,
        anchor
    );
}

fn assert_timer_text(elements: &[rune::ElementInfo]) {
    let timer_text = elements
        .iter()
        .find(|el| el.path.contains(TIMER) && el.text.is_some())
        .and_then(|el| el.text.as_deref());
    assert!(
        timer_text.is_some_and(|t| t.contains("01:23")),
        "missing elapsed time under `{TIMER}`"
    );
}

fn assert_pill_hit<S: 'static>(rt: &rune::Runtime<S>, elements: &[rune::ElementInfo], width: f32) {
    let pill = find_el(elements, PILL);
    let hit = rt.element_at_with(
        pill.rect[0] + pill.rect[2] * 0.5,
        pill.rect[1] + pill.rect[3] * 0.5,
        rune::Pick::new().interactive(true),
    );
    assert_eq!(
        hit.and_then(|h| h.key().map(str::to_owned)).as_deref(),
        Some(PILL),
        "width {width}: recording pill hit target mismatch"
    );
}

#[test]
fn bar_luau_full_stress_reserves_recording_and_clock_at_1280_1024_and_800() {
    for width in [1280.0, 1024.0, 800.0] {
        let mut harness = stress_luau_full(width);
        assert_capture_and_clock(&harness, width);
        let elements = harness.elements();
        assert_pill_hit(&harness.runtime, &elements, width);
        assert!(harness.click_key(PILL), "width {width}: click stop pill");
        harness.settle();
    }
}

#[test]
fn bar_luau_full_stress_opens_overflow_menu_and_launches_displaced_panel() {
    for (width, expected_items) in [
        (
            1024.0,
            vec!["kylver.perf", "kylver.indicators", "kylver.stay-awake"],
        ),
        (
            800.0,
            vec![
                "kylver.perf",
                "kylver.media",
                "kylver.indicators",
                "kylver.stay-awake",
                "kylver.tray",
                "kylver.keyboard-layout",
            ],
        ),
    ] {
        let mut harness = stress_luau_full(width);
        assert_unclipped_inside_bar(&harness.elements(), OVERFLOW_BTN, width);
        assert_displaced_without_anchors(&mut harness, width, &expected_items);

        if width == 800.0 {
            assert!(harness.click_key("bar-overflow-item:kylver.media"));
            harness.settle();
            assert_eq!(harness.telemetry()["active_popout"], "kylver.media");
        }
    }
}

fn assert_displaced_without_anchors(harness: &mut HeadlessHarness, width: f32, ids: &[&str]) {
    for id in ids {
        assert_eq!(harness.anchor_rect(id), None, "width {width}: stale `{id}`");
    }
    assert!(harness.click_key(OVERFLOW_BTN));
    harness.settle();
    assert_eq!(harness.telemetry()["active_popout"], "kylver.bar-overflow");
    let elements = harness.elements();
    for id in ids {
        let key = format!("bar-overflow-item:{id}");
        assert!(
            elements.iter().any(|el| el.key.as_deref() == Some(&key)),
            "width {width}: missing overflow menu row `{key}`"
        );
    }
}

#[test]
fn bar_luau_full_stress_1280_shortens_media_without_overflow() {
    let harness = stress_luau_full(1280.0);
    let elements = harness.elements();
    assert!(
        elements
            .iter()
            .all(|el| el.key.as_deref() != Some(OVERFLOW_BTN)),
        "1280px stress bar should fit all 15 widgets without overflow"
    );
    let media = find_el(&elements, "luau-bar-anchor:kylver.media");
    assert!(media.rect[2] < 204.0 && media.rect[2] >= 100.0, "{media:?}");
    assert_unclipped_inside_bar(&elements, "luau-bar-anchor:kylver.perf", 1280.0);
}

const LONG_TITLE: &str = "Very long focused application window title that would otherwise claim the full 240px chip and crowd active recording controls";

fn mount_production_bar_with_title(
    width: f32,
    focused_title: Option<&str>,
) -> (
    RunePanelComponent<StatusBarState>,
    Arc<BarAnchorRegistry>,
    BarOverflowRegistry,
) {
    let ext_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
    let hub = ServiceHub::offline();
    apply_fixture(&hub, FixtureProfile::Stress, (width, 720.0), 1.0);
    let mut snapshot = hub.snapshot();
    if let Some(title) = focused_title {
        let mut raw = snapshot.compositor.raw().clone();
        if let Some(focused_id) = raw.focused_window_id
            && let Some(win) = raw.windows.iter_mut().find(|w| w.id == focused_id)
        {
            win.title = title.to_owned();
        }
        snapshot.compositor = kylver_services::KylverCompositorSnapshot::from(raw);
    }
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let anchors = Arc::new(BarAnchorRegistry::new());
    let dispatcher = ShellDispatcher::noop();
    let bridge = Arc::new(
        RealHostBridge::new(hub, dispatcher.clone(), Arc::clone(&popups))
            .with_bar_anchors(Arc::clone(&anchors))
            .with_offline_io_sandbox(true)
            .with_virtual_timers(true),
    );
    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(ext_dir),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());
    let ext_mgr = Arc::new(Mutex::new(mgr));
    bridge.attach_extensions(&ext_mgr);

    let composer = LuauBarExtensions::new(ext_mgr, Arc::clone(&anchors), dispatcher.clone())
        .with_popups(popups);
    let overflow = composer.overflow_registry();
    let output = OutputInfo::new(1, "DP-1", width, 720.0, 1.0, 60_000);
    let ctx = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::new(snapshot),
        Some(output.clone()),
        (width, 30.0),
        1.0,
        true,
    );
    let mut bar = StatusBar::for_output(&output)
        .with_zone_indicators(composer.zone_indicators_hook())
        .with_bar_anchors(Arc::clone(&anchors))
        .with_shell_fonts(embedded_shell_fonts())
        .into_rune_component(ctx)
        .expect("production status bar");
    let _ = bar.step_frame(0.0, &dispatcher).expect("frame 0");
    let _ = bar.step_frame(1.0 / 60.0, &dispatcher).expect("frame 1");
    (bar, anchors, overflow)
}

#[test]
fn production_status_bar_stress_1440_hides_long_title_to_preserve_recording() {
    let width = 1440.0_f32;
    let (bar, anchors, overflow) = mount_production_bar_with_title(width, Some(LONG_TITLE));
    let rt = bar.cpu_runtime().runtime();
    let elements = rt.elements();

    assert!(
        elements
            .iter()
            .all(|el| el.key.as_deref() != Some("bar-active-window")),
        "1440px stress bar must hide bar-active-window when it would crowd active recording"
    );
    assert!(
        elements
            .iter()
            .all(|el| el.key.as_deref() != Some(OVERFLOW_BTN)),
        "1440px stress bar should fit all widgets once bar-active-window is hidden"
    );
    assert!(overflow.items("DP-1").is_empty());

    assert_unclipped_inside_bar(&elements, "bar-launcher-btn", width);
    assert_unclipped_inside_bar(&elements, "luau-bar-anchor:kylver.clock", width);
    assert_unclipped_inside_bar(&elements, "luau-bar-anchor:kylver.capture", width);
    assert_unclipped_inside_bar(&elements, PILL, width);
    assert_unclipped_inside_bar(&elements, TIMER, width);
    assert_unclipped_inside_bar(&elements, "luau-bar-anchor:kylver.perf", width);
    assert_unclipped_inside_bar(&elements, "luau-bar-anchor:kylver.media", width);

    let anchor = anchors
        .get(Some("DP-1"), Some(1), "kylver.capture")
        .expect("production capture anchor");
    assert_pill_within_anchor(&elements, anchor.rect);
    assert_pill_hit(rt, &elements, width);
    assert_timer_text(&elements);
}

#[test]
fn production_status_bar_stress_reserves_recording_clock_and_overflow_at_1280_1024_and_800() {
    for width in [1280.0_f32, 1024.0, 800.0] {
        let (bar, anchors, overflow) = mount_production_bar_with_title(width, Some(LONG_TITLE));
        let rt = bar.cpu_runtime().runtime();
        let elements = rt.elements();
        assert_unclipped_inside_bar(&elements, "bar-launcher-btn", width);
        assert_unclipped_inside_bar(&elements, "luau-bar-anchor:kylver.clock", width);
        assert_unclipped_inside_bar(&elements, "luau-bar-anchor:kylver.capture", width);
        assert_unclipped_inside_bar(&elements, PILL, width);
        assert_unclipped_inside_bar(&elements, TIMER, width);

        let anchor = anchors
            .get(Some("DP-1"), Some(1), "kylver.capture")
            .expect("production capture anchor");
        assert_pill_within_anchor(&elements, anchor.rect);
        assert_pill_hit(rt, &elements, width);
        assert_timer_text(&elements);
        assert!(
            elements
                .iter()
                .all(|el| el.key.as_deref() != Some("bar-active-window"))
        );

        if width >= 1280.0 {
            assert!(
                elements
                    .iter()
                    .all(|el| el.key.as_deref() != Some(OVERFLOW_BTN))
            );
            assert_unclipped_inside_bar(&elements, "luau-bar-anchor:kylver.perf", width);
        } else {
            assert_unclipped_inside_bar(&elements, OVERFLOW_BTN, width);
            assert!(
                overflow
                    .items("DP-1")
                    .iter()
                    .any(|item| item.id == "kylver.perf")
            );
        }
    }
}

fn assert_stress_widgets_accessible(
    harness: &HeadlessHarness,
    menu_elements: &[rune::ElementInfo],
) {
    for id in [
        "kylver.keyboard-layout",
        "kylver.bluetooth",
        "kylver.monitor",
        "kylver.media",
        "kylver.perf",
        "kylver.stay-awake",
        "kylver.tray",
        "kylver.indicators",
    ] {
        let key = format!("bar-overflow-item:{id}");
        assert!(
            menu_elements
                .iter()
                .any(|el| el.key.as_deref() == Some(&key)),
            "640px overflow menu missing `{key}`"
        );
    }
    for id in [
        "kylver.workspaces",
        "kylver.clock",
        "kylver.capture",
        "kylver.perf",
        "kylver.media",
        "kylver.indicators",
        "kylver.stay-awake",
        "kylver.tray",
        "kylver.keyboard-layout",
        "kylver.bluetooth",
        "kylver.audio",
        "kylver.network",
        "kylver.notifications",
        "kylver.power",
        "kylver.monitor",
    ] {
        let on_bar = harness.anchor_rect(id).is_some();
        let in_menu = menu_elements
            .iter()
            .any(|el| el.key.as_deref() == Some(&format!("bar-overflow-item:{id}")));
        assert!(on_bar || in_menu, "widget `{id}` vanished at 640px");
    }
}

#[test]
fn bar_luau_full_stress_640_shows_compact_bar_and_all_eight_overflow_items() {
    let mut harness = HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Stress),
        bar_mode: BarMode::LuauStatusBar,
        viewport_size: (640.0, 480.0),
        edge: Some(BarEdge::Top),
        embedded_fonts: true,
        extensions_dir: Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")),
        ..HarnessConfig::default()
    })
    .expect("640px stress bar-luau-full");
    harness.settle();

    assert_capture_and_clock(&harness, 640.0);
    let elements = harness.elements();
    assert!(
        elements
            .iter()
            .any(|el| el.key.as_deref() == Some("luau-bar:kylver.workspaces:ws-overflow-badge")),
        "expected compact +N workspace badge at 640px"
    );
    assert!(
        elements
            .iter()
            .all(|el| el.key.as_deref()
                != Some("luau-bar:kylver.indicators:indicator.screen_recording")),
        "recording stop action must not duplicate inside indicators at 640px"
    );

    assert!(harness.click_key(OVERFLOW_BTN));
    harness.settle();
    assert_no_default_focus_ring_outside_overflow_btn(&harness);
    let menu_elements = harness.elements();
    assert_stress_widgets_accessible(&harness, &menu_elements);
    let has_text = |needle: &str| {
        menu_elements
            .iter()
            .any(|el| el.text.as_deref().is_some_and(|t| t.contains(needle)))
    };
    assert!(has_text("More Bar Items"));
    assert!(has_text("Esc"));
    assert!(has_text("Mozc あ"));
    assert!(has_text("2 connected"));
    assert!(has_text("DP-1"));
    assert!(has_text("Caps · Night · DND"));

    let card = find_el(&menu_elements, "luau-panel-card:kylver.bar-overflow");
    assert!(
        (card.rect[0] + card.rect[2] - 632.0).abs() <= 0.5,
        "expected overflow popover right-aligned with 8px clearance at x=632, got {:?}",
        card.rect
    );
    assert_overflow_rhythm_and_alignment(&menu_elements, card);

    let perf_row = find_el(&menu_elements, "bar-overflow-item:kylver.perf");
    assert_eq!(perf_row.role, "menuitem");
    let indicators_row = find_el(&menu_elements, "bar-overflow-item:kylver.indicators");
    assert_eq!(indicators_row.role, "menuitem");

    harness.press_key(rune::Key::Down);
    harness.press_key(rune::Key::End);
    harness.settle();
    harness.press_key(rune::Key::Escape);
    harness.settle();
    assert!(harness.telemetry()["active_popout"].is_null());
    assert_eq!(
        harness.runtime.presented_focus_key(),
        Some(OVERFLOW_BTN),
        "Escape must restore focus to bar-overflow-btn"
    );
}

fn is_default_focus_ring_pixel([r, g, b]: [u8; 3]) -> bool {
    r.abs_diff(0x15) <= 24 && g.abs_diff(0x57) <= 24 && b.abs_diff(0x9a) <= 24
}

fn assert_no_default_focus_ring_outside_overflow_btn(harness: &HeadlessHarness) {
    assert_eq!(
        harness.runtime.presented_focus_key(),
        Some(OVERFLOW_BTN),
        "bar-overflow-btn must stay focused while overflow menu is open"
    );
    let [x, y, w, h] = harness
        .element_rect(OVERFLOW_BTN)
        .expect("bar-overflow-btn rect");
    let png = harness.render_software_png().expect("render overflow png");
    let image = image::load_from_memory(&png).expect("decode PNG").to_rgb8();
    let btn_right = (x + w).ceil() as u32;
    let x_end = (btn_right + 3).min(image.width());
    let y_start = y.floor().max(0.0) as u32;
    let y_end = (y + h).ceil().min(image.height() as f32) as u32;
    let stray = (y_start..y_end)
        .flat_map(|py| (btn_right..x_end).map(move |px| (px, py)))
        .find(|&(px, py)| is_default_focus_ring_pixel(image.get_pixel(px, py).0));
    assert!(
        stray.is_none(),
        "stray #15579a focus-ring pixel outside {OVERFLOW_BTN} right edge at {stray:?}"
    );
}

fn assert_overflow_rhythm_and_alignment(
    menu_elements: &[rune::ElementInfo],
    card: &rune::ElementInfo,
) {
    assert!(
        (372.0..=390.0).contains(&card.rect[3]) && card.rect[1] + card.rect[3] <= 472.0,
        "expected ~380px overflow popover fitting inside 640x480 without scrolling, got {:?}",
        card.rect
    );
    let header = find_el(menu_elements, "bar-overflow-header");
    assert!(
        (50.0..=54.0).contains(&header.rect[3]),
        "expected 50-54px overflow header, got {:?}",
        header.rect
    );
    let mut right_edge: Option<f32> = None;
    for id in [
        "kylver.keyboard-layout",
        "kylver.bluetooth",
        "kylver.monitor",
        "kylver.media",
        "kylver.perf",
        "kylver.stay-awake",
        "kylver.tray",
        "kylver.indicators",
    ] {
        let key = format!("bar-overflow-item:{id}");
        let row = find_el(menu_elements, &key);
        assert!(
            (36.0..=38.0).contains(&row.rect[3]),
            "expected ~36px row height for `{key}`, got {:?}",
            row.rect
        );
        let detail = menu_elements
            .iter()
            .rfind(|el| el.path.contains(&key) && el.text.is_some())
            .unwrap_or_else(|| panic!("missing detail text for `{key}`"));
        let edge = detail.rect[0] + detail.rect[2];
        match right_edge {
            None => right_edge = Some(edge),
            Some(expected) => assert!(
                (edge - expected).abs() <= 0.5,
                "`{key}` detail right edge {edge} drifted from {expected} (text={:?})",
                detail.text
            ),
        }
    }
}

#[test]
fn production_status_bar_640_shows_launcher_clock_stop_and_all_overflow_items() {
    let width = 640.0_f32;
    let (bar, anchors, overflow) = mount_production_bar_with_title(width, Some(LONG_TITLE));
    let rt = bar.cpu_runtime().runtime();
    let elements = rt.elements();

    assert_unclipped_inside_bar(&elements, "bar-launcher-btn", width);
    assert_unclipped_inside_bar(&elements, "luau-bar-anchor:kylver.clock", width);
    assert_unclipped_inside_bar(&elements, "luau-bar-anchor:kylver.capture", width);
    assert_unclipped_inside_bar(&elements, PILL, width);
    assert_unclipped_inside_bar(&elements, TIMER, width);
    assert_unclipped_inside_bar(&elements, OVERFLOW_BTN, width);
    assert!(
        elements
            .iter()
            .all(|el| el.key.as_deref() != Some("bar-active-window"))
    );

    let capture_anchor = anchors
        .get(Some("DP-1"), Some(1), "kylver.capture")
        .expect("capture anchor");
    assert_pill_within_anchor(&elements, capture_anchor.rect);

    let overflow_items = overflow.items("DP-1");
    assert!(
        overflow_items.len() >= 8,
        "expected >= 8 overflow items on production 640px bar, got {:?}",
        overflow_items
    );
    assert!(overflow_items.iter().any(
        |item| item.id == "kylver.keyboard-layout" && item.detail.as_deref() == Some("Mozc あ")
    ));
    assert!(
        overflow_items
            .iter()
            .any(|item| item.id == "kylver.bluetooth"
                && item.detail.as_deref() == Some("2 connected"))
    );
    assert!(
        overflow_items
            .iter()
            .any(|item| item.id == "kylver.indicators"
                && item.detail.as_deref() == Some("Caps · Night · DND"))
    );
}

#[test]
fn bar_overflow_menu_renders_rounded_inter_and_square_nerd_font() {
    let mut rendered = Vec::new();
    for (tag, theme_toml, sans_family, mono_family) in [
        (
            "rounded-inter",
            "roundness = 1.0\n[typography]\nsans = \"Inter\"\n",
            "Inter",
            "ui-monospace",
        ),
        (
            "square-firacode",
            "roundness = 0.0\n[typography]\nsans = \"FiraCode Nerd Font Propo\"\n",
            "FiraCode Nerd Font Propo",
            "FiraCode Nerd Font Propo",
        ),
    ] {
        let mut harness = HeadlessHarness::new(HarnessConfig {
            mode: HarnessMode::Offline(FixtureProfile::Stress),
            bar_mode: BarMode::LuauStatusBar,
            viewport_size: (640.0, 480.0),
            edge: Some(BarEdge::Top),
            embedded_fonts: false,
            extensions_dir: Some(
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions"),
            ),
            ..HarnessConfig::default()
        })
        .expect("640px stress bar-luau-full");
        harness
            .hub()
            .apply_theme_toml(theme_toml)
            .expect("apply theme override");
        harness.runtime.set_font_families(sans_family, mono_family);
        harness.settle();
        assert!(harness.click_key(OVERFLOW_BTN));
        harness.settle();
        harness.press_key(rune::Key::End);
        harness.settle();
        let png = harness.render_software_png().expect("render overflow png");
        assert!(!png.is_empty(), "{tag}: empty png");
        if let Ok(dir) = std::env::var("KYLVER_SNAP_DIR") {
            let path = PathBuf::from(dir).join(format!("overflow-{tag}.png"));
            std::fs::write(path, &png).expect("write snapshot");
        }
        rendered.push(png);
    }
    assert_ne!(
        rendered[0], rendered[1],
        "rounded Inter and square FiraCode Nerd Font renders must differ"
    );
}

#[test]
fn bar_notch_1440_keeps_clock_clear_of_center_cutout() {
    let mut harness = HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Rich),
        bar_mode: BarMode::StatusBar,
        viewport_size: (1440.0, 120.0),
        edge: Some(BarEdge::Top),
        embedded_fonts: true,
        extensions_dir: Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")),
        ..HarnessConfig::default()
    })
    .expect("bar-notch");
    harness.set_scene("bar-notch");
    harness.settle();

    let elements = harness.elements();
    for key in ["bar-clock", "luau-bar-anchor:kylver.perf"] {
        let el = find_el(&elements, key);
        let start = el.rect[0];
        let end = el.rect[0] + el.rect[2];
        let overlaps_cutout = start < 830.0 && end > 610.0;
        assert!(
            !overlaps_cutout,
            "{key} {:?} overlapped top notch [610, 830]",
            el.rect
        );
        assert_unclipped_inside_bar(&elements, key, 1440.0);
    }
}

#[test]
fn default_status_bar_protects_launcher_workspaces_and_clock_at_800_and_640() {
    for (profile, width) in [
        (FixtureProfile::Rich, 800.0_f32),
        (FixtureProfile::Stress, 640.0_f32),
    ] {
        let mut harness = HeadlessHarness::new(HarnessConfig {
            mode: HarnessMode::Offline(profile),
            bar_mode: BarMode::StatusBar,
            viewport_size: (width, 120.0),
            edge: Some(BarEdge::Top),
            embedded_fonts: true,
            extensions_dir: Some(
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions"),
            ),
            ..HarnessConfig::default()
        })
        .expect("default status bar");
        harness.settle();

        let elements = harness.elements();
        assert_unclipped_inside_bar(&elements, "bar-launcher-btn", width);
        assert_unclipped_inside_bar(&elements, "bar-workspaces", width);
        assert_unclipped_inside_bar(&elements, "bar-clock", width);
    }
}
