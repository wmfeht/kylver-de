use super::*;

#[test]
fn is_non_desktop_connector_props_detects_non_zero_property_and_ignores_others() {
    // Explicit non-desktop = 1 (VR headset / HMD) must be skipped.
    assert!(is_non_desktop_connector_props([(
        b"non-desktop".as_slice(),
        1
    )]));
    // Any non-zero value is treated as non-desktop.
    assert!(is_non_desktop_connector_props([
        (b"DPMS".as_slice(), 0),
        (b"non-desktop".as_slice(), 2),
        (b"EDID".as_slice(), 42),
    ]));

    // Desktop display with non-desktop = 0 must NOT be skipped.
    assert!(!is_non_desktop_connector_props([(
        b"non-desktop".as_slice(),
        0
    )]));
    assert!(!is_non_desktop_connector_props([
        (b"DPMS".as_slice(), 3),
        (b"non-desktop".as_slice(), 0),
        (b"CRTC_ID".as_slice(), 51),
    ]));

    // Missing non-desktop property or empty list defaults to desktop display.
    assert!(!is_non_desktop_connector_props([]));
    assert!(!is_non_desktop_connector_props([
        (b"DPMS".as_slice(), 1),
        (b"EDID".as_slice(), 99),
        (b"Content Type".as_slice(), 1),
    ]));

    // Exact property name match only (ignore casing / underscore / prefix variants).
    assert!(!is_non_desktop_connector_props([
        (b"NON-DESKTOP".as_slice(), 1),
        (b"non_desktop".as_slice(), 1),
        (b"non-desktop-extra".as_slice(), 1),
    ]));

    // Unreadable DRM connector properties fail closed to desktop (`false`) without panicking.
    let fake_drm = FakeGammaDrmDevice::new();
    let conn = smithay::reexports::drm::control::connector::Handle::from(
        NonZeroU32::new(77).expect("non-zero connector handle"),
    );
    assert!(!connector_is_non_desktop(&fake_drm, conn));
}

#[test]
fn drm_frame_interval_matches_refresh_rate_and_clamps_floor() {
    let hz_60 = drm_frame_interval(60_000);
    assert_eq!(hz_60, Duration::from_micros(16_666));

    let hz_144 = drm_frame_interval(144_050);
    assert_eq!(hz_144, Duration::from_micros(6_942));

    // Zero or tiny refresh rate clamps cleanly to 1 Hz (never divides by zero).
    let clamped = drm_frame_interval(0);
    assert_eq!(clamped, Duration::from_secs(1));
}

#[test]
fn allocate_connector_crtcs_matches_overlapping_mst_dock_and_handles_starvation() {
    use std::collections::HashSet;

    use super::{ConnectorCrtcCandidate, allocate_connector_crtcs};

    let c1 = test_crtc(10);
    let c2 = test_crtc(20);
    let c3 = test_crtc(30);
    let dp1 = test_connector(101);
    let dp2 = test_connector(102);
    let dp3 = test_connector(103);
    let dp4 = test_connector(104);

    // Overlapping 3-monitor MST hub constraints where naive greedy allocation would assign
    // `dp1 -> c1` and then fail to match `dp2` (which only accepts `c1`). Kuhn's augmenting
    // path must reshuffle `dp1 -> c2`, `dp2 -> c1`, `dp3 -> c3`.
    let mst_three = vec![
        ConnectorCrtcCandidate {
            connector: dp1,
            name: "DP-1".to_owned(),
            possible_crtcs: vec![c1, c2],
        },
        ConnectorCrtcCandidate {
            connector: dp2,
            name: "DP-2".to_owned(),
            possible_crtcs: vec![c1],
        },
        ConnectorCrtcCandidate {
            connector: dp3,
            name: "DP-3".to_owned(),
            possible_crtcs: vec![c2, c3],
        },
    ];

    let matched_three = allocate_connector_crtcs(&mst_three, &[]);
    assert_eq!(matched_three.len(), 3);
    let assigned_crtcs: HashSet<_> = matched_three.iter().map(|&(_, crtc)| crtc).collect();
    assert_eq!(
        assigned_crtcs.len(),
        3,
        "every monitor must get a distinct CRTC"
    );
    assert!(matched_three.contains(&(dp1, c2)));
    assert!(matched_three.contains(&(dp2, c1)));
    assert!(matched_three.contains(&(dp3, c3)));

    // Adding a 4th connected monitor on a 3-CRTC GPU must allocate 3 distinct CRTCs and leave
    // the overflow 4th connector unmatched so the caller registers it disabled.
    let mut mst_four = mst_three;
    mst_four.push(ConnectorCrtcCandidate {
        connector: dp4,
        name: "DP-4".to_owned(),
        possible_crtcs: vec![c1, c2, c3],
    });
    let matched_four = allocate_connector_crtcs(&mst_four, &[]);
    assert_eq!(matched_four.len(), 3);
    assert!(
        matched_four.iter().all(|&(conn, _)| conn != dp4),
        "4th overflow monitor must remain unassigned under 3-CRTC starvation"
    );
}

