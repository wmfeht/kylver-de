// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::time::Duration;

use kylver_shell_core::BarEdge;
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};
use rune::Key;
use serde_json::json;

#[path = "headless_harness/perf.rs"]
mod perf;
#[path = "headless_harness/rendering.rs"]
mod rendering;
#[path = "headless_harness/widgets.rs"]
mod widgets;
#[path = "headless_harness/workspaces.rs"]
mod workspaces;

const DEFAULT_RIGHT_ZONE: [&str; 10] = [
    "kylver.perf",
    "kylver.media",
    "kylver.tray",
    "kylver.keyboard-layout",
    "kylver.bluetooth",
    "kylver.audio",
    "kylver.network",
    "kylver.notifications",
    "kylver.power",
    "kylver.monitor",
];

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

fn rich_harness() -> HeadlessHarness {
    HeadlessHarness::new(offline_config(FixtureProfile::Rich)).expect("initialize headless harness")
}

fn visible_texts(harness: &HeadlessHarness) -> Vec<String> {
    harness
        .elements()
        .into_iter()
        .filter_map(|el| el.text)
        .collect()
}

#[test]
fn bundled_extensions_load_without_errors_and_record_positive_anchors() {
    let harness = rich_harness();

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

    assert_default_right_zone(&harness);
    assert!(harness.instance_count() > 0);
}

fn assert_default_right_zone(harness: &HeadlessHarness) {
    // The default layout mounts the tray first and excludes opt-in bundled widgets.
    let mut right_xs = Vec::new();
    for ext_id in DEFAULT_RIGHT_ZONE {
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
        right_xs.push((ext_id, anchor.x));
    }
    for pair in right_xs.windows(2) {
        assert!(
            pair[0].1 < pair[1].1,
            "default right-zone order mismatch: `{}` (x={}) must appear left of `{}` (x={})",
            pair[0].0,
            pair[0].1,
            pair[1].0,
            pair[1].1
        );
    }
    for opt_in in [
        "kylver.clipboard",
        "kylver.emojis",
        "kylver.theme-picker",
        "kylver.wallpaper-picker",
    ] {
        assert!(
            harness.anchor_rect(opt_in).is_none(),
            "opt-in bundled widget `{opt_in}` must not render on the default bar"
        );
    }
}

fn placed_stay_awake() -> HeadlessHarness {
    stay_awake_with_config(offline_config(FixtureProfile::Rich))
}

fn stay_awake_with_config(config: HarnessConfig) -> HeadlessHarness {
    let mut harness = HeadlessHarness::new(config).expect("initialize headless harness");
    let mut cfg = harness.hub().snapshot().config;
    let id = "kylver.stay-awake";
    cfg.bar.layout = Some(kylver_services::BarLayoutConfig {
        left: Vec::new(),
        center_begin: Vec::new(),
        center: Vec::new(),
        center_end: Vec::new(),
        right: vec![id.to_owned()],
    });
    harness.hub().set_config(cfg);
    harness.settle();
    assert!(harness.anchor_rect(id).is_some(), "missing static widget");
    harness
}

fn check_cup_layout(harness: &HeadlessHarness, edge: BarEdge, scale: f32, expected_size: f32) {
    let [x, y, w, h] = harness
        .element_rect("luau-bar-anchor:kylver.stay-awake")
        .expect("stay-awake slot");
    let elements = harness.elements();
    let cup = elements
        .iter()
        .find(|el| el.text.as_deref() == Some("\u{ef59}") && !el.exiting)
        .expect("cup glyph");
    // Rune's text rect uses the line height, so also check the optical canvas.
    let (parent, _) = cup.path.rsplit_once('/').expect("cup parent");
    let canvas = elements
        .iter()
        .find(|el| el.path == parent)
        .expect("cup canvas");
    assert_eq!(&canvas.rect[2..], &[expected_size; 2], "{edge:?} {scale}");
    for [cx, cy, cw, ch] in [canvas.rect, cup.rect] {
        let dx = cx - x;
        let dy = cy - y;
        let context = format!("{edge:?} {scale}: cup {dx},{dy} {cw}x{ch} in {w}x{h}");
        assert!(cw > 0.0 && ch > 0.0, "{context}");
        assert!((dx - (w - cw) / 2.0).abs() <= 0.5, "{context}");
        assert!((dy - (h - ch) / 2.0).abs() <= 0.5, "{context}");
        // Leave a visible gap beside the two-pixel accent on either edge.
        let clearance = if edge.is_horizontal() {
            dy.min(h - dy - ch)
        } else {
            dx.min(w - dx - cw)
        };
        assert!(clearance >= 3.0, "{context}");
    }
}

