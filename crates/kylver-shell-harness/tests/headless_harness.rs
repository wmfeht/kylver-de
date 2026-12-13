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

    // With BarConfig::default() (layout = None), StatusBar mounts the exact default_bundled()
    // Right-zone widgets in order (`kylver.tray` first) and excludes opt-in bundled widgets.
    let mut right_xs = Vec::new();
    for ext_id in [
        "kylver.tray",
        "kylver.keyboard-layout",
        "kylver.bluetooth",
        "kylver.audio",
        "kylver.network",
        "kylver.notifications",
        "kylver.power",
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
        "kylver.perf",
        "kylver.monitor",
        "kylver.capture",
        "kylver.clipboard",
        "kylver.emojis",
        "kylver.theme-picker",
    ] {
        assert!(
            harness.anchor_rect(opt_in).is_none(),
            "opt-in bundled widget `{opt_in}` must not render on the default bar"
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
        "kylver.bluetooth",
        "kylver.audio",
        "kylver.network",
        "kylver.power",
        "kylver.notifications",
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

    // Opt-in extensions (`kylver.monitor`, `kylver.capture`) render in the bar when added via
    // `bar.layout`; verify both click-to-open and `kylver.capture`'s right-click panel toggle.
    let mut cfg = harness.hub().snapshot().config;
    let mut layout = kylver_services::BarLayoutConfig::default_bundled();
    layout.add_to_zone(kylver_services::BarZone::Right, "kylver.monitor");
    layout.add_to_zone(kylver_services::BarZone::Right, "kylver.capture");
    cfg.bar.layout = Some(layout);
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
    assert!(
        monitor_card[0] >= 0.0
            && monitor_card[1] >= 0.0
            && monitor_card[0] + monitor_card[2] <= 1440.5
            && monitor_card[1] + monitor_card[3] <= 900.5,
        "popup `kylver.monitor` exceeded viewport bounds: {monitor_card:?}"
    );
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

#[test]
fn audio_wheel_and_slider_move_volume_in_expected_direction() {
    let mut harness = HeadlessHarness::new(offline_config(FixtureProfile::Rich))
        .expect("initialize headless harness");

    let initial_vol = harness
        .hub()
        .snapshot()
        .pipewire
        .default_sink()
        .expect("rich fixture default sink")
        .volume;

    // Single Wayland wheel UP click (`dy = +15.0`) on the audio bar icon MUST increase volume.
    assert!(
        harness.scroll_extension("kylver.audio", 0.0, 15.0),
        "audio bar anchor must exist"
    );
    let after_up = harness
        .hub()
        .snapshot()
        .pipewire
        .default_sink()
        .expect("default sink")
        .volume;
    assert!(
        after_up > initial_vol + 0.01,
        "scrolling wheel UP must increase volume: initial={initial_vol}, after_up={after_up}"
    );

    // Two wheel DOWN clicks (`dy = -15.0` twice) MUST decrease volume below initial.
    assert!(harness.scroll_extension("kylver.audio", 0.0, -15.0));
    assert!(harness.scroll_extension("kylver.audio", 0.0, -15.0));
    let after_down = harness
        .hub()
        .snapshot()
        .pipewire
        .default_sink()
        .expect("default sink")
        .volume;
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
    let vol_low = harness
        .hub()
        .snapshot()
        .pipewire
        .default_sink()
        .expect("default sink")
        .volume;
    assert!(
        (0.15..=0.45).contains(&vol_low),
        "dragging slider left must set low volume (never 150%), got {vol_low}"
    );

    // Drag to 80% of 150% max = ~120%.
    harness.drag_points(left_x, mid_y, right_x, mid_y);
    let vol_high = harness
        .hub()
        .snapshot()
        .pipewire
        .default_sink()
        .expect("default sink")
        .volume;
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
    let tmp = tempfile::TempDir::new().expect("tempdir");

    // 1. Healthy sibling bar widget.
    let good_dir = tmp.path().join("good");
    std::fs::create_dir_all(&good_dir).expect("mkdir good");
    std::fs::write(
        good_dir.join("manifest.toml"),
        r#"
id = "test.healthy"
name = "Healthy"
version = "0.1.0"
kinds = ["bar"]
[defaults]
section = "right"
priority = 10
"#,
    )
    .expect("write good manifest");
    std::fs::write(
        good_dir.join("init.luau"),
        r#"
local M = {}
function M.render_bar()
    return ui.text("HEALTHY_WIDGET_OK")
end
return M
"#,
    )
    .expect("write good script");

    // 2. Hostile widget returning NaN/Infinity floats and throwing on action.
    let bad_dir = tmp.path().join("hostile");
    std::fs::create_dir_all(&bad_dir).expect("mkdir hostile");
    std::fs::write(
        bad_dir.join("manifest.toml"),
        r#"
id = "test.hostile"
name = "Hostile"
version = "0.1.0"
kinds = ["bar", "panel"]
[defaults]
section = "right"
priority = 20
"#,
    )
    .expect("write hostile manifest");
    std::fs::write(
        bad_dir.join("init.luau"),
        r#"
local M = {}
function M.render_bar()
    local nan = 0 / 0
    local inf = 1 / 0
    return ui.row({
        gap = nan,
        padding = { top = nan, right = inf, bottom = -inf, left = -5 },
        margin = { top = nan, right = inf, bottom = nan, left = -inf },
        opacity = nan,
        translate_x = nan,
        translate_y = inf,
        on_press = "crash_me",
    }, {
        ui.text("HOSTILE", { font_size = nan }),
    })
end
function M.on_action()
    error("intentional widget runtime crash")
end
return M
"#,
    )
    .expect("write hostile script");

    // 3. Widget that throws immediately during render_bar.
    let throw_dir = tmp.path().join("thrower");
    std::fs::create_dir_all(&throw_dir).expect("mkdir thrower");
    std::fs::write(
        throw_dir.join("manifest.toml"),
        r#"
id = "test.thrower"
name = "Thrower"
version = "0.1.0"
kinds = ["bar"]
[defaults]
section = "right"
priority = 30
"#,
    )
    .expect("write thrower manifest");
    std::fs::write(
        throw_dir.join("init.luau"),
        r#"
local M = {}
function M.render_bar()
    error("render_bar exploded")
end
return M
"#,
    )
    .expect("write thrower script");

    let cfg = HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Minimal),
        extensions_dir: Some(tmp.path().to_path_buf()),
        embedded_fonts: true,
        install_tree_hook: false,
        ..HarnessConfig::default()
    };
    let mut harness = HeadlessHarness::new(cfg).expect("shell harness must survive faulty widgets");

    // Triggering the crashing action on `test.hostile` must NOT crash the shell.
    let _ = harness.click_extension("test.hostile");
    harness.settle();

    // Healthy sibling widget must remain visible and rendered cleanly.
    let texts: Vec<String> = harness
        .elements()
        .into_iter()
        .filter_map(|el| el.text)
        .collect();
    assert!(
        texts.iter().any(|t| t == "HEALTHY_WIDGET_OK"),
        "healthy sibling widget must stay rendered alongside broken widgets, got: {texts:?}"
    );
}