#[test]
fn allocate_connector_crtcs_preserves_existing_bindings_during_hotplug_without_flicker() {
    use super::{ConnectorCrtcCandidate, allocate_connector_crtcs};

    let c1 = test_crtc(1);
    let c2 = test_crtc(2);
    let edp1 = test_connector(11);
    let dp1 = test_connector(12);
    let hdmi1 = test_connector(13);

    // `eDP-1` is already active on `c1`. When `DP-1` (accepting [c1, c2]) and `HDMI-A-1`
    // (accepting only [c1]) are hotplugged, `eDP-1` MUST keep `c1` (zero flicker), `DP-1`
    // takes `c2`, and `HDMI-A-1` cannot evict locked `eDP-1`.
    let candidates = vec![
        ConnectorCrtcCandidate {
            connector: edp1,
            name: "eDP-1".to_owned(),
            possible_crtcs: vec![c1, c2],
        },
        ConnectorCrtcCandidate {
            connector: dp1,
            name: "DP-1".to_owned(),
            possible_crtcs: vec![c1, c2],
        },
        ConnectorCrtcCandidate {
            connector: hdmi1,
            name: "HDMI-A-1".to_owned(),
            possible_crtcs: vec![c1],
        },
    ];

    let existing = vec![(edp1, c1)];
    let after_hotplug = allocate_connector_crtcs(&candidates, &existing);
    assert_eq!(after_hotplug, vec![(edp1, c1), (dp1, c2)]);

    // Once `eDP-1` is unplugged, `c1` is freed for `HDMI-A-1` while `DP-1` remains locked on
    // `c2` with zero modeset/flicker.
    let after_unplug_candidates = vec![candidates[1].clone(), candidates[2].clone()];
    let after_unplug = allocate_connector_crtcs(&after_unplug_candidates, &after_hotplug);
    assert_eq!(after_unplug, vec![(dp1, c2), (hdmi1, c1)]);
}

fn mode_cand(
    size: (u16, u16),
    refresh_mhz: i32,
    preferred: bool,
    interlaced: bool,
) -> super::DrmModeCandidate {
    super::DrmModeCandidate {
        width: size.0,
        height: size.1,
        refresh_mhz,
        preferred,
        interlaced,
    }
}

#[test]
fn select_best_mode_prefers_highest_refresh_at_native_resolution() {
    use super::select_best_mode_index;

    // Monitor advertises 4K@60Hz as EDID PREFERRED alongside 4K@144Hz, 4K@240Hz,
    // and a lower-res 1080p@360Hz mode: must pick native 4K@240Hz.
    let modes = vec![
        mode_cand((3840, 2160), 60_000, true, false),
        mode_cand((3840, 2160), 120_000, false, false),
        mode_cand((3840, 2160), 144_000, false, false),
        mode_cand((3840, 2160), 240_000, false, false),
        mode_cand((2560, 1440), 300_000, false, false),
        mode_cand((1920, 1080), 360_000, false, false),
    ];
    assert_eq!(select_best_mode_index(&modes), Some(3));

    // Native 1440p monitor whose EDID also exposes a downscaled 4K@30Hz HDMI mode:
    // must stick to native EDID PREFERRED resolution (2560x1440) and pick 240Hz there.
    let native_1440p = vec![
        mode_cand((3840, 2160), 30_000, false, false),
        mode_cand((2560, 1440), 60_000, true, false),
        mode_cand((2560, 1440), 144_000, false, false),
        mode_cand((2560, 1440), 240_000, false, false),
        mode_cand((1920, 1080), 360_000, false, false),
    ];
    assert_eq!(select_best_mode_index(&native_1440p), Some(3));

    assert_eq!(select_best_mode_index(&[]), None);
}

