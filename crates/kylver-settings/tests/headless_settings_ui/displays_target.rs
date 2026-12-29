// SPDX-License-Identifier: MIT

use super::*;
use kylver_protocol::ipc::{OutputModeSummary, OutputSummary};
use kylver_settings::display_identity::display_identities;
use kylver_settings::pages::displays::{
    QuickAlign, collect_unique_resolutions, compute_quick_align, format_resolution_label,
    pick_refresh_rate_for_resolution, reference_output,
};
use kylver_settings::search::SearchQuery;
use kylver_settings::search_results::collect_search_results;

fn has_key(rt: &Panel, key: &str) -> bool {
    rt.runtime()
        .elements()
        .iter()
        .any(|el| !el.exiting && el.key.as_deref() == Some(key))
}

fn element_label(rt: &Panel, key: &str) -> Option<String> {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .and_then(|el| el.label)
}

fn has_text_containing(rt: &Panel, needle: &str) -> bool {
    rt.runtime()
        .elements()
        .iter()
        .any(|el| !el.exiting && el.text.as_deref().is_some_and(|t| t.contains(needle)))
}

fn click_key(rt: &mut Panel, key: &str) {
    let (x, y) = rt
        .runtime()
        .find(key)
        .unwrap_or_else(|| panic!("missing element `{key}`"));
    rt.pointer_move(x, y);
    rt.pointer_button(x, y, PointerButton::Primary, true);
    rt.pointer_button(x, y, PointerButton::Primary, false);
    let _ = step_expect_frame(rt, &format!("after clicking `{key}`"));
}

struct ExternalSpec {
    name: &'static str,
    serial: &'static str,
    x: i32,
}

fn make_external(spec: ExternalSpec) -> OutputSummary {
    OutputSummary {
        name: spec.name.to_owned(),
        width: 3840,
        height: 2160,
        refresh_mhz: 144_000,
        scale_120: 180,
        x: spec.x,
        y: 0,
        make: "LG Electronics".to_owned(),
        model: "27GN950".to_owned(),
        serial: spec.serial.to_owned(),
        description: "LG UltraGear 27GN950".to_owned(),
        available_modes: vec![
            OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz: 144_000,
            },
            OutputModeSummary {
                width: 2560,
                height: 1440,
                refresh_mhz: 144_000,
            },
            OutputModeSummary {
                width: 2560,
                height: 1440,
                refresh_mhz: 60_000,
            },
        ],
        enabled: true,
        ..OutputSummary::default()
    }
}

fn assert_selected_connector(rt: &mut Panel, expected: &str) {
    assert_eq!(
        rt.inspect_state(|s| s.selected_display_connector.clone()),
        Some(expected.to_owned()),
    );
}

fn assert_no_map_or_align(rt: &Panel) {
    assert!(!has_key(rt, "displays-arrangement-canvas"));
    assert!(!has_key(rt, "displays-quick-align-row"));
    assert!(!has_key(rt, "settings-row-displays-position-x"));
}

fn assert_no_selected_display_controls(rt: &Panel) {
    for key in [
        "settings-row-displays-scale-presets",
        "settings-row-displays-mode",
        "displays-quick-align-row",
        "displays-arrangement-canvas",
        "settings-row-displays-position-x",
    ] {
        assert!(
            !has_key(rt, key),
            "monitor search leaked unselected-target control `{key}`"
        );
    }
}

fn assert_explicit_dp1_hit_only(rt: &mut Panel) {
    assert_selected_connector(rt, "eDP-1");
    assert!(
        has_key(rt, "settings-search-result-display-output-DP-1"),
        "monitor search missing explicit DP-1 hit"
    );
    assert_no_selected_display_controls(rt);
    assert!(
        !has_key(rt, "settings-empty-search"),
        "monitor search unexpectedly showed empty state"
    );
}

