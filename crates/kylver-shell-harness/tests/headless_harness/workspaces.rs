// SPDX-License-Identifier: MIT

use kylver_services::BarLayoutConfig;

use super::{BarEdge, BarMode, FixtureProfile, HeadlessHarness, offline_config};

fn stress_bar(edge: BarEdge, size: (f32, f32)) -> HeadlessHarness {
    let mut cfg = offline_config(FixtureProfile::Stress);
    cfg.bar_mode = BarMode::LuauStatusBar;
    cfg.edge = Some(edge);
    cfg.viewport_size = size;
    let mut harness = HeadlessHarness::new(cfg).expect("stress bar");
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

fn assert_disjoint(harness: &HeadlessHarness, edge: BarEdge) {
    let axis = usize::from(edge.is_vertical());
    let bar = harness.element_rect("bar:DP-1").expect("bar");
    let mut end = bar[axis];
    for id in [
        "workspaces",
        "media",
        "clock",
        "indicators",
        "tray",
        "keyboard-layout",
        "bluetooth",
        "audio",
        "network",
        "notifications",
        "power",
    ] {
        let Some(rect) = harness.element_rect(&format!("luau-bar-anchor:kylver.{id}")) else {
            assert!(
                harness.element_rect("bar-overflow-btn").is_some(),
                "missing {id} on {edge:?} without overflow button"
            );
            continue;
        };
        assert!(
            rect[axis] >= end - 0.5,
            "{edge:?} {id}: {rect:?} after {end}"
        );
        end = rect[axis] + rect[axis + 2];
    }
    assert!(end <= bar[axis] + bar[axis + 2] + 0.5);
}

#[test]
fn narrow_badge_tap_cycles_layout() {
    let mut harness = stress_bar(BarEdge::Top, (800.0, 600.0));
    assert_eq!(harness.telemetry()["active_layout"], "kylver.dwindle");
    harness.click_point(255.0, 15.0);
    let state = harness.telemetry();
    assert_eq!(state["active_layout"], "kylver.master");
    assert_eq!(state["active_workspace"], 1);
    assert!(state["active_popout"].is_null());
    assert_disjoint(&harness, BarEdge::Top);
}

#[test]
fn short_workspace_tap_switches_workspace() {
    let mut harness = stress_bar(BarEdge::Left, (960.0, 540.0));
    assert_eq!(harness.telemetry()["active_workspace"], 1);
    harness.click_point(16.0, 176.0);
    let state = harness.telemetry();
    assert_eq!(state["active_workspace"], 8);
    assert!(state["active_popout"].is_null());
    assert_disjoint(&harness, BarEdge::Left);
}

#[test]
fn ten_slots_leave_separate_targets_for_the_badge_and_tray() {
    for (edge, size) in [
        (BarEdge::Bottom, (800.0, 600.0)),
        (BarEdge::Right, (960.0, 540.0)),
    ] {
        let mut harness = stress_bar(edge, size);
        harness.trigger_event(
            "compositor.changed",
            serde_json::json!({"workspace_count": 10}),
        );
        assert!(
            harness
                .element_rect("luau-bar:kylver.workspaces:ws-10")
                .is_some()
        );
        assert_disjoint(&harness, edge);
        assert!(harness.click_key("luau-bar:kylver.workspaces:ws-layout-badge"));
        assert_eq!(
            harness.telemetry()["active_layout"],
            "kylver.master",
            "{edge:?}"
        );
        assert!(harness.telemetry()["active_popout"].is_null());
        if !harness.click_key("luau-bar:kylver.tray:tray-chevron") {
            assert!(harness.click_key("bar-overflow-btn"));
            harness.settle();
            assert!(harness.click_key("bar-overflow-item:kylver.tray"));
            harness.settle();
        }
        assert_eq!(harness.telemetry()["active_popout"], "kylver.tray");
    }
}

#[test]
fn compact_workspace_buttons_switch_to_their_own_ids() {
    for (edge, size) in [
        (BarEdge::Top, (800.0, 600.0)),
        (BarEdge::Left, (960.0, 540.0)),
    ] {
        let mut harness = stress_bar(edge, size);
        for id in (2..=10).chain([1]) {
            // A switch publishes the fixture's default count again.
            harness.trigger_event(
                "compositor.changed",
                serde_json::json!({"workspace_count": 10}),
            );
            assert!(harness.click_key(&format!("luau-bar:kylver.workspaces:ws-{id}")));
            assert_eq!(harness.telemetry()["active_workspace"], id, "{edge:?}");
        }
    }
}

#[test]
fn crowded_media_and_clock_keep_distinct_clicks() {
    for (edge, size) in [
        (BarEdge::Top, (800.0, 600.0)),
        (BarEdge::Left, (960.0, 540.0)),
    ] {
        let mut harness = stress_bar(edge, size);
        for id in ["kylver.media", "kylver.clock"] {
            assert!(harness.click_extension(id));
            assert_eq!(harness.telemetry()["active_popout"], id, "{edge:?}");
            harness.press_key(rune::Key::Escape);
        }
    }
}