#[test]
fn select_best_mode_prefers_progressive_over_interlaced_and_handles_missing_preferred() {
    use super::select_best_mode_index;

    // Interlaced 120Hz must NOT override progressive 60Hz at native resolution.
    let interlaced_high = vec![
        mode_cand((1920, 1080), 60_000, true, false),
        mode_cand((1920, 1080), 120_000, false, true),
    ];
    assert_eq!(select_best_mode_index(&interlaced_high), Some(0));

    // Even if EDID flagged an interlaced mode PREFERRED, progressive at native resolution wins.
    let preferred_interlaced = vec![
        mode_cand((1920, 1080), 60_000, true, true),
        mode_cand((1920, 1080), 144_000, false, false),
    ];
    assert_eq!(select_best_mode_index(&preferred_interlaced), Some(1));

    // No PREFERRED flag at all: pick highest progressive resolution, then highest refresh.
    // An interlaced 4K mode must not beat progressive 1440p, and lower-res 1080p@240Hz
    // must not override 1440p@165Hz.
    let no_preferred = vec![
        mode_cand((1920, 1080), 240_000, false, false),
        mode_cand((2560, 1440), 60_000, false, false),
        mode_cand((2560, 1440), 165_000, false, false),
        mode_cand((3840, 2160), 60_000, false, true),
    ];
    assert_eq!(select_best_mode_index(&no_preferred), Some(2));

    // Interlaced-only connector still selects highest resolution + refresh cleanly.
    let interlaced_only = vec![
        mode_cand((1280, 720), 60_000, false, true),
        mode_cand((1920, 1080), 50_000, false, true),
        mode_cand((1920, 1080), 60_000, false, true),
    ];
    assert_eq!(select_best_mode_index(&interlaced_only), Some(2));

    // Exact tie at native resolution + refresh prefers the EDID PREFERRED timing.
    let tie_prefers_preferred = vec![
        mode_cand((3840, 2160), 144_000, false, false),
        mode_cand((3840, 2160), 144_000, true, false),
    ];
    assert_eq!(select_best_mode_index(&tie_prefers_preferred), Some(1));
}

#[test]
fn resolve_mode_with_saved_respects_monitors_toml_override_and_defaults_to_high_refresh() {
    use super::{resolve_mode_index_with_saved, select_best_mode_index};
    use crate::monitors::SavedMonitorConfig;

    let modes = vec![
        mode_cand((3840, 2160), 60_000, true, false),   // 0
        mode_cand((3840, 2160), 120_000, false, false), // 1
        mode_cand((3840, 2160), 144_000, false, false), // 2
        mode_cand((3840, 2160), 240_000, false, false), // 3 (default preferred)
        mode_cand((2560, 1440), 60_000, false, false),  // 4
        mode_cand((2560, 1440), 144_000, false, false), // 5
        mode_cand((2560, 1440), 240_000, false, true),  // 6 (interlaced)
    ];
    let preferred_idx = select_best_mode_index(&modes).expect("preferred mode");
    assert_eq!(preferred_idx, 3);
    assert_eq!(
        resolve_mode_index_with_saved(&modes, preferred_idx, None),
        3
    );

    let saved = |width, height, refresh_mhz| SavedMonitorConfig {
        name: "DP-1".to_owned(),
        width,
        height,
        refresh_mhz,
        ..SavedMonitorConfig::default()
    };

    // Layout-only entry still defaults to native 4K@240Hz.
    let layout_only = SavedMonitorConfig {
        scale_120: Some(180),
        x: Some(0),
        y: Some(0),
        ..saved(None, None, None)
    };
    assert_eq!(
        resolve_mode_index_with_saved(&modes, preferred_idx, Some(&layout_only)),
        3
    );

    // Explicit 4K@60Hz override wins over 4K@240Hz default.
    let explicit_60hz = saved(Some(3840), Some(2160), Some(60_000));
    assert_eq!(
        resolve_mode_index_with_saved(&modes, preferred_idx, Some(&explicit_60hz)),
        0
    );

    // Explicit 1440p without refresh picks highest progressive (144Hz, NOT interlaced 240Hz).
    let explicit_1440p = saved(Some(2560), Some(1440), None);
    assert_eq!(
        resolve_mode_index_with_saved(&modes, preferred_idx, Some(&explicit_1440p)),
        5
    );

    // Refresh-only override applies at native resolution; stale resolution falls back to 4K@240Hz.
    let explicit_refresh = saved(None, None, Some(120_000));
    assert_eq!(
        resolve_mode_index_with_saved(&modes, preferred_idx, Some(&explicit_refresh)),
        1
    );
    let stale_mode = saved(Some(5120), Some(2880), Some(60_000));
    assert_eq!(
        resolve_mode_index_with_saved(&modes, preferred_idx, Some(&stale_mode)),
        3
    );
}