fn assert_dp1_selected_after_click(rt: &mut Panel) {
    assert_selected_connector(rt, "DP-1");
    let cleared = rt.inspect_state(|s| s.search_query.text.is_empty());
    let has_scale = has_key(rt, "settings-row-displays-scale-presets");
    let has_label = has_text_containing(rt, "2 \u{00B7} LG Electronics 27GN950 \u{00B7} DP-1");
    assert!(
        cleared && has_scale && has_label,
        "cleared={cleared} scale={has_scale} label={has_label}"
    );
}

#[test]
fn model_search_offers_explicit_selection_and_edits_only_selected_monitor() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Displays, (MIN_WIDTH, MIN_HEIGHT));
    let edp_before = host.load_displays().outputs[0].scale_120;
    let dp_before = host.load_displays().outputs[1].scale_120;

    for query in ["DP-1", "LG-950-0042", "27GN950"] {
        let _ = rt.update_state(|s, _| {
            s.select_display("eDP-1");
            s.search_query.replace_text(query);
            true
        });
        let _ = step_expect_frame(&mut rt, &format!("search {query} with eDP-1 selected"));
        assert_explicit_dp1_hit_only(&mut rt);
    }

    click_key(&mut rt, "settings-search-result-display-output-DP-1");
    assert_dp1_selected_after_click(&mut rt);

    let _ = rt.update_state(|s, _| {
        s.update_display_draft("DP-1", |o| o.scale_120 = 240);
        true
    });
    let (edp_scale, dp_scale) = rt.inspect_state(|s| {
        (
            s.display_draft_outputs[0].scale_120,
            s.display_draft_outputs[1].scale_120,
        )
    });
    assert_eq!((edp_scale, dp_scale), (edp_before, 240));
    assert_ne!(dp_scale, dp_before);
}

#[test]
fn identical_models_get_distinguishing_hits_and_isolated_draft_edits() {
    let (_host, mut rt) = open_page(SettingsPage::Displays);
    let _ = rt.update_state(|s, _| {
        let dp2 = make_external(ExternalSpec {
            name: "DP-2",
            serial: "LG-950-0099",
            x: 3840,
        });
        s.displays.outputs.push(dp2.clone());
        s.display_draft_outputs.push(dp2);
        s.select_display("eDP-1");
        s.search_query.replace_text("27GN950");
        true
    });
    let _ = step_expect_frame(&mut rt, "search identical 27GN950 models");

    let hits = rt.inspect_state(|s| collect_search_results(s, &SearchQuery::parse("27GN950")));
    let output_hits: Vec<_> = hits
        .iter()
        .filter(|h| h.id.starts_with("display-output-"))
        .collect();
    assert_eq!(output_hits.len(), 2);
    let (first_title, second_title) = (&output_hits[0].title, &output_hits[1].title);
    assert!(
        first_title != second_title
            && first_title.contains("LG-950-0042")
            && second_title.contains("LG-950-0099")
    );

    let dp1_before = rt.inspect_state(|s| s.display_draft_outputs[1].scale_120);
    click_key(&mut rt, "settings-search-result-display-output-DP-2");
    assert_selected_connector(&mut rt, "DP-2");
    let _ = rt.update_state(|s, _| {
        s.update_display_draft("DP-2", |o| o.scale_120 = 210);
        true
    });
    assert_eq!(
        rt.inspect_state(|s| (
            s.display_draft_outputs[1].scale_120,
            s.display_draft_outputs[2].scale_120,
        )),
        (dp1_before, 210)
    );
}

fn assert_secondary_output_layout(rt: &mut Panel, context: &str) {
    let _ = step_expect_frame(rt, context);
    assert_no_map_or_align(rt);
    let has_group = has_key(rt, "displays-other-selector-group");
    let has_dp1 = has_key(rt, "displays-other-selector-DP-1");
    let no_align = rt.inspect_state(|s| {
        compute_quick_align(&s.display_draft_outputs, "DP-1", QuickAlign::SnapRight).is_none()
    });
    assert!(
        has_group && has_dp1 && no_align,
        "{context}: group={has_group} dp1={has_dp1} no_align={no_align}"
    );
}

