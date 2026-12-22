// SPDX-License-Identifier: MIT

use std::sync::Arc;
use std::time::Instant;

use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_shell_core::CpuPanelRuntime;
use rune::FontSmoothing;

use super::arrangement::rects_overlap_logical;
use super::*;
use crate::host::{InMemorySettingsHost, KylverSettingsHost};
use crate::state::{DISPLAY_REVERT_TIMEOUT_SECS, SettingsPage};
use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

fn display_state() -> SettingsState {
    display_state_for(Arc::new(InMemorySettingsHost::new()))
}

fn display_state_for(host: Arc<InMemorySettingsHost>) -> SettingsState {
    SettingsState::new(host, SettingsPage::Displays)
}

fn make_output(
    name: &str,
    (x, y): (i32, i32),
    (width, height, scale_120): (u32, u32, u32),
    focused: bool,
) -> OutputSummary {
    OutputSummary {
        name: name.to_owned(),
        width,
        height,
        refresh_mhz: 60_000,
        scale_120,
        focused,
        x,
        y,
        transform: 0,
        physical_width_mm: 520,
        physical_height_mm: 300,
        internal: name.starts_with("eDP"),
        make: "Test".to_owned(),
        model: name.to_owned(),
        serial: String::new(),
        description: format!("Test {name}"),
        mirror_of: None,
        available_modes: vec![OutputModeSummary {
            width,
            height,
            refresh_mhz: 60_000,
        }],
        enabled: true,
        active_workspace: 1,
        gamma_controlled: false,
        vrr: VrrMode::Off,
        vrr_capable: false,
        vrr_active: false,
        tearing: TearingPolicy::Off,
        async_flip_capable: false,
        ..OutputSummary::default()
    }
}

#[test]
fn quick_alignment_produces_non_overlapping_logical_coords() {
    let primary = make_output("eDP-1", (0, 0), (1920, 1080, 120), true);
    let secondary = make_output("DP-1", (0, 1080), (2560, 1440, 120), false);
    let outputs = vec![primary.clone(), secondary.clone()];
    let primary_rect = LogicalMonitorRect::from_output(&primary);

    for align in [
        QuickAlign::SnapLeft,
        QuickAlign::SnapRight,
        QuickAlign::AlignTop,
        QuickAlign::CenterVertically,
    ] {
        let (nx, ny) =
            compute_quick_align(&outputs, "DP-1", align).expect("quick align should succeed");
        let mut moved = LogicalMonitorRect::from_output(&secondary);
        moved.x = nx;
        moved.y = ny;
        assert!(
            !rects_overlap_logical(&moved, &primary_rect),
            "{align:?} overlapped primary: moved={moved:?}, primary={primary_rect:?}"
        );
        match align {
            QuickAlign::SnapLeft => assert_eq!(nx, -2560),
            QuickAlign::SnapRight => assert_eq!(nx, 1920),
            QuickAlign::AlignTop => assert_eq!(ny, 0),
            QuickAlign::CenterVertically => assert_eq!(ny, (1080 - 1440) / 2),
        }
    }

    // Three-monitor layout must also remain strictly non-overlapping.
    let third = make_output("HDMI-A-1", (-1920, 0), (1920, 1080, 120), false);
    let three = vec![primary, secondary, third];
    assert_three_monitor_alignment(&three);
}

fn assert_three_monitor_alignment(three: &[OutputSummary]) {
    for align in [
        QuickAlign::SnapLeft,
        QuickAlign::SnapRight,
        QuickAlign::AlignTop,
        QuickAlign::CenterVertically,
    ] {
        let (nx, ny) = compute_quick_align(three, "DP-1", align).expect("3-monitor align succeeds");
        let mut moved = LogicalMonitorRect::from_output(&three[1]);
        moved.x = nx;
        moved.y = ny;
        for peer in [&three[0], &three[2]] {
            let peer_rect = LogicalMonitorRect::from_output(peer);
            assert!(
                !rects_overlap_logical(&moved, &peer_rect),
                "3-monitor {align:?} overlapped {}: moved={moved:?}, peer={peer_rect:?}",
                peer.name
            );
        }
    }
}

fn assert_normalized_rgb(cur: &Color) {
    assert!(cur.r.is_finite() && cur.g.is_finite() && cur.b.is_finite());
    assert!((0.0..=1.0).contains(&cur.r));
    assert!((0.0..=1.0).contains(&cur.g));
    assert!((0.0..=1.0).contains(&cur.b));
}

#[test]
fn kelvin_to_rune_color_is_monotonic_and_finite_across_2500_to_6500() {
    let mut prev = kelvin_to_rune_color(2500);
    assert!(prev.r.is_finite() && prev.g.is_finite() && prev.b.is_finite());
    assert!((prev.a - 1.0).abs() < 1e-6);
    assert!(
        prev.r > prev.g && prev.g > prev.b,
        "2500K should be warm amber"
    );

    for kelvin in (2600..=6500).step_by(100) {
        let cur = kelvin_to_rune_color(kelvin);
        assert_normalized_rgb(&cur);
        assert!(cur.g >= prev.g, "green must be monotonic at {kelvin}K");
        assert!(cur.b >= prev.b, "blue must be monotonic at {kelvin}K");
        prev = cur;
    }

    let daylight = kelvin_to_rune_color(6500);
    assert!(
        daylight.g > 0.95 && daylight.b > 0.90,
        "6500K should be near white"
    );
}

