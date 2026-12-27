// SPDX-License-Identifier: MIT

use kylver_services::BarLayoutConfig;
use kylver_shell_core::BarEdge;
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};
use rune::ElementInfo;

const BUTTON: &str = "luau-bar:kylver.media:media-bar";
const MARQUEE: &str = "luau-bar:kylver.media:media-marquee";

fn media(profile: FixtureProfile, edge: BarEdge, size: (f32, f32)) -> HeadlessHarness {
    HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(profile),
        bar_mode: BarMode::LuauStatusBar,
        edge: Some(edge),
        viewport_size: size,
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: true,
        ..HarnessConfig::default()
    })
    .expect("offline media bar")
}

fn center_begin_media(profile: FixtureProfile, edge: BarEdge, size: (f32, f32)) -> HeadlessHarness {
    let mut harness = media(profile, edge, size);
    let mut config = harness.hub().snapshot().config;
    config.bar.layout = Some(BarLayoutConfig {
        left: vec!["kylver.workspaces".to_owned()],
        center_begin: vec!["kylver.media".to_owned()],
        center: vec!["kylver.clock".to_owned()],
        center_end: vec!["kylver.indicators".to_owned()],
        right: vec![
            "kylver.tray".to_owned(),
            "kylver.keyboard-layout".to_owned(),
            "kylver.bluetooth".to_owned(),
            "kylver.audio".to_owned(),
            "kylver.network".to_owned(),
            "kylver.notifications".to_owned(),
            "kylver.power".to_owned(),
        ],
    });
    harness.hub().set_config(config);
    harness.settle();
    harness
}

