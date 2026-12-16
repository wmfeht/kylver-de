use super::*;
use kylver_services::BarLayoutConfig;

fn stress_bar(edge: BarEdge) -> HeadlessHarness {
    HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Stress),
        bar_mode: BarMode::LuauStatusBar,
        viewport_size: (960.0, 540.0),
        edge: Some(edge),
        embedded_fonts: true,
        extensions_dir: Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")),
        ..HarnessConfig::default()
    })
    .expect("stress bar")
}

fn check_workspace_strip(layout: BarLayoutConfig) {
    let mut harness = stress_bar(BarEdge::Left);
    let mut config = harness.live_state.hub.snapshot().config;
    config.bar.layout = Some(layout);
    harness.live_state.hub.set_config(config);
    harness.settle();

    let strip = harness.anchor_rect("kylver.workspaces").expect("strip");
    assert!(harness.click_key("luau-bar:kylver.workspaces:ws-8"));
    assert_eq!(harness.telemetry()["active_workspace"], 8, "{strip:?}");
    let before = harness.telemetry()["active_layout"].clone();
    assert!(harness.click_key("luau-bar:kylver.workspaces:ws-layout-badge"));
    let after = harness.telemetry();
    assert_ne!(after["active_layout"], before, "{strip:?}");
    assert!(after["active_popout"].is_null());
}

#[test]
fn center_end_workspaces_fit_between_clock_and_tray() {
    let defaults = BarLayoutConfig::default_bundled();
    check_workspace_strip(BarLayoutConfig {
        center: defaults.center,
        center_end: defaults.left,
        right: defaults.right,
        ..Default::default()
    });
}

#[test]
fn center_begin_workspaces_fit_between_tray_and_clock() {
    let defaults = BarLayoutConfig::default_bundled();
    check_workspace_strip(BarLayoutConfig {
        left: defaults.right,
        center_begin: defaults.left,
        center: defaults.center,
        ..Default::default()
    });
}

#[test]
fn collapsed_indicators_release_their_popup_anchor_until_visible_again() {
    let mut harness = stress_bar(BarEdge::Top);
    let id = "kylver.indicators";
    assert!(harness.anchor_rect(id).is_some());
    harness.set_scene("bar-left");
    let rect = harness
        .element_rect("luau-bar-anchor:kylver.indicators")
        .expect("collapsed indicators");
    assert_eq!(rect[3], 0.0);
    assert_eq!(harness.anchor_rect(id), None);
    harness.set_scene("bar");
    assert!(harness.anchor_rect(id).is_some());
}