#[test]
fn mode_formatting_scale_conversion_and_night_light_modes() {
    assert_eq!(
        format_mode_label(2560, 1440, 144_000),
        "2560 \u{00D7} 1440 @ 144.0 Hz"
    );
    assert_eq!(
        format_mode_label(1920, 1080, 59_940),
        "1920 \u{00D7} 1080 @ 59.9 Hz"
    );
    assert_eq!(format_mode_label(1920, 1080, 0), "1920 \u{00D7} 1080");

    let mut empty_modes = make_output("DP-1", (0, 0), (3840, 2160, 180), true);
    empty_modes.available_modes.clear();
    let collected = collect_sorted_modes(&empty_modes);
    assert_eq!(collected.len(), 1);
    assert_eq!(collected[0].width, 3840);
    assert_eq!(collected[0].height, 2160);

    for (factor, expected) in [
        (1.0, 120),
        (1.25, 150),
        (1.5, 180),
        (1.75, 210),
        (2.0, 240),
        (0.75, 90),
        (3.0, 360),
        (f64::NAN, 120),
    ] {
        assert_eq!(factor_to_scale_120(factor), expected);
    }
    assert!((scale_120_to_factor(180) - 1.5).abs() < 1e-6);

    assert_schedule_strings();
    let off = NightLightSettings::default();
    let on = toggle_night_light(&off, true);
    assert!(on.enabled);
    assert_eq!(on.mode, "manual");
    let off_again = toggle_night_light(&on, false);
    assert!(!off_again.enabled);
    assert_eq!(off_again.mode, "off");

    let custom = NightLightSettings {
        enabled: true,
        mode: "schedule".to_owned(),
        ..NightLightSettings::default()
    };
    let disabled_custom = toggle_night_light(&custom, false);
    assert!(!disabled_custom.enabled);
    assert_eq!(disabled_custom.mode, "schedule");
    let reenabled_custom = toggle_night_light(&disabled_custom, true);
    assert!(reenabled_custom.enabled);
    assert_eq!(reenabled_custom.mode, "schedule");
}

fn assert_schedule_strings() {
    let schedules = [
        (NightLightSchedule::Manual, "manual"),
        (NightLightSchedule::AutoSolar, "auto-solar"),
        (NightLightSchedule::Custom, "schedule"),
    ];
    for (schedule, mode) in schedules {
        assert_eq!(schedule.as_mode_str(), mode);
    }
    for (schedule, mode) in schedules {
        assert_eq!(NightLightSchedule::from_mode_str(mode), Some(schedule));
    }
    assert_eq!(NightLightSchedule::from_mode_str("off"), None);
}

#[test]
fn search_matches_static_keywords_and_connected_connectors() {
    let state = display_state();

    for query in [
        "night light",
        "ddc",
        "edp-1",
        "dp-1",
        "kelvin",
        "rotation",
        "mirror",
        "arrangement",
        "backlight",
        "schedule",
        "tearing",
        "async page flip",
        "vsync",
    ] {
        assert!(
            matches_search(&state, query),
            "expected displays search to match `{query}`"
        );
    }
    assert!(!matches_search(&state, "bluetooth-pairing-pin"));
}

#[test]
fn headless_cpu_runtime_renders_displays_page_normal_and_with_revert_banner() {
    let state = display_state();

    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
        .expect("create displays settings runtime");
    assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

    let normal_meta = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("render normal displays page")
        .expect("initial frame commits");
    assert!(
        normal_meta.instance_count > 20,
        "expected > 20 rendered instances on normal Displays page, got {}",
        normal_meta.instance_count
    );

    // Activate 15-second revert safety banner and verify clean re-render.
    let mut revert_state = display_state();
    let prev_outputs = revert_state.displays.outputs.clone();
    revert_state.display_revert_pending = Some(DisplayRevertPending {
        previous_outputs: prev_outputs,
        remaining_secs: DISPLAY_REVERT_TIMEOUT_SECS,
        last_tick: Instant::now(),
        compositor_hdr_outputs: BTreeSet::new(),
        pre_hdr_local_revert_outputs: BTreeSet::new(),
        has_local_non_hdr_changes: true,
    });

    let mut rt_revert = CpuPanelRuntime::new(
        APP_ID,
        revert_state,
        view,
        (SETTINGS_WIDTH, SETTINGS_HEIGHT),
        1.0,
    )
    .expect("create displays revert runtime");
    assert_eq!(rt_revert.font_smoothing(), FontSmoothing::Off);

    let revert_meta = rt_revert
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("render displays page with revert banner")
        .expect("revert banner frame commits");
    assert!(
        revert_meta.instance_count > 20,
        "expected > 20 rendered instances with revert banner active, got {}",
        revert_meta.instance_count
    );
    assert!(
        revert_meta.instance_count > normal_meta.instance_count,
        "revert safety banner should emit additional instances ({} vs {})",
        revert_meta.instance_count,
        normal_meta.instance_count
    );
}