#[test]
fn stay_awake_cup_is_centered_and_clear_of_the_active_edge() {
    for edge in [BarEdge::Top, BarEdge::Bottom, BarEdge::Left, BarEdge::Right] {
        let (thin, compact) = if edge.is_horizontal() {
            (9.0, 16.5)
        } else {
            (10.0, 18.0)
        };
        for (scale, expected_size) in [(0.5, thin), (0.75, compact), (1.0, 18.0), (2.0, 18.0)] {
            let mut config = offline_config(FixtureProfile::Rich);
            config.edge = Some(edge);
            config.bar_height_scale = Some(scale);
            let mut harness = stay_awake_with_config(config);
            harness.trigger_event("idle.changed", json!({ "stay_awake": true }));
            check_cup_layout(&harness, edge, scale, expected_size);
        }
    }
}

fn check_inhibitor_tooltip(status: serde_json::Value, expected: &str) {
    let mut harness = placed_stay_awake();
    harness.trigger_event("idle.changed", status);
    assert!(harness.scroll_extension("kylver.stay-awake", 0.0, 0.0));
    let texts = visible_texts(&harness);
    assert!(texts.iter().any(|text| text == expected), "{texts:?}");
}

#[test]
fn stay_awake_tooltip_trims_unicode_whitespace_before_fallback_and_deduplication() {
    check_inhibitor_tooltip(
        json!({
            "stay_awake": false,
            "active_inhibitors": 2,
            "app_inhibitors": [
                {"app": "\u{a0}", "reason": "\u{3000}"},
                {"app": "\u{2003}Café\u{a0}", "reason": "\u{3000}Vidéo\u{202f}"}
            ],
            "wayland_inhibitors": ["\u{3000}Café", "\u{a0}"]
        }),
        "Idle inhibited by Unknown app, Café (Vidéo)",
    );
}

#[test]
fn stay_awake_tooltip_trims_inhibitors_before_fallback_and_deduplication() {
    check_inhibitor_tooltip(
        json!({
            "stay_awake": false,
            "active_inhibitors": 2,
            "app_inhibitors": [
                {"app": "   ", "reason": "\t "},
                {"app": " mpv\n", "reason": " Playing\tvideo  "}
            ],
            "wayland_inhibitors": ["  mpv", " Game "]
        }),
        "Idle inhibited by Unknown app, mpv (Playing video), Game",
    );
}

fn wait_for_tooltip(harness: &mut HeadlessHarness, expected: &str) {
    // Service events arrive on the extension worker, independently of the virtual frame clock.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !visible_texts(harness).iter().any(|s| s == expected) {
        assert!(std::time::Instant::now() < deadline, "missing {expected}");
        std::thread::sleep(Duration::from_millis(5));
        harness.settle();
    }
}

#[test]
fn stay_awake_tooltip_tracks_changes_under_a_stationary_pointer() {
    let mut harness = placed_stay_awake();
    assert!(harness.click_extension("kylver.stay-awake"));
    let manual = "Stay Awake: On (Manual)";
    assert!(visible_texts(&harness).iter().any(|s| s == manual));

    // No further pointer events: the same hovered Rune node is rebuilt in place.
    let released = harness.hub().snapshot().compositor.raw().clone();
    let mut held = released.clone();
    held.wayland_inhibitors.push("Game".to_owned());
    harness.hub().update_compositor_snapshot(held);
    let both = format!("{manual} · Idle inhibited by Game");
    wait_for_tooltip(&mut harness, &both);
    harness.hub().update_compositor_snapshot(released);
    wait_for_tooltip(&mut harness, manual);
    assert!(!visible_texts(&harness).contains(&both));

    let updates = |h: &HeadlessHarness| {
        h.telemetry()["dispatched_actions"]
            .as_array()
            .expect("actions")
            .iter()
            .filter(|a| a["kind"] == "SyncBarTooltip")
            .count()
    };
    assert_eq!(updates(&harness), 3);
    harness.trigger_event("idle.changed", json!({ "stay_awake": true }));
    harness.advance(Duration::from_millis(250));
    assert_eq!(updates(&harness), 3);
}