#[test]
fn single_disabled_and_mirrored_layouts_hide_map_and_keep_other_outputs_selectable() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Displays, (MIN_WIDTH, MIN_HEIGHT));
    let _ = rt.update_state(|s, _| {
        s.displays.outputs.truncate(1);
        s.display_draft_outputs.truncate(1);
        s.select_display("eDP-1");
        true
    });
    let _ = step_expect_frame(&mut rt, "single display layout");
    assert_no_map_or_align(&rt);

    let (_host, mut rt_dis) = open_page(SettingsPage::Displays);
    let _ = rt_dis.update_state(|s, _| {
        s.update_display_draft("DP-1", |o| o.enabled = false);
        s.select_display("eDP-1");
        true
    });
    assert_secondary_output_layout(&mut rt_dis, "one independent + one disabled");
    assert_eq!(
        element_label(&rt_dis, "displays-other-selector-DP-1").as_deref(),
        Some("2 \u{00B7} LG Electronics 27GN950 \u{00B7} DP-1 \u{00B7} Off")
    );
    click_key(&mut rt_dis, "displays-other-selector-DP-1");
    assert_selected_connector(&mut rt_dis, "DP-1");

    let (_host, mut rt_mir) = open_page(SettingsPage::Displays);
    let _ = rt_mir.update_state(|s, _| {
        s.update_display_draft("DP-1", |o| o.mirror_of = Some("eDP-1".to_owned()));
        s.select_display("eDP-1");
        true
    });
    assert_secondary_output_layout(&mut rt_mir, "mirrored pair");
    assert!(
        has_text_containing(&rt_mir, "Mirrors 1 \u{00B7} eDP-1"),
        "mirrored pill must name target display identity with mirror prefix"
    );
    assert_eq!(
        element_label(&rt_mir, "displays-other-selector-DP-1").as_deref(),
        Some("2 \u{00B7} LG Electronics 27GN950 \u{00B7} DP-1 \u{00B7} Mirrors 1 \u{00B7} eDP-1")
    );
}

#[test]
fn alignment_names_actual_reference_display_and_resolution_retains_supported_rate() {
    let (_host, mut rt) = open_page(SettingsPage::Displays);
    let _ = rt.update_state(|s, _| {
        s.select_display("DP-1");
        true
    });
    let _ = step_expect_frame(&mut rt, "two independent outputs with DP-1 selected");

    let (ref_name, expected_ref) = rt.inspect_state(|s| {
        let name = reference_output(&s.display_draft_outputs, "DP-1").map(|o| o.name.clone());
        let label = display_identities(&s.display_draft_outputs)[0]
            .full_label
            .clone();
        (name, label)
    });
    assert_eq!(ref_name.as_deref(), Some("eDP-1"));
    assert!(has_text_containing(
        &rt,
        &format!("Align relative to {expected_ref}")
    ));

    let dp = make_external(ExternalSpec {
        name: "DP-1",
        serial: "LG-001",
        x: 0,
    });
    assert_eq!(
        collect_unique_resolutions(&dp),
        vec![(3840, 2160), (2560, 1440)]
    );
    assert_eq!(format_resolution_label(3840, 2160), "3840 \u{00D7} 2160");
    assert_eq!(
        [144_000, 240_000, 60_000].map(|hz| pick_refresh_rate_for_resolution(&dp, 2560, 1440, hz)),
        [144_000, 144_000, 60_000]
    );
}