#[test]
fn headless_cpu_runtime_handles_empty_displays_and_external_without_ddc() {
    let mut empty_state = display_state();
    empty_state.displays.outputs.clear();
    empty_state.display_draft_outputs.clear();
    empty_state.selected_display_connector = None;

    let mut rt_empty = CpuPanelRuntime::new(
        APP_ID,
        empty_state,
        view,
        (SETTINGS_WIDTH, SETTINGS_HEIGHT),
        1.0,
    )
    .expect("create empty displays runtime");
    assert_eq!(rt_empty.font_smoothing(), FontSmoothing::Off);
    let empty_meta = rt_empty
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("render empty displays page")
        .expect("empty displays frame commits");
    assert!(empty_meta.instance_count > 20);

    // External display without DDC/CI and Night Light off.
    let mut ext_state = display_state();
    ext_state.displays.ddc_brightness.clear();
    ext_state.select_display("DP-1");
    ext_state.displays.night_light.enabled = false;
    ext_state.displays.night_light.mode = "off".to_owned();

    let mut rt_ext = CpuPanelRuntime::new(
        APP_ID,
        ext_state,
        view,
        (SETTINGS_WIDTH, SETTINGS_HEIGHT),
        1.0,
    )
    .expect("create external no-ddc runtime");
    assert_eq!(rt_ext.font_smoothing(), FontSmoothing::Off);
    let ext_meta = rt_ext
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("render external no-ddc page")
        .expect("external no-ddc frame commits");
    assert!(ext_meta.instance_count > 20);
}

#[test]
fn quick_alignment_handles_rotated_transforms_and_fractional_scale() {
    let mut primary = make_output("eDP-1", (0, 0), (2560, 1600, 180), true); // 1.5x -> 1707x1067
    primary.transform = 1; // 90 deg -> logical 1067x1707
    let mut portrait_ext = make_output("DP-1", (0, 2000), (3840, 2160, 150), false); // 1.25x -> 3072x1728
    portrait_ext.transform = 3; // 270 deg -> logical 1728x3072

    let outputs = vec![primary.clone(), portrait_ext.clone()];
    let primary_rect = LogicalMonitorRect::from_output(&primary);
    let sel_rect = LogicalMonitorRect::from_output(&portrait_ext);
    assert_eq!((primary_rect.width, primary_rect.height), (1067, 1707));
    assert_eq!((sel_rect.width, sel_rect.height), (1728, 3072));

    for align in [
        QuickAlign::SnapLeft,
        QuickAlign::SnapRight,
        QuickAlign::AlignTop,
        QuickAlign::CenterVertically,
    ] {
        let (nx, ny) = compute_quick_align(&outputs, "DP-1", align)
            .expect("rotated fractional quick align succeeds");
        let moved = LogicalMonitorRect {
            x: nx,
            y: ny,
            ..sel_rect.clone()
        };
        assert!(
            !rects_overlap_logical(&moved, &primary_rect),
            "rotated {align:?} overlapped primary: moved={moved:?}, primary={primary_rect:?}"
        );
        match align {
            QuickAlign::SnapLeft => assert_eq!(nx, -sel_rect.width),
            QuickAlign::SnapRight => assert_eq!(nx, primary_rect.width),
            QuickAlign::AlignTop => assert_eq!(ny, 0),
            QuickAlign::CenterVertically => {
                assert_eq!(ny, (primary_rect.height - sel_rect.height) / 2);
            }
        }
    }
}

#[test]
fn headless_cpu_runtime_renders_multiple_external_ddc_monitors_and_dirty_search_footer() {
    let mut state = display_state();
    let hdmi = make_output("HDMI-A-1", (3840, 0), (2560, 1440, 120), false);
    state.displays.outputs.push(hdmi.clone());
    state.display_draft_outputs.push(hdmi);
    state.displays.ddc_brightness.insert("DP-1".to_owned(), 75);
    state
        .displays
        .ddc_brightness
        .insert("HDMI-A-1".to_owned(), 60);
    state.select_display("DP-1");

    let mut rt_ddc =
        CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
            .expect("create multi-ddc runtime");
    assert_eq!(rt_ddc.font_smoothing(), FontSmoothing::Off);
    let ddc_meta = rt_ddc
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("render multi-ddc displays page")
        .expect("multi-ddc frame commits");
    assert!(
        ddc_meta.instance_count > 20,
        "expected > 20 instances for multi-DDC page, got {}",
        ddc_meta.instance_count
    );

    // Searching arrangement-only keywords ("position" / "snap") must still surface the
    // Apply/Reset draft actions footer whenever display_draft_outputs is dirty.
    let mut clean_state = display_state();
    clean_state.search_query.replace_text("position");
    let mut clean_menus = Vec::new();
    let clean_sections = build(&clean_state, &mut clean_menus);

    let mut dirty_state = display_state();
    dirty_state.update_display_draft("DP-1", |o| o.x += 40);
    assert!(dirty_state.display_draft_has_changes());
    dirty_state.search_query.replace_text("position");
    let mut dirty_menus = Vec::new();
    let dirty_sections = build(&dirty_state, &mut dirty_menus);
    assert!(
        dirty_sections.len() > clean_sections.len(),
        "dirty arrangement-only search should include standalone draft-actions card ({} vs {})",
        dirty_sections.len(),
        clean_sections.len()
    );

    let mut rt_dirty = CpuPanelRuntime::new(
        APP_ID,
        dirty_state,
        view,
        (SETTINGS_WIDTH, SETTINGS_HEIGHT),
        1.0,
    )
    .expect("create dirty search runtime");
    assert_eq!(rt_dirty.font_smoothing(), FontSmoothing::Off);
    let dirty_meta = rt_dirty
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("render dirty search page")
        .expect("dirty search frame commits");
    assert!(dirty_meta.instance_count > 20);
}