fn assert_non_blank_software_png(
    harness: &HeadlessHarness,
    scene: &str,
    expected_size: (u32, u32),
    required_region: Option<[f32; 4]>,
) {
    assert!(
        harness.instance_count() > 0,
        "scene `{scene}` must emit Rune draw instances"
    );
    for inst in harness.instances() {
        assert!(
            inst.rect.iter().all(|v| v.is_finite()),
            "scene `{scene}` emitted non-finite instance rect: {:?}",
            inst.rect
        );
    }

    let png_bytes = harness
        .render_software_png()
        .unwrap_or_else(|err| panic!("scene `{scene}` software PNG render failed: {err}"));
    assert!(
        png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "scene `{scene}` output must have valid PNG signature"
    );

    let decoded = image::load_from_memory(&png_bytes)
        .unwrap_or_else(|err| panic!("scene `{scene}` PNG decode failed: {err}"))
        .to_rgba8();
    assert_eq!(
        decoded.dimensions(),
        expected_size,
        "scene `{scene}` PNG dimensions mismatch"
    );

    let mut distinct_colors = std::collections::HashSet::new();
    for px in decoded.pixels().step_by(7) {
        distinct_colors.insert(px.0);
        if distinct_colors.len() >= 12 {
            break;
        }
    }
    assert!(
        distinct_colors.len() >= 8,
        "scene `{scene}` software PNG looks blank/flat (only {} distinct sampled colors)",
        distinct_colors.len()
    );

    if let Some([rx, ry, rw, rh]) = required_region {
        let x0 = (rx.max(0.0).floor() as u32).min(expected_size.0);
        let y0 = (ry.max(0.0).floor() as u32).min(expected_size.1);
        let x1 = ((rx + rw).ceil() as u32).min(expected_size.0);
        let y1 = ((ry + rh).ceil() as u32).min(expected_size.1);
        assert!(
            x1 > x0 && y1 > y0,
            "scene `{scene}` required region {rx},{ry},{rw},{rh} is empty inside {expected_size:?}"
        );
        let mut region_colors = std::collections::HashSet::new();
        for y in (y0..y1).step_by(2) {
            for x in (x0..x1).step_by(2) {
                region_colors.insert(decoded.get_pixel(x, y).0);
                if region_colors.len() >= 12 {
                    break;
                }
            }
            if region_colors.len() >= 12 {
                break;
            }
        }
        assert!(
            region_colors.len() >= 8,
            "scene `{scene}` inner rendered region [{rx:.1},{ry:.1},{rw:.1},{rh:.1}] looks blank/flat (only {} distinct colors)",
            region_colors.len()
        );
    }
}