fn element<'a>(elements: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    elements
        .iter()
        .find(|el| el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn center(el: &ElementInfo) -> f32 {
    el.rect[0] + el.rect[2] / 2.0
}

fn assert_visible(el: &ElementInfo) {
    // Rune snaps ancestor clips to physical pixels.
    for (actual, expected) in el.visible.into_iter().zip(el.rect) {
        assert!(
            (actual - expected).abs() <= 0.5,
            "{:?} vs {:?}",
            el.visible,
            el.rect
        );
    }
}

fn title(elements: &[ElementInfo]) -> &ElementInfo {
    elements
        .iter()
        .find(|el| el.path.contains(MARQUEE) && el.text.is_some())
        .expect("media title")
}

#[test]
fn vertical_media_is_one_centered_clickable_icon() {
    for edge in [BarEdge::Left, BarEdge::Right] {
        let mut h = media(FixtureProfile::Stress, edge, (1280.0, 720.0));
        let elements = h.elements();
        let button = element(&elements, BUTTON);
        let bar = elements
            .iter()
            .find(|el| el.role == "toolbar")
            .expect("status bar");
        assert_visible(button);
        assert!(button.rect[2] <= bar.rect[2]);
        assert!((center(button) - center(bar)).abs() <= 0.5);
        let glyph = elements
            .iter()
            .find(|el| el.text.as_deref() == Some("󰏤"))
            .expect("playback status");
        assert!((center(button) - center(glyph)).abs() <= 0.5);
        assert!(h.element_rect(MARQUEE).is_none());
        assert!(h.click_key(BUTTON));
        assert_eq!(h.telemetry()["active_popout"], "kylver.media");
    }
}

#[test]
fn fitting_title_stays_fully_visible_during_playback() {
    let mut h = media(FixtureProfile::Rich, BarEdge::Top, (1280.0, 720.0));
    let initial = title(&h.elements()).rect;
    h.step(0.7);
    let elements = h.elements();
    assert_eq!(title(&elements).rect, initial);
    assert_visible(title(&elements));
}

#[test]
fn squeezed_short_title_scrolls_without_reallocating_the_bar_on_pause() {
    let mut h = center_begin_media(FixtureProfile::Stress, BarEdge::Top, (480.0, 720.0));
    let track = |status: &str| {
        serde_json::json!({"active": {
            "key": "spotify", "title": "WWWWWWWWWWWW", "playback_status": status
        }})
    };
    h.trigger_event("media.changed", track("playing"));
    let elements = h.elements();
    let label = title(&elements);
    let viewport = element(&elements, MARQUEE);
    assert_eq!(label.text.as_deref(), Some("WWWWWWWWWWWW"));
    assert!(label.rect[2] < 180.0 && label.rect[2] > viewport.rect[2]);
    h.step(0.7);
    assert!(title(&h.elements()).rect[0] < label.rect[0]);
    h.trigger_event("media.changed", track("paused"));
    h.step(0.7);
    let paused = h.elements();
    let fixed = element(&paused, MARQUEE);
    // Play and pause glyphs may differ by a fraction of a pixel.
    assert!((fixed.rect[2] - viewport.rect[2]).abs() < 1.0);
    assert_eq!(title(&paused).rect[0], fixed.rect[0]);
}

#[test]
fn collapsed_media_leaves_the_clock_clickable() {
    let mut h = center_begin_media(FixtureProfile::Stress, BarEdge::Top, (260.0, 720.0));
    let elements = h.elements();
    assert_eq!(element(&elements, BUTTON).rect[2], 0.0);
    assert!(h.click_extension("kylver.clock"));
    assert_eq!(h.telemetry()["active_popout"], "kylver.clock");
}

#[test]
fn stress_title_reaches_the_end_inside_its_allocation() {
    let mut h = center_begin_media(FixtureProfile::Stress, BarEdge::Top, (1024.0, 768.0));
    let elements = h.elements();
    let anchor = element(&elements, "luau-bar-anchor:kylver.media");
    let button = element(&elements, BUTTON);
    let viewport = element(&elements, MARQUEE);
    assert_eq!(button.rect, anchor.rect);
    assert_visible(viewport);
    let right = viewport.rect[0] + viewport.rect[2];
    assert!(right <= element(&elements, "luau-bar-anchor:kylver.clock").rect[0]);
    let overflow = title(&elements).rect[2] - viewport.rect[2];
    assert!(overflow > viewport.rect[2]);
    // At 28 px/s the final character should be just inside the clip by now.
    h.step(f64::from(overflow / 28.0) + 0.3);
    let moved = h.elements();
    let [x, _, width, _] = title(&moved).rect;
    assert!(
        (right - 16.0..=right).contains(&(x + width)),
        "{x} + {width} vs {right}"
    );
    assert_eq!(element(&moved, MARQUEE).rect, viewport.rect);
}

#[test]
fn stress_title_moves_continuously_across_the_loop_boundary() {
    let mut h = media(FixtureProfile::Stress, BarEdge::Top, (1024.0, 768.0));
    let initial = h.elements();
    let left = element(&initial, MARQUEE).rect[0];
    let [start, _, width, _] = title(&initial).rect;
    // The next copy starts one 28px gap past the first. Sample it 7px
    // before the wrap, then the original 7px after it at 28px/s.
    h.step(f64::from((start + width + 28.0 - left) / 28.0) - 0.25);
    for offset in [7.0, -7.0] {
        let elements = h.elements();
        let visible = elements
            .iter()
            .find(|el| el.path.contains(MARQUEE) && el.text.is_some() && el.visible[2] > 0.0)
            .expect("visible title across the loop seam");
        assert!((visible.rect[0] - left - offset).abs() < 1.0);
        h.step(0.5);
    }
}

#[test]
fn panel_names_and_centers_transport_controls_and_omits_empty_seek_header() {
    let mut h = media(FixtureProfile::Rich, BarEdge::Top, (1280.0, 720.0));
    assert!(h.click_key(BUTTON));
    let elements = h.elements();
    for (key, glyph, name) in [
        ("previous", "󰒮", "Previous"),
        ("play-pause", "󰏤", "Pause"),
        ("next", "󰒭", "Next"),
    ] {
        let key = format!("luau:kylver.media:media-btn-{key}");
        let button = element(&elements, &key);
        let icon = elements
            .iter()
            .find(|el| el.path.contains(&key) && el.text.as_deref() == Some(glyph))
            .expect("transport icon");
        assert!((center(icon) - center(button)).abs() <= 0.5);
        assert_eq!(button.accessible_name.as_deref(), Some(name));
    }
    let slider = element(&elements, "luau:kylver.media:media-seek-slider");
    let track = element(&elements, "luau:kylver.media:media-seek-slider-track");
    assert_eq!(track.rect[1], slider.rect[1]);
    assert_eq!(track.accessible_name.as_deref(), Some("Seek"));
}

fn v_center(el: &ElementInfo) -> f32 {
    el.rect[1] + el.rect[3] / 2.0
}

#[test]
fn bar_media_full_height_hit_area_accepts_edge_and_center_clicks() {
    let mut h = media(FixtureProfile::Rich, BarEdge::Top, (1440.0, 900.0));
    let elements = h.elements();
    let anchor = element(&elements, "luau-bar-anchor:kylver.media");
    let button = element(&elements, BUTTON);
    assert_eq!(anchor.rect[1], 0.0);
    assert_eq!(anchor.rect[3], 30.0);
    assert_eq!(button.rect, anchor.rect);

    let x = center(button);
    for (y, expected_open) in [(2.0, true), (15.0, false), (28.0, true)] {
        h.click_point(x, y);
        let expected = if expected_open {
            serde_json::json!("kylver.media")
        } else {
            serde_json::Value::Null
        };
        assert_eq!(
            h.telemetry()["active_popout"],
            expected,
            "click at ({x}, {y}) expected active_popout={expected}"
        );
    }
}

#[test]
fn panel_aligns_inline_seek_row_and_source_rows_and_falls_back_when_narrow() {
    let mut h = media(FixtureProfile::Rich, BarEdge::Top, (1440.0, 900.0));
    assert!(h.click_key(BUTTON));
    h.settle();

    let elements = h.elements();
    let elapsed = element(&elements, "luau:kylver.media:media-seek-elapsed");
    let slider = element(&elements, "luau:kylver.media:media-seek-slider");
    let total = element(&elements, "luau:kylver.media:media-seek-total");
    assert!(elapsed.rect[0] + elapsed.rect[2] <= slider.rect[0]);
    assert!(slider.rect[0] + slider.rect[2] <= total.rect[0]);
    assert!((v_center(elapsed) - v_center(slider)).abs() <= 0.5);
    assert!((v_center(total) - v_center(slider)).abs() <= 0.5);

    let spotify = element(&elements, "luau:kylver.media:media-source:spotify");
    let firefox = element(&elements, "luau:kylver.media:media-source:firefox");
    assert_eq!(spotify.rect[0], firefox.rect[0]);
    assert_eq!(spotify.rect[2], firefox.rect[2]);
    assert_eq!(spotify.rect[3], firefox.rect[3]);

    h.hub()
        .apply_theme_toml("[typography]\nbase_size = 22.0\n")
        .expect("scale text");
    h.settle();
    let scaled = h.elements();
    let scaled_elapsed = element(&scaled, "luau:kylver.media:media-seek-elapsed");
    let scaled_slider = element(&scaled, "luau:kylver.media:media-seek-slider");
    let scaled_total = element(&scaled, "luau:kylver.media:media-seek-total");
    assert!(scaled_elapsed.rect[0] + scaled_elapsed.rect[2] <= scaled_slider.rect[0]);
    assert!(scaled_slider.rect[0] + scaled_slider.rect[2] <= scaled_total.rect[0]);

    let mut narrow = media(FixtureProfile::Rich, BarEdge::Top, (200.0, 720.0));
    let mut config = narrow.hub().snapshot().config;
    config.bar.layout = Some(BarLayoutConfig {
        left: Vec::new(),
        center_begin: Vec::new(),
        center: vec!["kylver.media".to_owned()],
        center_end: Vec::new(),
        right: Vec::new(),
    });
    narrow.hub().set_config(config);
    narrow.settle();
    assert!(narrow.click_key(BUTTON));
    narrow.settle();
    let stacked = narrow.elements();
    let stacked_slider = element(&stacked, "luau:kylver.media:media-seek-slider");
    let stacked_elapsed = element(&stacked, "luau:kylver.media:media-seek-elapsed");
    let stacked_total = element(&stacked, "luau:kylver.media:media-seek-total");
    let _timestamps = element(&stacked, "luau:kylver.media:media-seek-timestamps");
    assert!(stacked_slider.rect[1] + stacked_slider.rect[3] <= stacked_elapsed.rect[1]);
    assert!((v_center(stacked_elapsed) - v_center(stacked_total)).abs() <= 0.5);
    assert!(stacked_elapsed.rect[0] + stacked_elapsed.rect[2] <= stacked_total.rect[0]);
}

#[test]
fn empty_media_ipc_open_does_not_mount_panel_and_clearing_players_closes_open_panel() {
    let mut h = media(FixtureProfile::Rich, BarEdge::Top, (1440.0, 900.0));
    assert!(h.click_key(BUTTON));
    h.settle();
    assert_eq!(h.telemetry()["active_popout"], "kylver.media");

    h.trigger_event(
        "media.changed",
        serde_json::json!({ "players": [], "active": null }),
    );
    h.settle();
    assert_eq!(h.telemetry()["active_popout"], serde_json::Value::Null);
    assert!(h.element_rect(BUTTON).is_none());
}