#[test]
fn high_refresh_mode_sorting_deduplication_and_formatting() {
    for (rate, label) in [
        (240_000, "240 Hz"),
        (144_000, "144 Hz"),
        (120_000, "120 Hz"),
        (60_000, "60 Hz"),
        (143_998, "144 Hz"),
        (59_500, "59.5 Hz"),
        (59_940, "59.94 Hz"),
        (239_760, "239.76 Hz"),
        (0, ""),
    ] {
        assert_eq!(format_refresh_label(rate), label);
    }
    let output = high_refresh_output();
    let sorted = collect_sorted_modes(&output);
    let tuples: Vec<(u32, u32, u32)> = sorted
        .iter()
        .map(|m| (m.width, m.height, m.refresh_mhz))
        .collect();
    assert_eq!(
        tuples,
        vec![
            (3840, 2160, 240_000),
            (3840, 2160, 144_000),
            (3840, 2160, 120_000),
            (3840, 2160, 60_000),
            (2560, 1440, 240_000),
            (2560, 1440, 144_000),
            (1920, 1080, 360_000),
        ]
    );

    assert_resolution_rates(&output);
}

fn high_refresh_output() -> OutputSummary {
    let mut output = make_output("DP-1", (0, 0), (3840, 2160, 180), true);
    output.refresh_mhz = 240_000;
    output.available_modes = vec![
        OutputModeSummary {
            width: 3840,
            height: 2160,
            refresh_mhz: 60_000,
        },
        OutputModeSummary {
            width: 1920,
            height: 1080,
            refresh_mhz: 360_000,
        },
        OutputModeSummary {
            width: 3840,
            height: 2160,
            refresh_mhz: 144_000,
        },
        OutputModeSummary {
            width: 3840,
            height: 2160,
            refresh_mhz: 240_000,
        },
        OutputModeSummary {
            width: 3840,
            height: 2160,
            refresh_mhz: 144_000, // duplicate
        },
        OutputModeSummary {
            width: 3840,
            height: 2160,
            refresh_mhz: 120_000,
        },
        OutputModeSummary {
            width: 2560,
            height: 1440,
            refresh_mhz: 144_000,
        },
        OutputModeSummary {
            width: 2560,
            height: 1440,
            refresh_mhz: 240_000,
        },
    ];
    output
}

fn assert_resolution_rates(output: &OutputSummary) {
    assert_eq!(
        collect_refresh_rates_for_resolution(output, 3840, 2160),
        vec![240_000, 144_000, 120_000, 60_000]
    );
    assert_eq!(
        collect_refresh_rates_for_resolution(output, 2560, 1440),
        vec![240_000, 144_000]
    );
    assert_eq!(
        collect_refresh_rates_for_resolution(output, 1920, 1080),
        vec![360_000]
    );
}

#[test]
fn headless_cpu_runtime_surfaces_and_applies_high_refresh_rate_controls() {
    // 1. Default DP-1 fixture (4 native rates: 240, 144, 120, 60 Hz) renders inline segmented
    //    refresh pills and applies high-refresh transitions cleanly.
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = display_state_for(Arc::clone(&host));
    state.select_display("DP-1");
    assert_eq!(
        state.selected_display_draft().map(|o| o.refresh_mhz),
        Some(240_000)
    );

    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
        .expect("create high-refresh displays runtime");
    assert_eq!(rt.font_smoothing(), FontSmoothing::Off);
    let meta = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("render high-refresh displays page")
        .expect("initial high-refresh frame commits");
    assert!(meta.instance_count > 20);
    assert!(
        rt.runtime()
            .find("settings-row-displays-refresh-rate")
            .is_some()
    );
    for idx in 0..4 {
        assert!(
            rt.runtime()
                .find(&format!("displays-refresh-rate-DP-1-{idx}"))
                .is_some(),
            "expected segmented refresh button {idx} for DP-1 (240/144/120/60 Hz)"
        );
    }

    // Stage switch from 240 Hz -> 144 Hz and apply cleanly.
    let _ = rt.update_state(|s, _| {
        s.update_display_draft("DP-1", |out| out.refresh_mhz = 144_000);
        assert!(s.display_draft_has_changes());
        s.apply_display_draft();
        s.keep_display_changes();
        true
    });
    let applied = host
        .load_displays()
        .outputs
        .into_iter()
        .find(|o| o.name == "DP-1")
        .expect("DP-1 after applying 144 Hz");
    assert_eq!(applied.refresh_mhz, 144_000);

    assert_many_rates_menu();
}