#[test]
fn stay_awake_is_static_when_placed_and_clicks_only_toggle_manual_override() {
    let mut harness = placed_stay_awake();
    let id = "kylver.stay-awake";
    assert!(harness.click_extension(id));
    assert!(harness.hub().idle().snapshot().stay_awake);
    assert!(harness.click_extension(id));
    assert!(!harness.hub().idle().snapshot().stay_awake);

    harness.hub().idle().set_local_screensaver_owned(true);
    let iface = harness.hub().idle().screensaver_interface();
    let cookie = iface
        .inhibit_for_owner(":1.7", "mpv", "Video")
        .expect("lease");
    harness.hub().sync_service_snapshots();
    harness.settle();
    assert!(harness.click_extension(id));
    assert!(harness.hub().idle().snapshot().stay_awake);
    assert!(harness.click_extension(id));
    let idle = harness.hub().idle().snapshot();
    assert!(!idle.stay_awake);
    assert_eq!(idle.app_inhibitors[0].app, "mpv");
    assert!(iface.uninhibit_for_owner(":1.7", cookie));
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
fn review_floating_audio_card_leaves_one_gap_from_rendered_bar() {
    for edge in [BarEdge::Right, BarEdge::Bottom, BarEdge::Left, BarEdge::Top] {
        let mut cfg = offline_config(FixtureProfile::Rich);
        cfg.edge = Some(edge);
        cfg.floating = Some(true);
        cfg.open_panel = Some("kylver.audio".into());
        let harness = HeadlessHarness::new(cfg).expect("audio panel");
        let [x, y, w, h] = harness.element_rect("status-bar-root").expect("bar");
        let [cx, cy, cw, ch] = harness
            .element_rect("luau-panel-card:kylver.audio")
            .expect("audio");
        let gap = match edge {
            BarEdge::Top => cy - y - h,
            BarEdge::Bottom => y - cy - ch,
            BarEdge::Left => cx - x - w,
            BarEdge::Right => x - cx - cw,
        };
        assert!((gap - 8.0).abs() < 0.51, "{edge:?} gap: {gap}");
        let widget = harness
            .element_rect("luau-bar-anchor:kylver.audio")
            .expect("audio widget");
        let anchor = harness.anchor_rect("kylver.audio").expect("audio anchor");
        assert!((anchor.x - widget[0]).abs() < 0.51);
        assert!((anchor.y - widget[1]).abs() < 0.51);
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
fn notifications_panel_only_offers_mute_for_real_sender_identifiers() {
    let mut harness = HeadlessHarness::new(offline_config(FixtureProfile::Minimal))
        .expect("initialize notifications harness");
    let svc = harness.hub().notifications().clone();
    let send = |app: &str, desktop: Option<&str>, summary: &str| {
        svc.ingest(kylver_services::IncomingNotification {
            app_name: app.to_owned(),
            desktop_entry: desktop.map(str::to_owned),
            summary: summary.to_owned(),
            ..Default::default()
        })
        .id
    };
    let named = send("Notification", None, "Named");
    let unnamed = send("  ", None, "No identifier");
    let desktop = send("", Some("Mail.desktop"), "Desktop only");
    assert!(harness.click_extension("kylver.notifications"));
    assert!(
        harness
            .element_rect(&format!("luau:kylver.notifications:notif_card:{unnamed}"))
            .is_some()
    );
    assert!(harness.click_key("luau:kylver.notifications:notif_view_filter-all"));
    let button = |id| format!("luau:kylver.notifications:notif_mute_app:{id}");
    assert!(harness.element_rect(&button(unnamed)).is_none());
    assert!(harness.element_rect(&button(named)).is_some());
    assert!(harness.click_key(&button(desktop)));
    let remaining: Vec<_> = svc.snapshot().history.iter().map(|item| item.id).collect();
    assert_eq!(remaining, [unnamed, named]);
}

fn assert_muted_empty_state(harness: &HeadlessHarness, svc: &kylver_services::NotificationService) {
    let snap = svc.snapshot();
    assert_eq!((snap.history.is_empty(), snap.unread_count), (true, 0));
    let unmute_el = harness.element_rect("luau:kylver.notifications:notif_unmute_app:kylver");
    let empty_el = harness.element_rect("luau:kylver.notifications:notif_empty_state");
    assert!(unmute_el.is_none() && empty_el.is_some());
    assert_eq!(
        harness.focused_key(),
        Some("luau:kylver.notifications:notif_send_test_btn")
    );
}

#[test]
fn notifications_panel_hides_muted_last_group_and_shows_empty_state() {
    let mut harness = HeadlessHarness::new(offline_config(FixtureProfile::Minimal))
        .expect("initialize notifications harness");
    let svc = harness.hub().notifications().clone();
    svc.send_test();
    assert!(harness.click_extension("kylver.notifications"));
    assert!(harness.click_key("luau:kylver.notifications:notif_group_mute:kylver"));
    assert_muted_empty_state(&harness, &svc);
    assert!(svc.set_app_muted("Kylver", false));
    assert_eq!(svc.snapshot().unread_count, 1);
    assert_eq!(svc.snapshot().history.len(), 1);
}

#[test]
fn clicking_panel_extensions_opens_anchored_popup_within_viewport_and_escape_dismisses() {
    let mut harness = rich_harness();

    for ext_id in [
        "kylver.bluetooth",
        "kylver.audio",
        "kylver.network",
        "kylver.power",
        "kylver.notifications",
    ] {
        check_default_panel(&mut harness, ext_id);
    }

    // `BarMode::StatusBar` renders Luau widgets placed in `Right`; move `kylver.capture` there
    // alongside `kylver.monitor` to verify both click-to-open and right-click panel toggle.
    let mut cfg = harness.hub().snapshot().config;
    cfg.bar.layout = Some(kylver_services::BarLayoutConfig {
        left: Vec::new(),
        center_begin: Vec::new(),
        center: Vec::new(),
        center_end: Vec::new(),
        right: vec!["kylver.capture".to_owned(), "kylver.monitor".to_owned()],
    });
    harness.hub().set_config(cfg);
    harness.settle();

    assert!(
        harness.click_extension("kylver.monitor"),
        "failed to click opt-in bar widget `kylver.monitor`"
    );
    assert_eq!(
        harness.telemetry()["active_popout"].as_str(),
        Some("kylver.monitor")
    );
    let monitor_card = harness
        .element_rect("luau-panel-card:kylver.monitor")
        .expect("expected popup card for kylver.monitor");
    assert_popup_in_viewport("kylver.monitor", monitor_card);
    harness.press_key(Key::Escape);
    assert!(harness.telemetry()["active_popout"].is_null());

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

fn check_default_panel(harness: &mut HeadlessHarness, ext_id: &str) {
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
    assert_popup_in_viewport(&card_key, card_rect);

    harness.press_key(Key::Escape);
    assert!(
        harness.telemetry()["active_popout"].is_null(),
        "Escape must dismiss `{ext_id}` popup"
    );
}

fn assert_popup_in_viewport(key: &str, rect: [f32; 4]) {
    let [x, y, width, height] = rect;
    assert!(
        x >= 0.0 && y >= 0.0 && x + width <= 1440.5 && y + height <= 900.5,
        "popup `{key}` exceeded viewport bounds: {rect:?}"
    );
}

#[test]
fn workspace_pill_click_switches_workspace_and_active_click_cycles_layout() {
    let mut harness = rich_harness();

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
fn osd_volume_keeps_the_meter_still_and_aligns_the_actual_text() {
    let mut harness = rich_harness();
    let mut baseline = None;
    for percent in [1, 33, 34, 66, 67, 100] {
        harness.trigger_event(
            "osd.show",
            json!({ "icon": "volume", "label": "Volume", "percent": percent }),
        );
        let pill = osd_rect(&harness, "pill");
        let icon = osd_rect(&harness, "icon");
        let label = osd_rect(&harness, "label");
        let track = osd_rect(&harness, "progress");
        let layout = [pill, icon, label, track].map(|[x, _, width, _]| (x, width));
        assert_eq!(*baseline.get_or_insert(layout), layout, "{percent}%");

        assert!(icon[0] >= pill[0] && icon[0] + icon[2] <= label[0]);
        let [x, _, w, _] = osd_text_rect(&harness, &format!("{percent}%"));
        let inset = pill[0] + pill[2] - (x + w);
        assert!((inset - 18.0).abs() < 0.1, "{percent}% inset: {inset}");
    }
}

fn osd_rect(harness: &HeadlessHarness, part: &str) -> [f32; 4] {
    harness
        .element_rect(&format!("osd-{part}"))
        .unwrap_or_else(|| panic!("missing OSD {part}"))
}

fn osd_text_rect(harness: &HeadlessHarness, text: &str) -> [f32; 4] {
    let top = osd_rect(harness, "pill")[1];
    harness
        .elements()
        .into_iter()
        .find(|el| el.rect[1] >= top && el.text.as_deref() == Some(text))
        .unwrap_or_else(|| panic!("missing OSD text {text}"))
        .rect
}

#[test]
fn osd_shrinks_the_track_before_the_microphone_label() {
    let mut cfg = offline_config(FixtureProfile::Rich);
    cfg.viewport_size = (320.0, 640.0);
    let mut narrow = HeadlessHarness::new(cfg).expect("narrow OSD harness");
    let mut wide = rich_harness();
    for harness in [&mut narrow, &mut wide] {
        harness.trigger_event(
            "osd.show",
            json!({ "icon": "mic", "label": "Microphone", "percent": 100 }),
        );
    }
    let [x, _, width, _] = osd_rect(&narrow, "pill");
    assert!(x >= 16.0 && x + width <= 304.0, "pill: {x}..{}", x + width);
    let track = osd_rect(&narrow, "progress");
    let full_width = osd_rect(&wide, "progress")[2];
    assert!(track[2] > 0.0 && track[2] < full_width);
    for text in ["Microphone", "100%"] {
        let rendered = osd_text_rect(&narrow, text);
        assert_eq!(rendered[2], osd_text_rect(&wide, text)[2]);
        assert!(rendered[0] + rendered[2] <= track[0] || rendered[0] >= track[0] + track[2]);
    }
}

#[test]
fn osd_hud_renders_on_event_and_auto_dismisses_on_virtual_clock() {
    let mut harness = rich_harness();

    harness.trigger_event(
        "osd.volume",
        json!({ "percent": 65, "muted": false, "label": "Volume" }),
    );
    let texts = visible_texts(&harness);
    assert!(
        texts.iter().any(|t| t.contains("65%")),
        "expected OSD HUD to show 65%, found texts: {texts:?}"
    );

    // Default osd timeout_ms is 1500ms (+ 180ms exit animation); advancing 2.1s auto-dismisses it.
    harness.advance(Duration::from_millis(2100));
    let texts_after = visible_texts(&harness);
    assert!(
        !texts_after.iter().any(|t| t.contains("65%")),
        "expected OSD HUD to auto-dismiss after virtual timeout"
    );
}

#[test]
fn osd_hud_works_with_no_extensions() {
    let mut cfg = offline_config(FixtureProfile::Rich);
    cfg.no_extensions = true;
    let mut harness = HeadlessHarness::new(cfg).expect("no-extensions OSD harness");
    harness.trigger_event(
        "osd.volume",
        json!({ "percent": 55, "muted": false, "label": "Volume" }),
    );
    let texts = visible_texts(&harness);
    assert!(
        texts.iter().any(|t| t.contains("55%")),
        "expected native OSD HUD under --no-extensions, found: {texts:?}"
    );
    harness.advance(Duration::from_millis(2100));
    assert!(
        !visible_texts(&harness).iter().any(|t| t.contains("55%")),
        "expected native OSD HUD under --no-extensions to auto-dismiss"
    );
}

#[test]
fn osd_muted_labels_retained_level_separately_and_auto_dismisses() {
    let mut harness = rich_harness();

    harness.trigger_event(
        "osd.volume",
        json!({ "percent": 0, "muted": false, "label": "Volume" }),
    );
    let zero_texts = visible_texts(&harness);
    assert!(zero_texts.iter().any(|t| t == "Volume"));
    assert!(zero_texts.iter().any(|t| t == "0%"));
    assert!(!zero_texts.iter().any(|t| t.contains("Saved:")));

    harness.trigger_event(
        "osd.volume",
        json!({ "percent": 65, "muted": true, "label": "Volume" }),
    );
    let muted_texts = visible_texts(&harness);
    assert!(
        muted_texts.iter().any(|t| t == "Muted"),
        "expected Muted label, found: {muted_texts:?}"
    );
    assert!(
        muted_texts.iter().any(|t| t == "Saved: 65%"),
        "expected Saved: 65%, found: {muted_texts:?}"
    );
    let muted_rect = osd_text_rect(&harness, "Muted");
    let saved_rect = osd_text_rect(&harness, "Saved: 65%");
    assert!(
        muted_rect[0] + muted_rect[2] < saved_rect[0],
        "Muted {muted_rect:?} overlaps Saved: 65% {saved_rect:?}"
    );
    let track = osd_rect(&harness, "progress");
    assert!(muted_rect[1] + muted_rect[3] <= track[1]);

    harness.advance(Duration::from_millis(2100));
    let after = visible_texts(&harness);
    assert!(
        !after.iter().any(|t| t == "Muted" || t.contains("Saved:")),
        "expected muted OSD HUD to auto-dismiss after timeout, found: {after:?}"
    );
}

struct MutedOsdCase {
    name: &'static str,
    theme_toml: &'static str,
    fonts: (&'static str, &'static str),
    viewport: (f32, f32),
    percent: u32,
}

fn check_muted_osd_case(case: &MutedOsdCase) -> f32 {
    let mut cfg = offline_config(FixtureProfile::Rich);
    cfg.viewport_size = case.viewport;
    cfg.scale = 2.0;
    let mut harness = HeadlessHarness::new(cfg).expect("variant OSD harness");
    harness
        .hub()
        .apply_theme_toml(case.theme_toml)
        .expect("apply variant theme");
    harness.set_font_families(case.fonts.0, case.fonts.1);
    harness.trigger_event(
        "osd.volume",
        json!({ "percent": case.percent, "muted": true, "label": "Volume" }),
    );
    harness.settle();

    let saved = format!("Saved: {}%", case.percent);
    let pill = osd_rect(&harness, "pill");
    assert!(
        pill[0] >= 16.0 && pill[0] + pill[2] <= case.viewport.0 - 16.0,
        "{}: pill {pill:?} outside viewport {:?}",
        case.name,
        case.viewport
    );
    let muted_rect = osd_text_rect(&harness, "Muted");
    let saved_rect = osd_text_rect(&harness, &saved);
    assert!(
        muted_rect[0] + muted_rect[2] < saved_rect[0],
        "{}: Muted {muted_rect:?} overlaps {saved} {saved_rect:?}",
        case.name
    );
    let track = osd_rect(&harness, "progress");
    assert!(
        muted_rect[1] + muted_rect[3] <= track[1],
        "{}: header overlaps progress track",
        case.name
    );
    assert!(
        track[0] >= pill[0] && track[0] + track[2] <= pill[0] + pill[2],
        "{}: track {track:?} outside pill {pill:?}",
        case.name
    );

    if let Ok(dir) = std::env::var("KYLVER_SNAP_DIR") {
        let png = harness.render_software_png().expect("render variant png");
        let path = std::path::PathBuf::from(dir).join(format!("{}.png", case.name));
        std::fs::write(path, png).expect("write variant png");
    }

    saved_rect[2]
}

#[test]
fn osd_muted_variants_fit_without_overlap_across_shape_theme_and_scale() {
    let inter = ("Inter", "JetBrainsMono Nerd Font");
    let firacode = ("FiraCode Nerd Font Propo", "FiraCode Nerd Font Propo");
    let cases = [
        MutedOsdCase {
            name: "muted-65-rounded",
            theme_toml: "preset = \"kylver\"\nroundness = 1.0\n[typography]\nsans = \"Inter\"\nbase_size = 12.0\n",
            fonts: inter,
            viewport: (460.0, 180.0),
            percent: 65,
        },
        MutedOsdCase {
            name: "muted-65-square-firacode",
            theme_toml: "preset = \"kylver\"\nroundness = 0.0\n[typography]\nsans = \"FiraCode Nerd Font Propo\"\nmono = \"FiraCode Nerd Font Propo\"\nbase_size = 12.0\n",
            fonts: firacode,
            viewport: (460.0, 180.0),
            percent: 65,
        },
        MutedOsdCase {
            name: "muted-65-light-square",
            theme_toml: "preset = \"kylver-light\"\nroundness = 0.0\n[typography]\nsans = \"FiraCode Nerd Font Propo\"\nmono = \"FiraCode Nerd Font Propo\"\nbase_size = 12.0\n",
            fonts: firacode,
            viewport: (460.0, 180.0),
            percent: 65,
        },
        MutedOsdCase {
            name: "muted-65-light-rounded",
            theme_toml: "preset = \"kylver-light\"\nroundness = 1.0\n[typography]\nsans = \"Inter\"\nbase_size = 12.0\n",
            fonts: inter,
            viewport: (460.0, 180.0),
            percent: 65,
        },
        MutedOsdCase {
            name: "muted-65-narrow-240",
            theme_toml: "preset = \"kylver\"\nroundness = 1.0\n[typography]\nsans = \"Inter\"\nbase_size = 12.0\n",
            fonts: inter,
            viewport: (240.0, 180.0),
            percent: 65,
        },
        MutedOsdCase {
            name: "muted-100-scaled-narrow",
            theme_toml: "preset = \"kylver\"\nroundness = 1.0\n[typography]\nsans = \"Inter\"\nbase_size = 15.0\n",
            fonts: inter,
            viewport: (320.0, 200.0),
            percent: 100,
        },
    ];

    let widths: Vec<(&str, f32)> = cases
        .iter()
        .map(|case| (case.name, check_muted_osd_case(case)))
        .collect();
    let inter_w = widths
        .iter()
        .find(|(name, _)| *name == "muted-65-rounded")
        .expect("inter Saved: 65% width")
        .1;
    let firacode_w = widths
        .iter()
        .find(|(name, _)| *name == "muted-65-square-firacode")
        .expect("firacode Saved: 65% width")
        .1;
    assert!(
        (firacode_w - inter_w).abs() > 1.0,
        "expected FiraCode Nerd Font Propo metrics to differ from Inter: inter={inter_w}, firacode={firacode_w}"
    );
}

#[test]
fn overlays_scenes_and_only_ext_filter_work_cleanly() {
    let mut harness = rich_harness();

    harness.set_scene("toasts");
    assert_eq!(harness.telemetry()["toasts_visible"], true);

    harness.set_scene("launcher");
    assert_eq!(harness.telemetry()["launcher_visible"], true);
    assert!(harness.element_rect("startmenu-panel").is_some());
    assert!(harness.element_rect("startmenu-pin-shelf").is_some());
    assert!(harness.element_rect("startmenu-all-apps-btn").is_some());
    assert!(harness.element_rect("startmenu-menu-col").is_none());
    let launcher_texts = visible_texts(&harness);
    assert!(
        launcher_texts.iter().any(|t| t == "All apps")
            && launcher_texts.iter().any(|t| t == "Foot Terminal")
            && !launcher_texts.iter().any(|t| t == "Open Windows"),
        "expected pin shelf with All apps and no home app tree, got: {launcher_texts:?}"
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

fn sink_volume(harness: &HeadlessHarness) -> Option<f64> {
    harness
        .hub()
        .snapshot()
        .pipewire
        .default_sink()
        .map(|sink| sink.volume)
}

#[test]
fn audio_wheel_and_slider_move_volume_in_expected_direction() {
    let mut harness = rich_harness();
    let initial_vol = sink_volume(&harness).expect("rich fixture default sink");

    // Single Wayland wheel UP click (`dy = +15.0`) on the audio bar icon MUST increase volume.
    assert!(
        harness.scroll_extension("kylver.audio", 0.0, 15.0),
        "audio bar anchor must exist"
    );
    let after_up = sink_volume(&harness).expect("default sink");
    assert!(
        after_up > initial_vol + 0.01,
        "scrolling wheel UP must increase volume: initial={initial_vol}, after_up={after_up}"
    );

    // Two wheel DOWN clicks (`dy = -15.0` twice) MUST decrease volume below initial.
    assert!(harness.scroll_extension("kylver.audio", 0.0, -15.0));
    assert!(harness.scroll_extension("kylver.audio", 0.0, -15.0));
    let after_down = sink_volume(&harness).expect("default sink");
    assert!(
        after_down < initial_vol - 0.01,
        "scrolling wheel DOWN must decrease volume: initial={initial_vol}, after_down={after_down}"
    );

    // Open the audio panel and drag the output volume slider left (~20%) then right (~80%).
    assert!(harness.click_extension("kylver.audio"));
    let track_rect = harness
        .element_rect("luau:kylver.audio:output_volume_slider-track")
        .expect("output volume slider track must be laid out");
    let mid_y = track_rect[1] + track_rect[3] * 0.5;
    let left_x = track_rect[0] + track_rect[2] * 0.20;
    let right_x = track_rect[0] + track_rect[2] * 0.80;

    // Drag to 20% of 150% max = ~30% (must NOT clamp to 150%!).
    harness.drag_points(right_x, mid_y, left_x, mid_y);
    let vol_low = sink_volume(&harness).expect("default sink");
    assert!(
        (0.15..=0.45).contains(&vol_low),
        "dragging slider left must set low volume (never 150%), got {vol_low}"
    );

    // Drag to 80% of 150% max = ~120%.
    harness.drag_points(left_x, mid_y, right_x, mid_y);
    let vol_high = sink_volume(&harness).expect("default sink");
    assert!(
        vol_high > vol_low + 0.5,
        "dragging slider right must increase volume: low={vol_low}, high={vol_high}"
    );
    assert!(
        (1.05..=1.35).contains(&vol_high),
        "dragging slider to 80% of 0..150% range should land near 1.20, got {vol_high}"
    );
}

#[test]
fn faulty_and_nan_luau_widgets_cannot_crash_the_shell() {
    let tmp = widgets::mixed_extensions();
    let cfg = HarnessConfig {
        extensions_dir: Some(tmp.path().to_path_buf()),
        ..offline_config(FixtureProfile::Minimal)
    };
    let mut harness = HeadlessHarness::new(cfg).expect("shell harness must survive faulty widgets");

    // Triggering the crashing action on `test.hostile` must NOT crash the shell.
    let _ = harness.click_extension("test.hostile");
    harness.settle();

    // Healthy sibling widget must remain visible and rendered cleanly.
    let texts = visible_texts(&harness);
    assert!(
        texts.iter().any(|t| t == "HEALTHY_WIDGET_OK"),
        "healthy sibling widget must stay rendered alongside broken widgets, got: {texts:?}"
    );
}

#[test]
fn component_08_new_panel_and_modal_scenes_render_cleanly_across_profiles_and_software_png() {
    rendering::assert_scenes_registered();
    for profile in FixtureProfile::ALL {
        let mut cfg = offline_config(profile);
        cfg.bar_mode = BarMode::LuauStatusBar;
        cfg.viewport_size = (1280.0, 800.0);
        let mut harness = HeadlessHarness::new(cfg)
            .unwrap_or_else(|err| panic!("failed to initialize harness for {profile:?}: {err}"));
        rendering::check_scenes(&mut harness, profile);
    }
}