#[test]
fn compact_viewport_puts_common_controls_first_pins_target_and_toggles_identify() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Displays, (MIN_WIDTH, MIN_HEIGHT));
    let _ = rt.update_state(|s, _| {
        s.select_display("DP-1");
        true
    });
    let _ = step_expect_frame(&mut rt, "DP-1 at 760x520");

    let (mode_rect, _) = rt
        .runtime()
        .presented("settings-row-displays-mode")
        .expect("resolution row presented");
    let (canvas_rect, _) = rt
        .runtime()
        .presented("displays-arrangement-canvas")
        .expect("arrangement canvas presented");
    assert!(
        mode_rect[1] < MIN_HEIGHT && mode_rect[1] < canvas_rect[1],
        "resolution row must appear inside 760x520 ahead of map ({} vs {})",
        mode_rect[1],
        canvas_rect[1]
    );

    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-page-scroll", "displays-arrangement-canvas-row");
        true
    });
    let _ = step_expect_frame(&mut rt, "scrolled to arrangement");
    rt.runtime_mut().settle_all();
    let _ = step_expect_frame(&mut rt, "settled arrangement scroll");
    let (bar_rect, _) = rt
        .runtime()
        .presented("displays-target-bar")
        .expect("target bar presented after scroll");
    assert!(
        bar_rect[1] >= 0.0 && bar_rect[1] + bar_rect[3] <= MIN_HEIGHT,
        "pinned target bar must remain visible while scrolling: {bar_rect:?}"
    );

    assert_identify_banner_and_close_clear(&host, &mut rt);
}

fn assert_identify_banner_and_close_clear(
    host: &std::sync::Arc<kylver_settings::host::InMemorySettingsHost>,
    rt: &mut Panel,
) {
    click_key(rt, "displays-identify");
    assert!(has_key(rt, "displays-identify-banner"));
    assert!(has_text_containing(
        rt,
        "2 \u{00B7} LG Electronics 27GN950 \u{00B7} DP-1"
    ));
    assert!(
        !has_text_containing(rt, "not yet available"),
        "placeholder wording must be removed from identify banner"
    );
    assert!(
        !has_text_containing(rt, "compositor screen overlays"),
        "placeholder wording must be removed from identify banner"
    );

    let _ = rt.update_state(|s, _| {
        s.select_display("eDP-1");
        true
    });
    let _ = step_expect_frame(rt, "switching display clears identify banner");
    assert!(!has_key(rt, "displays-identify-banner"));

    let _ = rt.update_state(|s, _| {
        s.identify_display("eDP-1");
        true
    });
    let _ = rt.update_state(|s, tx| {
        s.close(tx);
        false
    });
    assert_eq!(
        rt.inspect_state(|s| s.display_canvas_state.identify_target.clone()),
        None,
        "closing Settings must clear identify_target"
    );
    assert_eq!(
        host.active_display_identify(),
        None,
        "closing Settings must clear identify overlay on host"
    );
}

#[test]
fn searching_selected_monitor_does_not_leak_other_display_brightness() {
    let (_host, mut rt) = open_page(SettingsPage::Displays);
    let _ = rt.update_state(|s, _| {
        s.displays.backlight.available = true;
        s.select_display("DP-1");
        true
    });
    let _ = step_expect_frame(&mut rt, "DP-1 selected with empty search");
    assert!(
        has_key(&rt, "settings-row-displays-backlight-eDP-1"),
        "empty search should still show other display brightness row"
    );

    for query in ["DP-1", "27GN950"] {
        let _ = rt.update_state(|s, _| {
            s.search_query.replace_text(query);
            true
        });
        let _ = step_expect_frame(&mut rt, &format!("search {query} with DP-1 selected"));
        assert!(
            !has_key(&rt, "settings-row-displays-backlight-eDP-1")
                && !has_key(&rt, "displays-backlight-eDP-1-slider"),
            "searching selected display `{query}` leaked eDP-1 brightness control"
        );
        assert!(!has_text_containing(&rt, "OTHER DISPLAY BRIGHTNESS"));
    }
}

#[test]
fn hdr_add_profile_scope_uses_shared_display_identity() {
    let (_host, mut rt) = open_page(SettingsPage::Displays);
    let _ = rt.update_state(|s, _| {
        s.select_display("DP-1");
        s.hdr_add_profile_open = true;
        true
    });
    let _ = step_expect_frame(&mut rt, "HDR add profile open with DP-1 selected");
    assert!(has_text_containing(&rt, "Only on this display"));
    assert!(has_text_containing(
        &rt,
        "LG Electronics 27GN950 \u{00B7} DP-1"
    ));
}