fn assert_many_rates_menu() {
    // 2. Output with > 5 refresh rates at native resolution switches cleanly to a choice menu.
    let mut many_state = display_state();
    many_state.select_display("DP-1");
    many_state.update_display_draft("DP-1", |out| {
        out.available_modes = [240_000, 165_000, 144_000, 120_000, 100_000, 60_000]
            .into_iter()
            .map(|refresh_mhz| OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz,
            })
            .collect();
    });
    let mut rt_many = CpuPanelRuntime::new(
        APP_ID,
        many_state,
        view,
        (SETTINGS_WIDTH, SETTINGS_HEIGHT),
        1.0,
    )
    .expect("create many-refresh displays runtime");
    let many_meta = rt_many
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("render many-refresh displays page")
        .expect("many-refresh frame commits");
    assert!(many_meta.instance_count > 20);
    assert!(
        rt_many
            .runtime()
            .find("settings-choice-displays-refresh-rate-DP-1-toggle")
            .is_some()
    );
}

#[test]
fn headless_cpu_runtime_renders_and_applies_screen_tearing_for_capable_and_unsupported_outputs() {
    // 1. Default eDP-1 fixture (`async_flip_capable = false`) renders the tearing row in its
    //    clean unsupported state without interactive segmented buttons or live-only warnings.
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = display_state_for(Arc::clone(&host));
    state.select_display("eDP-1");
    assert!(
        !state
            .selected_display_draft()
            .expect("eDP-1 selected")
            .async_flip_capable
    );

    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
        .expect("create displays tearing runtime");
    let meta = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("render unsupported tearing state")
        .expect("initial frame commits");
    assert!(meta.instance_count > 20);
    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "unexpected live_only_warnings on unsupported tearing output: {:?}",
        rt.runtime().live_only_warnings()
    );
    assert_unsupported_tearing(&rt);

    // 2. Switching to DP-1 (`async_flip_capable = true`) renders all three segmented options
    //    (Off / Fullscreen / Always), applies cleanly, and preserves zero live_only_warnings.
    let _ = rt.update_state(|s, _| {
        s.select_display("DP-1");
        true
    });
    let _ = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("render capable tearing state");
    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "unexpected live_only_warnings on capable tearing output: {:?}",
        rt.runtime().live_only_warnings()
    );
    for idx in 0..3 {
        assert!(
            rt.runtime()
                .find(&format!("displays-tearing-DP-1-{idx}"))
                .is_some(),
            "expected tearing segmented option {idx} on capable output DP-1"
        );
    }

    apply_fullscreen_tearing(&mut rt, &host);
}

fn assert_unsupported_tearing(rt: &CpuPanelRuntime<SettingsState>) {
    assert!(rt.runtime().find("settings-row-displays-tearing").is_some());
    assert!(
        rt.runtime().find("displays-tearing-eDP-1-0").is_none(),
        "unsupported output must not expose interactive tearing toggle buttons"
    );
}

fn apply_fullscreen_tearing(rt: &mut CpuPanelRuntime<SettingsState>, host: &InMemorySettingsHost) {
    // Stage Fullscreen tearing -> apply -> confirm -> verify persisted in host.
    let _ = rt.update_state(|s, _| {
        s.update_display_draft("DP-1", |out| out.tearing = TearingPolicy::Fullscreen);
        assert!(s.display_draft_has_changes());
        s.apply_display_draft();
        s.keep_display_changes();
        true
    });
    let _ = rt
        .step_frame(0.032, PanelGlassSpec::default())
        .expect("render active fullscreen tearing badge");
    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "unexpected live_only_warnings after applying tearing policy: {:?}",
        rt.runtime().live_only_warnings()
    );
    let applied = host
        .load_displays()
        .outputs
        .into_iter()
        .find(|o| o.name == "DP-1")
        .expect("DP-1 after applying tearing");
    assert_eq!(applied.tearing, TearingPolicy::Fullscreen);
}

#[test]
fn optimistic_brightness_holds_prevent_stale_poll_snap_back_and_reconcile_on_error() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host.clone(), SettingsPage::Displays);

    state.set_display_backlight(35);
    state.set_display_ddc_brightness("DP-1", 42);
    assert_eq!(state.displays.backlight.percent, 35);
    assert_eq!(state.displays.ddc_brightness.get("DP-1"), Some(&42));

    // Stale pre-write readbacks (72 for backlight, 80 for DP-1) must NOT snap sliders back.
    host.mutate_displays(|d| {
        d.backlight.percent = 72;
        d.ddc_brightness.insert("DP-1".to_owned(), 80);
    });
    let _ = state.poll_displays();
    assert_eq!(state.displays.backlight.percent, 35);
    assert_eq!(state.displays.ddc_brightness.get("DP-1"), Some(&42));

    // Matching readback clears hold cleanly.
    host.mutate_displays(|d| {
        d.backlight.percent = 35;
        d.ddc_brightness.insert("DP-1".to_owned(), 42);
    });
    let _ = state.poll_displays();
    assert!(state.brightness_holds.is_empty());

    // Host failure clears optimistic value and surfaces error.
    host.set_ddc_brightness_error(Some("write failed".to_owned()));
    state.set_display_ddc_brightness("DP-1", 15);
    assert_eq!(state.displays.ddc_brightness.get("DP-1"), Some(&42));
    assert_eq!(state.save_error.as_deref(), Some("write failed"));
}