#[test]
fn build_mode_summaries_deduplicates_drops_shadowed_interlaced_and_orders_native_first() {
    use kylver_protocol::ipc::OutputModeSummary;

    use super::{build_mode_summaries, select_best_mode_index};

    let modes = vec![
        mode_cand((3840, 2160), 60_000, true, false),
        mode_cand((3840, 2160), 144_000, false, false),
        mode_cand((3840, 2160), 240_000, false, false),
        mode_cand((3840, 2160), 144_000, false, false), // exact duplicate
        mode_cand((3840, 2160), 120_000, false, false),
        mode_cand((1920, 1080), 60_000, false, true), // shadowed by progressive 1080p
        mode_cand((1920, 1080), 120_000, false, true), // shadowed by progressive 1080p
        mode_cand((1920, 1080), 60_000, false, false),
        mode_cand((1920, 1080), 240_000, false, false),
        mode_cand((720, 480), 60_000, false, true), // interlaced-only resolution retained
    ];
    let best = modes[select_best_mode_index(&modes).expect("best mode")];
    let summaries = build_mode_summaries(&modes, best);

    assert_eq!(
        summaries,
        vec![
            OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz: 240_000,
            },
            OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz: 144_000,
            },
            OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz: 120_000,
            },
            OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz: 60_000,
            },
            OutputModeSummary {
                width: 1920,
                height: 1080,
                refresh_mhz: 240_000,
            },
            OutputModeSummary {
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
            },
            OutputModeSummary {
                width: 720,
                height: 480,
                refresh_mhz: 60_000,
            },
        ]
    );
}

#[test]
fn compute_mode_refresh_mhz_handles_exact_ntsc_high_refresh_interlace_and_fallback() {
    let timing =
        |clock_khz, htotal, vtotal, vscan, vrefresh, interlaced, doublescan| ModeTimingSpec {
            clock_khz,
            htotal,
            vtotal,
            vscan,
            vrefresh,
            interlaced,
            doublescan,
        };

    // 1920x1080 @ 60.000 Hz CEA-861 timing.
    assert_eq!(
        compute_mode_refresh_mhz(timing(148_500, 2200, 1125, 0, 60, false, false)),
        60_000
    );
    // 1920x1080 @ 59.940 Hz NTSC timing.
    assert_eq!(
        compute_mode_refresh_mhz(timing(148_352, 2200, 1125, 0, 60, false, false)),
        59_940
    );
    // 3840x2160 @ 240.000 Hz timing.
    assert_eq!(
        compute_mode_refresh_mhz(timing(2_112_000, 4000, 2200, 0, 240, false, false)),
        240_000
    );
    // Interlaced timing doubles field rate; doublescan halves; vscan divides.
    assert_eq!(
        compute_mode_refresh_mhz(timing(74_250, 2200, 1125, 0, 60, true, false)),
        60_000
    );
    assert_eq!(
        compute_mode_refresh_mhz(timing(148_500, 2200, 1125, 0, 30, false, true)),
        30_000
    );
    assert_eq!(
        compute_mode_refresh_mhz(timing(148_500, 2200, 1125, 2, 30, false, false)),
        30_000
    );
    // Zero clock falls back to vrefresh * 1000.
    assert_eq!(
        compute_mode_refresh_mhz(timing(0, 0, 0, 0, 144, false, false)),
        144_000
    );
}
