// SPDX-License-Identifier: MIT

//! Offline mixer regressions, including unity with the thumb exactly on the reference.

use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};
use rune::ElementInfo;

fn studio_panel() -> Vec<ElementInfo> {
    HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Stress),
        bar_mode: BarMode::LuauStatusBar,
        open_panel: Some("kylver.audio".into()),
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: true,
        ..HarnessConfig::default()
    })
    .expect("offline audio panel")
    .elements()
}

fn element<'a>(panel: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    let key = format!("luau:kylver.audio:{key}");
    panel
        .iter()
        .find(|el| el.key.as_deref() == Some(&key))
        .unwrap_or_else(|| panic!("missing {key}"))
}

#[test]
fn mixer_names_each_slider_and_marks_unity_only_on_boosted_tracks() {
    let panel = studio_panel();
    for (key, name) in [
        ("output_volume_slider", "Output"),
        ("stream_volume:70", "Spotify"),
        ("stream_volume:71", "Firefox"),
        ("input_volume_slider", "Input"),
    ] {
        let track = element(&panel, &format!("{key}-track"));
        assert_eq!(track.role, "slider");
        assert!(
            track
                .accessible_name
                .as_deref()
                .is_some_and(|n| n.contains(name)),
            "expected {name} in {:?}",
            track.accessible_name
        );
        assert_eq!(element(&panel, key).rect[1], track.rect[1]);
        if key != "input_volume_slider" {
            let [x, y, w, _] = element(&panel, &format!("{key}-tick-0")).rect;
            let thumb = element(&panel, &format!("{key}-thumb")).rect;
            let unity = track.rect[0] + track.rect[2] * 2.0 / 3.0;
            assert!((x + w / 2.0 - unity).abs() <= 1.0);
            assert!(y >= thumb[1] + thumb[3]);
            let label = element(&panel, &format!("{key}-tick-label-0"));
            assert_eq!(label.text.as_deref(), Some("100%"));
            assert!(label.rect[1] > y);
            assert!((label.rect[0] + label.rect[2] / 2.0 - unity).abs() <= 1.0);
        }
    }
    assert!(
        !panel
            .iter()
            .any(|el| el.key.as_deref() == Some("luau:kylver.audio:input_volume_slider-tick-0"))
    );
}

#[test]
fn studio_monitor_line_out_and_hdmi_have_distinct_connector_icons() {
    let panel = studio_panel();
    for (key, glyph) in [("sink:40", "󰓃"), ("sink:41", "󰡁")] {
        let [_, y, _, h] = element(&panel, key).rect;
        assert!(
            panel.iter().any(|el| {
                el.text.as_deref() == Some(glyph) && (y..y + h).contains(&el.rect[1])
            }),
            "missing {glyph} in {key}"
        );
    }
}