#[test]
fn poll_displays_drains_async_brightness_errors_without_clearing_superseded_holds() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host.clone(), SettingsPage::Displays);

    // Failed async write clears the hold and reconciles to host readback.
    state.set_display_ddc_brightness("DP-1", 25);
    host.mutate_displays(|d| {
        d.ddc_brightness.insert("DP-1".to_owned(), 80);
    });
    host.push_async_brightness_error(Some("DP-1".to_owned()), "i2c bus busy".to_owned());
    assert!(state.poll_displays());
    assert_eq!(state.save_error.as_deref(), Some("i2c bus busy"));
    assert_eq!(state.displays.ddc_brightness.get("DP-1"), Some(&80));
    assert!(state.brightness_holds.is_empty());

    // Newer write clears pending stale error for the same target and keeps its hold intact.
    state.save_error = None;
    state.set_display_ddc_brightness("DP-1", 30);
    host.push_async_brightness_error(Some("DP-1".to_owned()), "stale failure".to_owned());
    state.set_display_ddc_brightness("DP-1", 60);
    host.mutate_displays(|d| {
        d.ddc_brightness.insert("DP-1".to_owned(), 80);
    });
    let _ = state.poll_displays();
    assert_eq!(state.save_error, None);
    assert_eq!(state.displays.ddc_brightness.get("DP-1"), Some(&60));

    // When the host still reports an active hold (superseded in-flight write), an async error
    // surfaces in save_error WITHOUT clearing the newer hold.
    host.set_brightness_held(Some("DP-1".to_owned()), true);
    host.push_async_brightness_error(Some("DP-1".to_owned()), "old write failed".to_owned());
    assert!(state.poll_displays());
    assert_eq!(state.save_error.as_deref(), Some("old write failed"));
    assert_eq!(state.displays.ddc_brightness.get("DP-1"), Some(&60));
    assert!(!state.brightness_holds.is_empty());
}

#[test]
fn poll_displays_accepts_post_write_external_hardware_brightness_keys_immediately() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host.clone(), SettingsPage::Displays);

    // Drag backlight (72 -> 25 -> 30) and DDC DP-1 (80 -> 40 -> 35).
    state.set_display_backlight(25);
    state.set_display_backlight(30);
    state.set_display_ddc_brightness("DP-1", 40);
    state.set_display_ddc_brightness("DP-1", 35);

    // Stale pre-write echoes (72 / 80) stay suppressed.
    host.mutate_displays(|d| {
        d.backlight.percent = 72;
        d.ddc_brightness.insert("DP-1".to_owned(), 80);
    });
    let _ = state.poll_displays();
    assert_eq!(state.displays.backlight.percent, 30);
    assert_eq!(state.displays.ddc_brightness.get("DP-1"), Some(&35));

    // External hardware key updates (50 / 55, distinct from pre-write 72 / 80) with no active
    // host hold must clear SettingsState holds and pass through immediately.
    host.mutate_displays(|d| {
        d.backlight.percent = 50;
        d.ddc_brightness.insert("DP-1".to_owned(), 55);
    });
    assert!(state.poll_displays());
    assert_eq!(state.displays.backlight.percent, 50);
    assert_eq!(state.displays.ddc_brightness.get("DP-1"), Some(&55));
    assert!(state.brightness_holds.is_empty());
}