#[test]
fn component_08_new_panel_and_modal_scenes_render_cleanly_across_profiles_and_software_png() {
    let scene_names: Vec<&str> = kylver_shell_harness::scenes::SCENES
        .iter()
        .map(|(name, _)| *name)
        .collect();
    assert_eq!(
        scene_names.len(),
        26,
        "expected all 26 harness scenes to be registered, got {scene_names:?}"
    );
    for required in [
        "panel-bluetooth",
        "panel-media",
        "panel-clock",
        "panel-keyboard-layout",
        "modal-clipboard",
        "modal-theme-picker",
        "modal-emojis",
    ] {
        assert!(
            scene_names.contains(&required),
            "missing required scene `{required}` in SCENES"
        );
    }

    let panel_scenes = [
        ("panel-bluetooth", "kylver.bluetooth"),
        ("panel-media", "kylver.media"),
        ("panel-clock", "kylver.clock"),
        ("panel-keyboard-layout", "kylver.keyboard-layout"),
    ];
    let modal_scenes = [
        (
            "modal-clipboard",
            "kylver.clipboard",
            "luau-modal-card:kylver.clipboard",
        ),
        (
            "modal-theme-picker",
            "kylver.theme-picker",
            "luau-modal-frameless:kylver.theme-picker",
        ),
        (
            "modal-emojis",
            "kylver.emojis",
            "luau-modal-card:kylver.emojis",
        ),
    ];

    for profile in FixtureProfile::ALL {
        let mut cfg = offline_config(profile);
        cfg.bar_mode = BarMode::LuauStatusBar;
        cfg.viewport_size = (1280.0, 800.0);
        let mut harness = HeadlessHarness::new(cfg)
            .unwrap_or_else(|err| panic!("failed to initialize harness for {profile:?}: {err}"));

        let telem = harness.telemetry();
        assert_eq!(
            telem["extension_load_errors"]
                .as_array()
                .map(Vec::len)
                .unwrap_or(usize::MAX),
            0,
            "zero extension load errors required for {profile:?}: {telem:?}"
        );
        assert_eq!(
            telem["loaded_extensions"]
                .as_array()
                .map(Vec::len)
                .unwrap_or(0),
            22,
            "all 22 bundled extensions must load cleanly in {profile:?}"
        );

        // Full 5-zone LuauStatusBar baseline PNG check + default_bundled() widget verification.
        harness.set_scene("bar-luau-full");
        assert!(harness.element_rect("harness-bar-layer").is_some());
        if profile == FixtureProfile::Rich {
            assert_non_blank_software_png(&harness, "bar-luau-full", (1280, 800), None);
        }
        if profile == FixtureProfile::Stress {
            // In `Stress`, indicators (Night Light, Stay Awake, Caps Lock) and MPRIS media are all
            // active, so all 11 canonical `BarLayoutConfig::default_bundled()` widgets render.
            for default_id in [
                "kylver.workspaces",
                "kylver.media",
                "kylver.clock",
                "kylver.indicators",
                "kylver.tray",
                "kylver.keyboard-layout",
                "kylver.bluetooth",
                "kylver.audio",
                "kylver.network",
                "kylver.notifications",
                "kylver.power",
            ] {
                let anchor = harness.anchor_rect(default_id).unwrap_or_else(|| {
                    panic!("default 5-zone bar missing anchor for `{default_id}`")
                });
                assert!(
                    anchor.width > 0.0 && anchor.height > 0.0,
                    "default 5-zone bar widget `{default_id}` has zero anchor: {anchor:?}"
                );
            }
            assert_non_blank_software_png(&harness, "bar-luau-full", (1280, 800), None);
        }

        // All 4 new panel scenes render through LuauPanelSurface within viewport bounds.
        for (scene, ext_id) in panel_scenes {
            harness.set_scene(scene);
            assert_eq!(
                harness.telemetry()["active_popout"].as_str(),
                Some(ext_id),
                "scene `{scene}` ({profile:?}) must activate `{ext_id}` popout"
            );
            let card_key = format!("luau-panel-card:{ext_id}");
            // `kylver.media` intentionally returns `nil` when no MPRIS2 players exist (`Minimal`).
            if scene == "panel-media" && profile == FixtureProfile::Minimal {
                assert!(
                    harness.element_rect(&card_key).is_none(),
                    "panel-media must auto-hide in Minimal profile when no players exist"
                );
                continue;
            }
            let card_rect = harness
                .element_rect(&card_key)
                .unwrap_or_else(|| panic!("scene `{scene}` ({profile:?}) missing `{card_key}`"));
            assert!(
                card_rect[2] > 0.0
                    && card_rect[3] > 0.0
                    && card_rect[0] >= -0.5
                    && card_rect[1] >= -0.5
                    && card_rect[0] + card_rect[2] <= 1280.5
                    && card_rect[1] + card_rect[3] <= 800.5,
                "scene `{scene}` ({profile:?}) popup overflowed viewport: {card_rect:?}"
            );
            if matches!(profile, FixtureProfile::Rich | FixtureProfile::Stress) {
                assert_non_blank_software_png(&harness, scene, (1280, 800), Some(card_rect));
            }
        }

        // All 3 new modal scenes render actual inner modal cards/frameless bodies within viewport
        // bounds with non-trivial rendered pixels inside the modal itself.
        for (scene, ext_id, inner_key) in modal_scenes {
            harness.set_scene(scene);
            assert_eq!(
                harness.telemetry()["active_modal"].as_str(),
                Some(ext_id),
                "scene `{scene}` ({profile:?}) must open `{ext_id}` modal"
            );
            let inner_rect = harness.element_rect(inner_key).unwrap_or_else(|| {
                panic!("scene `{scene}` ({profile:?}) missing inner modal element `{inner_key}`")
            });
            assert!(
                inner_rect[2] >= 120.0
                    && inner_rect[3] >= 80.0
                    && inner_rect[0] >= -0.5
                    && inner_rect[1] >= -0.5
                    && inner_rect[0] + inner_rect[2] <= 1280.5
                    && inner_rect[1] + inner_rect[3] <= 800.5,
                "scene `{scene}` ({profile:?}) inner modal `{inner_key}` has invalid/overflowing bounds: {inner_rect:?}"
            );
            if matches!(profile, FixtureProfile::Rich | FixtureProfile::Minimal) {
                assert_non_blank_software_png(&harness, scene, (1280, 800), Some(inner_rect));
            }
        }
    }
}