#[test]
fn settings_draft_rescale_reflows_preview_and_applies_flush_positions() {
    let host = Arc::new(InMemorySettingsHost::new());
    host.mutate_displays(|d| {
        d.outputs = vec![
            make_output("eDP-1", (0, 0), (2560, 1600, 120), true),
            make_output("HDMI-A-1", (2560, 0), (3840, 2160, 120), false),
        ];
    });
    let mut state = display_state_for(Arc::clone(&host));

    state.update_display_draft("eDP-1", |o| o.scale_120 = 180);
    let hdmi_draft = state
        .display_draft_outputs
        .iter()
        .find(|o| o.name == "HDMI-A-1")
        .expect("HDMI-A-1 draft");
    assert_eq!((hdmi_draft.x, hdmi_draft.y), (1707, 0));

    host.clear_recorded_monitor_commands();
    state.apply_display_draft();
    let cmds = host.recorded_monitor_commands();
    assert!(cmds.iter().any(|cmd| matches!(
        cmd,
        kylver_protocol::ipc::MonitorCommand::Set {
            name,
            x: Some(1707),
            y: Some(0),
            ..
        } if name == "HDMI-A-1"
    )));
    let applied_hdmi = host
        .load_displays()
        .outputs
        .into_iter()
        .find(|o| o.name == "HDMI-A-1")
        .expect("HDMI-A-1 applied");
    assert_eq!((applied_hdmi.x, applied_hdmi.y), (1707, 0));

    state.revert_display_changes();
    let reverted_hdmi = host
        .load_displays()
        .outputs
        .into_iter()
        .find(|o| o.name == "HDMI-A-1")
        .expect("HDMI-A-1 reverted");
    assert_eq!((reverted_hdmi.x, reverted_hdmi.y), (2560, 0));

    for s120 in (126..=180).step_by(6) {
        state.update_display_draft("eDP-1", |o| o.scale_120 = s120);
        let edp = LogicalMonitorRect::from_output(&state.display_draft_outputs[0]);
        assert_eq!(state.display_draft_outputs[1].x, edp.x + edp.width);
    }
    for s120 in (120..=180).rev().step_by(6) {
        state.update_display_draft("eDP-1", |o| o.scale_120 = s120);
        let edp = LogicalMonitorRect::from_output(&state.display_draft_outputs[0]);
        assert_eq!(state.display_draft_outputs[1].x, edp.x + edp.width);
    }
    assert_eq!(state.display_draft_outputs[1].x, 2560);
}

#[test]
fn settings_draft_preserves_deliberate_position_moves_and_ignores_inactive_edits() {
    let host = Arc::new(InMemorySettingsHost::new());
    host.mutate_displays(|d| {
        let mut disabled = make_output("DP-2", (0, 0), (1920, 1080, 120), false);
        disabled.enabled = false;
        let mut mirrored = make_output("DP-3", (0, 0), (1920, 1080, 120), false);
        mirrored.mirror_of = Some("eDP-1".to_owned());
        d.outputs = vec![
            make_output("eDP-1", (0, 0), (2560, 1600, 120), true),
            make_output("HDMI-A-1", (2560, 0), (3840, 2160, 120), false),
            disabled,
            mirrored,
        ];
    });
    let mut state = display_state_for(Arc::clone(&host));

    state.update_display_draft("HDMI-A-1", |o| o.x = 3000);
    state.update_display_draft("eDP-1", |o| o.scale_120 = 180);
    assert_eq!(state.display_draft_outputs[1].x, 3000);

    state.reset_display_draft();
    state.update_display_draft("eDP-1", |o| {
        o.scale_120 = 180;
        o.x = 100;
    });
    assert_eq!(state.display_draft_outputs[1].x, 2560);

    state.reset_display_draft();
    state.update_display_draft("eDP-1", |o| o.scale_120 = 180);
    assert_eq!(state.display_draft_outputs[1].x, 1707);
    state.update_display_draft("HDMI-A-1", |o| o.x = 2560);
    state.apply_display_draft();
    let hdmi = host
        .load_displays()
        .outputs
        .into_iter()
        .find(|o| o.name == "HDMI-A-1")
        .expect("HDMI-A-1");
    assert_eq!(hdmi.x, 2560);

    state.reset_display_draft();
    state.update_display_draft("DP-2", |o| o.scale_120 = 180);
    state.update_display_draft("DP-3", |o| o.scale_120 = 180);
    assert_eq!(state.display_draft_outputs[1].x, 2560);
}

#[test]
fn failed_multi_monitor_rotation_rolls_back_earlier_output() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = display_state_for(Arc::clone(&host));
    let baseline = host.load_displays().outputs;
    assert_eq!(baseline[0].name, "eDP-1");
    assert_eq!(baseline[1].name, "DP-1");

    host.set_monitor_set_error("DP-1", Some("modeset failed".to_owned()));
    state.update_display_draft("eDP-1", |o| o.transform = 1);
    state.update_display_draft("DP-1", |o| o.transform = 1);
    state.apply_display_draft();

    assert_eq!(state.save_error.as_deref(), Some("modeset failed"));
    assert!(state.display_revert_pending.is_none());
    assert!(state.display_draft_has_changes());
    let after = host.load_displays().outputs;
    assert_eq!(
        (
            after[0].transform,
            after[1].transform,
            state.displays.outputs[0].transform,
            state.displays.outputs[1].transform,
        ),
        (
            baseline[0].transform,
            baseline[1].transform,
            baseline[0].transform,
            baseline[1].transform,
        )
    );
}

#[test]
fn failed_display_apply_with_remaining_changes_arms_revert_and_names_outputs() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = display_state_for(Arc::clone(&host));
    let previous = host.load_displays().outputs;
    assert_eq!(previous[0].name, "eDP-1");
    assert_eq!(previous[1].name, "DP-1");

    // Simulate a partial apply where eDP-1 rotated and rollback failed to restore it.
    host.mutate_displays(|d| {
        if let Some(edp) = d.outputs.iter_mut().find(|o| o.name == "eDP-1") {
            edp.transform = 1;
        }
    });
    state.reconcile_failed_display_apply("dp modeset failed".to_owned(), &previous, &previous);

    let err = state.save_error.as_deref().expect("save_error");
    assert_eq!(err, "dp modeset failed (remaining changes on: eDP-1)");
    let pending = state
        .display_revert_pending
        .as_ref()
        .expect("revert recovery must be armed for remaining output");
    assert!(pending.has_local_non_hdr_changes);

    state.revert_display_changes();
    assert_eq!(host.load_displays().outputs[0].transform, 0);
}

#[test]
fn failed_apply_rollback_preserves_existing_revert_countdown() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = display_state_for(Arc::clone(&host));

    // Apply an initial local non-HDR change on DP-1 and simulate 5s left on its countdown.
    state.update_display_draft("DP-1", |o| o.transform = 1);
    state.apply_display_draft();
    state
        .display_revert_pending
        .as_mut()
        .expect("initial revert countdown armed")
        .remaining_secs = 5;

    // A second apply fails on DP-1 and rolls back cleanly.
    host.set_monitor_set_error("DP-1", Some("modeset failed".to_owned()));
    state.update_display_draft("eDP-1", |o| o.transform = 1);
    state.update_display_draft("DP-1", |o| o.transform = 2);
    state.apply_display_draft();

    assert_eq!(state.save_error.as_deref(), Some("modeset failed"));
    let pending = state
        .display_revert_pending
        .as_ref()
        .expect("existing revert countdown must remain active");
    assert_eq!(pending.remaining_secs, 5);
    assert!(pending.has_local_non_hdr_changes);

    let after = host.load_displays().outputs;
    assert_eq!(after[0].transform, 0);
    assert_eq!(after[1].transform, 1);

    host.set_monitor_set_error("DP-1", None);
    state.revert_display_changes();
    assert_eq!(host.load_displays().outputs[1].transform, 0);
}

#[test]
fn failed_apply_rollback_preserves_active_hdr_revert_countdown() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = display_state_for(Arc::clone(&host));

    state.update_display_draft("DP-1", |o| o.hdr_enabled = true);
    state.apply_display_draft();
    host.mutate_displays(|d| {
        if let Some(dp) = d.outputs.iter_mut().find(|o| o.name == "DP-1") {
            dp.hdr_revert_remaining_secs = Some(5);
        }
    });
    state
        .display_revert_pending
        .as_mut()
        .expect("HDR revert countdown armed")
        .remaining_secs = 5;

    host.set_monitor_set_error("DP-1", Some("modeset failed".to_owned()));
    state.update_display_draft("eDP-1", |o| o.transform = 1);
    state.update_display_draft("DP-1", |o| o.transform = 1);
    state.apply_display_draft();

    assert_eq!(state.save_error.as_deref(), Some("modeset failed"));
    let pending = state
        .display_revert_pending
        .as_ref()
        .expect("HDR revert countdown must remain active");
    assert_eq!(pending.remaining_secs, 5);
    assert!(pending.compositor_hdr_outputs.contains("DP-1"));
    assert_eq!(host.load_displays().outputs[0].transform, 0);
}

#[test]
fn search_matches_render_state_when_no_displays_connected() {
    let mut state = display_state();
    state.displays.outputs.clear();
    state.display_draft_outputs.clear();
    state.selected_display_connector = None;
    state.displays.backlight.available = false;

    for (query, expected) in [
        ("resolution", false),
        ("vrr", false),
        ("autohdr", false),
        ("bt2390", false),
        ("calibration", false),
        ("brightness", false),
        ("night light", true),
        ("arrangement", true),
        ("discord", true),
        ("per-window", true),
    ] {
        let matched = matches_search(&state, query);
        state.search_query.replace_text(query);
        let rendered = build(&state, &mut Vec::new());
        assert_eq!(
            matched, expected,
            "no-display no-backlight matches_search(`{query}`) should be {expected}"
        );
        assert_eq!(
            matched,
            !rendered.is_empty(),
            "no-display no-backlight divergence for `{query}`"
        );
    }

    state.displays.backlight.available = true;
    for (query, expected) in [
        ("brightness", true),
        ("resolution", false),
        ("vrr", false),
        ("autohdr", false),
        ("bt2390", false),
        ("calibration", false),
    ] {
        let matched = matches_search(&state, query);
        state.search_query.replace_text(query);
        let rendered = build(&state, &mut Vec::new());
        assert_eq!(
            matched, expected,
            "no-display backlight matches_search(`{query}`) should be {expected}"
        );
        assert_eq!(
            matched,
            !rendered.is_empty(),
            "no-display backlight divergence for `{query}`"
        );
    }

    let mut dirty = display_state();
    dirty.display_draft_outputs.clear();
    dirty.selected_display_connector = None;
    assert!(dirty.display_draft_has_changes());
    for query in ["resolution", "vrr", "autohdr", "bt2390", "calibration"] {
        let matched = matches_search(&dirty, query);
        dirty.search_query.replace_text(query);
        let rendered = build(&dirty, &mut Vec::new());
        assert_eq!(
            matched,
            !rendered.is_empty(),
            "dirty-draft no-selected divergence for `{query}`"
        );
    }
}
