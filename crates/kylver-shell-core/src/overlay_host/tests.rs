// SPDX-License-Identifier: MIT

mod fixtures;

use std::time::Duration;

use fixtures::{clock_anchor, open_network_panel, request_audio_card, workspace_tooltip};
use kylver_tokens::SemanticTokens;

use super::*;

#[test]
fn bar_anchor_registry_isolates_monitors_and_ignores_invalid_rects() {
    let reg = BarAnchorRegistry::new();
    assert!(reg.is_empty());

    reg.record(clock_anchor("DP-1", 10, 100.0, 0.0));
    assert!(reg.is_empty());

    reg.record(clock_anchor("DP-1", 10, 900.0, 120.0));
    reg.record(clock_anchor("HDMI-A-1", 20, 600.0, 120.0));

    assert_eq!(reg.len(), 2);
    let dp1 = reg.get(Some("DP-1"), Some(10), "clock").expect("DP-1");
    assert_eq!(dp1.rect.x, 900.0);
    let hdmi = reg.get(None, Some(20), "clock").expect("HDMI by gid");
    assert_eq!(hdmi.rect.x, 600.0);

    reg.clear_monitor_global_id(10);
    assert_eq!(reg.len(), 1);
    assert!(reg.get(Some("DP-1"), Some(10), "clock").is_none());
}

#[test]
fn only_a_collapsed_widget_loses_its_monitor_local_anchor() {
    let reg = BarAnchorRegistry::new();
    reg.record(clock_anchor("DP-1", 10, 900.0, 120.0));
    reg.record(clock_anchor("HDMI-A-1", 20, 600.0, 120.0));

    let mut placeholder = clock_anchor("DP-1", 10, 0.0, 0.0);
    placeholder.rect.height = 0.0;
    reg.record(placeholder);
    reg.record(clock_anchor("DP-1", 10, f32::NAN, 0.0));
    reg.record(clock_anchor("DP-1", 10, 900.0, -1.0));
    assert_eq!(reg.len(), 2);

    reg.record(clock_anchor("DP-1", 10, 900.0, 0.0));
    assert!(reg.get(Some("DP-1"), Some(10), "clock").is_none());
    assert!(reg.get(Some("HDMI-A-1"), Some(20), "clock").is_some());
}

#[test]
fn popup_coordinator_enforces_single_active_focus_priming_and_section_cycling() {
    let mut coord = PopupCoordinator::new();
    let t0 = Instant::now();
    open_network_panel(&mut coord, t0);

    // Before 75 ms priming stays Exclusive; at 75 ms it transitions to OnDemand.
    assert!(!coord.advance_focus_prime(t0 + Duration::from_millis(50)));
    assert!(coord.advance_focus_prime(t0 + FOCUS_PRIME_DURATION));
    assert_eq!(
        coord.active().expect("active").active_keyboard_mode(),
        KeyboardMode::OnDemand
    );

    // Clicking inside card stays open; clicking audio widget forwards; clicking empty desktop dismisses.
    let card = coord.active_rect().expect("card rect");
    assert_eq!(
        coord.handle_backdrop_click(card.x + 10.0, card.y + 10.0),
        BackdropClickOutcome::InsideCard
    );
    assert!(matches!(
        coord.handle_backdrop_click(1760.0, 12.0),
        BackdropClickOutcome::ForwardToBarWidget { ref target_owner_id, .. } if target_owner_id == "audio"
    ));
    assert_eq!(
        coord.handle_backdrop_click(100.0, 500.0),
        BackdropClickOutcome::Dismiss
    );

    // Tab cycling moves to "audio".
    let next = coord.cycle_same_section_panel(true).expect("next peer");
    assert_eq!(next.owner_id, "audio");

    // Opening another owner replaces the active popout.
    let replaced = request_audio_card(&mut coord, t0 + Duration::from_millis(100));
    assert!(matches!(
        replaced,
        PopoutTransition::Replaced { ref previous_owner, .. } if previous_owner == "network"
    ));
    assert_eq!(coord.active_popout_owner(), Some("audio"));

    // Re-requesting the same owner toggles it off.
    let toggled = request_audio_card(&mut coord, t0 + Duration::from_millis(150));
    assert!(matches!(
        toggled,
        PopoutTransition::ToggledOff { ref previous_owner } if previous_owner == "audio"
    ));
    assert!(coord.active().is_none());
}

#[test]
fn tooltip_manager_handles_initial_delay_warm_handoff_and_watchdog() {
    let mgr = TooltipManager::new();
    let t0 = Instant::now();
    let req1 = workspace_tooltip("ws-1", "Workspace 1", 40.0);
    assert!(matches!(
        mgr.hover_enter(req1, t0),
        TooltipCommand::ScheduleTick(_)
    ));
    assert!(mgr.active_rect().is_none());

    // Reveal after 400 ms.
    let reveal = mgr.tick(t0 + TOOLTIP_INITIAL_DELAY);
    assert!(matches!(reveal, TooltipCommand::Show(_)));
    assert!(mgr.active_rect().is_some());

    // Leave starts warm cooldown; hovering neighbor within 400 ms reveals immediately (0 ms).
    let t1 = t0 + TOOLTIP_INITIAL_DELAY + Duration::from_millis(50);
    assert_eq!(mgr.hover_leave("ws-1", t1), TooltipCommand::Hide);
    assert!(mgr.active_rect().is_none());

    let req2 = workspace_tooltip("ws-2", "Workspace 2", 72.0);
    let t2 = t1 + Duration::from_millis(100);
    assert!(matches!(mgr.hover_enter(req2, t2), TooltipCommand::Show(_)));
    assert!(mgr.active_rect().is_some());

    // Stale watchdog hides after 100 ms without heartbeat.
    let stale = mgr.watchdog_tick(t2 + TOOLTIP_WATCHDOG_INTERVAL, true);
    assert_eq!(stale, TooltipCommand::Hide);
    assert!(mgr.active_rect().is_none());
}

#[test]
fn tooltip_text_updates_follow_the_pending_and_visible_surface() {
    let mgr = TooltipManager::new();
    let start = Instant::now();
    let reveal = start + TOOLTIP_INITIAL_DELAY;
    mgr.hover_enter(workspace_tooltip("ws-1", "Original", 40.0), start);

    let updates = [
        ("ws-1".to_owned(), "  Renamed\n".to_owned()),
        ("ws-1".to_owned(), "Duplicate".to_owned()),
    ];
    for (monitor, panel) in [(Some(2), false), (Some(1), true)] {
        assert_eq!(
            mgr.sync_owner_texts_for_surface(monitor, panel, &updates, start),
            (false, TooltipCommand::Noop)
        );
    }
    assert_eq!(
        mgr.sync_owner_texts_for_surface(Some(1), false, &updates, start),
        (true, TooltipCommand::Noop)
    );
    assert!(mgr.active_rect().is_none());

    let shown = mgr.tick(reveal);
    assert!(matches!(shown, TooltipCommand::Show(req) if req.text == "Renamed"));
    assert_eq!(
        mgr.sync_owner_texts_for_surface(None, false, &updates, reveal),
        (false, TooltipCommand::Noop)
    );

    let blank = [("ws-1".to_owned(), " \n".to_owned())];
    assert_eq!(
        mgr.sync_owner_texts_for_surface(None, false, &blank, reveal),
        (true, TooltipCommand::Hide)
    );
    assert!(mgr.active_rect().is_none());
}

#[test]
fn tooltip_constants_match_runeshell_omarchy_parity() {
    assert_eq!(TOOLTIP_INITIAL_DELAY, Duration::from_millis(400));
    assert_eq!(TOOLTIP_WARM_WINDOW, Duration::from_millis(400));
    assert_eq!(TOOLTIP_WATCHDOG_INTERVAL, Duration::from_millis(100));
    for (actual, expected) in [
        (TOOLTIP_OFFSET_PX, 6.0),
        (TOOLTIP_PAD_X, 10.0),
        (TOOLTIP_PAD_Y, 7.0),
        (TOOLTIP_BORDER_WIDTH, 1.0),
    ] {
        assert_eq!(actual, expected);
    }

    let (w, h) = estimate_tooltip_size("Hello");
    assert!(w >= 36.0);
    // 1 line (14px) + 2 * 7px padding + 2 * 1px border = 30px
    assert_eq!(h, 30.0);
}

#[test]
fn compute_tooltip_rect_positions_and_clamps_across_all_four_bar_edges() {
    let mon = (1280.0, 720.0);
    let tip = (120.0, 30.0);
    let place = |edge, anchor| {
        compute_tooltip_rect(
            LogicalRect::from_array(anchor),
            tip,
            edge,
            mon,
            TOOLTIP_OFFSET_PX,
        )
    };

    // Top bar: centered horizontally on anchor, placed below +6px.
    let top_mid = place(BarEdge::Top, [600.0, 0.0, 40.0, 30.0]);
    assert_eq!(top_mid.x, 560.0);
    assert_eq!(top_mid.y, 36.0);

    // Top bar near left and right edges clamps within [6, mon_w - tw - 6].
    let top_left = place(BarEdge::Top, [2.0, 0.0, 24.0, 30.0]);
    assert_eq!(top_left.x, TOOLTIP_OFFSET_PX);
    assert_eq!(top_left.y, 36.0);

    let top_right = place(BarEdge::Top, [1250.0, 0.0, 28.0, 30.0]);
    assert_eq!(top_right.x, 1280.0 - 120.0 - TOOLTIP_OFFSET_PX);

    // Bottom bar: centered horizontally, placed above -6px - th.
    let bottom = place(BarEdge::Bottom, [500.0, 690.0, 40.0, 30.0]);
    assert_eq!(bottom.x, 460.0);
    assert_eq!(bottom.y, 690.0 - TOOLTIP_OFFSET_PX - 30.0);

    // Left bar: centered vertically, placed right +6px.
    let left = place(BarEdge::Left, [0.0, 300.0, 36.0, 32.0]);
    assert_eq!(left.x, 42.0);
    assert_eq!(left.y, 301.0);

    // Left bar near bottom clamps y to mon_h - th - 6.
    let left_bottom = place(BarEdge::Left, [0.0, 700.0, 36.0, 20.0]);
    assert_eq!(left_bottom.y, 720.0 - 30.0 - TOOLTIP_OFFSET_PX);

    // Right bar: centered vertically, placed left -6px - tw.
    let right = place(BarEdge::Right, [1244.0, 200.0, 36.0, 32.0]);
    assert_eq!(right.x, 1244.0 - TOOLTIP_OFFSET_PX - 120.0);
    assert_eq!(right.y, 201.0);

    // Right bar near top clamps y to TOOLTIP_OFFSET_PX.
    let right_top = place(BarEdge::Right, [1244.0, 0.0, 36.0, 12.0]);
    assert_eq!(right_top.y, TOOLTIP_OFFSET_PX);
}

fn assert_tooltip_size(rect: LogicalRect) {
    assert!(rect.width.is_finite() && rect.width >= 24.0);
    assert!(rect.height.is_finite() && rect.height >= 20.0);
}

fn assert_clamped_tooltip(rect: LogicalRect) {
    assert!(rect.x.is_finite() && rect.x >= TOOLTIP_OFFSET_PX);
    assert!(rect.y.is_finite() && rect.y >= TOOLTIP_OFFSET_PX);
    assert_tooltip_size(rect);
}

#[test]
fn compute_panel_tooltip_rect_flips_above_near_bottom_and_handles_tiny_monitors() {
    let mon = (1440.0, 900.0);
    let tip = (140.0, 30.0);

    // Plenty of room below: places below anchor +6px.
    let below = compute_panel_tooltip_rect(
        LogicalRect::from_array([1000.0, 200.0, 40.0, 30.0]),
        tip,
        mon,
        TOOLTIP_OFFSET_PX,
    );
    assert_eq!(below.y, 236.0);
    assert_eq!(below.x, 950.0);

    // Near bottom edge (below_y + th > mon_h - 6): flips above anchor.
    let flipped = compute_panel_tooltip_rect(
        LogicalRect::from_array([1000.0, 850.0, 40.0, 30.0]),
        tip,
        mon,
        TOOLTIP_OFFSET_PX,
    );
    assert_eq!(flipped.y, 850.0 - TOOLTIP_OFFSET_PX - 30.0);

    // Tiny monitor where tooltip is wider/taller than screen: clamps strictly to TOOLTIP_OFFSET_PX
    // with finite positive dimensions.
    let tiny = compute_panel_tooltip_rect(
        LogicalRect::from_array([20.0, 20.0, 30.0, 20.0]),
        (180.0, 40.0),
        (80.0, 32.0),
        TOOLTIP_OFFSET_PX,
    );
    assert_eq!(tiny.x, TOOLTIP_OFFSET_PX);
    assert_eq!(tiny.y, TOOLTIP_OFFSET_PX);
    assert_tooltip_size(tiny);

    // Degenerate NaN inputs produce finite clamped coordinates.
    let nan_safe = compute_tooltip_rect(
        LogicalRect::from_array([f32::NAN, f32::INFINITY, -5.0, f32::NAN]),
        (f32::NAN, f32::NEG_INFINITY),
        BarEdge::Top,
        (f32::NAN, -10.0),
        f32::NAN,
    );
    assert_clamped_tooltip(nan_safe);

    // Extreme f32::MAX inputs never overflow to inf - inf = NaN.
    let extreme = compute_tooltip_rect(
        LogicalRect::from_array([f32::MAX; 4]),
        (f32::MAX, f32::MAX),
        BarEdge::Top,
        (f32::MAX, f32::MAX),
        f32::MAX,
    );
    assert_clamped_tooltip(extreme);

    let extreme_panel = compute_panel_tooltip_rect(
        LogicalRect::from_array([f32::MIN, f32::MAX, f32::MAX, f32::MAX]),
        (f32::MAX, f32::MAX),
        (f32::MAX, f32::MAX),
        f32::MAX,
    );
    assert_clamped_tooltip(extreme_panel);
}

#[test]
fn tooltip_manager_active_snapshot_tracks_lifecycle_and_style() {
    let mgr = TooltipManager::new();
    mgr.set_style(1.0, 6.0);
    assert!(mgr.active_snapshot().is_none());

    let t0 = Instant::now();
    let req = TooltipRequest {
        owner_id: "bar-launcher-btn".to_owned(),
        text: "Start Menu (Mod+Space)".to_owned(),
        anchor_rect: LogicalRect {
            x: 8.0,
            y: 0.0,
            width: 30.0,
            height: 30.0,
        },
        bar_edge: BarEdge::Top,
        is_panel: false,
        monitor_size: (1920.0, 1080.0),
        monitor_global_id: Some(7),
    };
    let _ = mgr.hover_enter(req, t0);
    // Pending tooltips are not yet visible.
    assert!(mgr.active_snapshot().is_none());

    let _ = mgr.tick(t0 + TOOLTIP_INITIAL_DELAY);
    let snap = mgr.active_snapshot().expect("visible tooltip snapshot");
    assert_eq!(snap.owner_id, "bar-launcher-btn");
    assert_eq!(snap.text, "Start Menu (Mod+Space)");
    assert_tooltip_chrome(&snap);
    assert_eq!(snap.monitor_global_id, Some(7));
    assert_eq!(snap.rect.y, 36.0);
    assert_eq!(snap.rect.x, TOOLTIP_OFFSET_PX);

    let _ = mgr.hover_leave("bar-launcher-btn", t0 + Duration::from_millis(450));
    assert!(mgr.active_snapshot().is_none());
}

fn assert_tooltip_chrome(snap: &TooltipSnapshot) {
    assert_eq!(snap.border_width, 1.0);
    assert_eq!(snap.corner_radius, 6.0);
}

#[test]
fn normalize_tooltip_text_strips_outer_blank_lines_and_normalizes_line_endings() {
    for (raw, expected) in [
        ("  Hello  ", "Hello"),
        (
            "Audio · Built-in Speaker (65%)\n",
            "Audio · Built-in Speaker (65%)",
        ),
        ("Line 1  \r\n  Line 2\r\n\r\n", "Line 1\nLine 2"),
        ("\n\n  Title\n\n  Body  \n\n", "Title\n\nBody"),
        ("A\n\n", "A"),
        ("   \r\n\t\n  ", ""),
    ] {
        assert_eq!(normalize_tooltip_text(raw), expected, "{raw:?}");
    }
}

#[test]
fn estimate_tooltip_size_handles_wrapping_multiline_trailing_newlines_and_font_scale() {
    // Single-line baseline matches 1 line (14px) + 2*7px pad + 2*1px border = 30px.
    let (short_w, short_h) = estimate_tooltip_size("Hello");
    assert!((TOOLTIP_MIN_WIDTH..80.0).contains(&short_w));
    assert_eq!(short_h, 30.0);

    // Trailing newlines / outer blank lines must produce identical dimensions to trimmed text.
    for (raw, trimmed) in [
        (
            "Audio · Built-in Speaker (65%)\n",
            "Audio · Built-in Speaker (65%)",
        ),
        ("Line 1\nLine 2\n\n", "Line 1\nLine 2"),
        ("A\n\n", "A"),
    ] {
        assert_eq!(estimate_tooltip_size(raw), estimate_tooltip_size(trimmed));
    }

    // Explicit 2-line and 3-line tooltips grow by one line height per line.
    let (_, two_line_h) = estimate_tooltip_size("Line 1\nLine 2");
    let (_, three_line_h) = estimate_tooltip_size("Line 1\nLine 2\nLine 3");
    assert_eq!(two_line_h, 44.0);
    assert_eq!(three_line_h, 58.0);

    // Long single-line and multi-line strings wrap within TOOLTIP_MAX_WIDTH and grow vertically
    // instead of overflowing horizontally.
    let (long_w, long_h) = estimate_tooltip_size(
        "2026-12-13 · 16:00:00 (click for calendar · right-click to cycle format)",
    );
    assert!(long_w <= TOOLTIP_MAX_WIDTH);
    assert!(
        long_h > short_h,
        "long tooltip must wrap onto multiple lines: {long_w}x{long_h}"
    );

    let (rec_w, rec_h) = estimate_tooltip_size(
        "Record Video (Mod+Shift+R)\nLeft-click: open Video overlay · Middle-click: quick record screen · Right-click: Capture panel",
    );
    assert!(rec_w <= TOOLTIP_MAX_WIDTH);
    assert!(
        rec_h > two_line_h,
        "long second line must wrap into >= 3 lines: {rec_w}x{rec_h}"
    );

    // Font scale increases measured dimensions monotonically.
    let base_style = TooltipStyle::default();
    let scaled_style = TooltipStyle {
        font_scale: 1.5,
        ..TooltipStyle::default()
    };
    let (base_w, base_h) = estimate_tooltip_size_with_style("Volume 65%", &base_style);
    let (big_w, big_h) = estimate_tooltip_size_with_style("Volume 65%", &scaled_style);
    assert!(big_w > base_w, "1.5x font scale must widen tooltip");
    assert!(big_h > base_h, "1.5x font scale must heighten tooltip");

    // Custom monospace family shapes wider on narrow glyphs than proportional Inter.
    // Using the CSS family list `"ui-monospace, monospace"` resolves to the platform's
    // installed monospace font regardless of which specific distro font pack is present.
    let prop_style = TooltipStyle::default();
    let mono_style = TooltipStyle {
        font_family: Some("ui-monospace, monospace".to_owned()),
        ..TooltipStyle::default()
    };
    let (prop_w, _) = estimate_tooltip_size_with_style("iiiiiiiiiiiiii", &prop_style);
    let (mono_w, _) = estimate_tooltip_size_with_style("iiiiiiiiiiiiii", &mono_style);
    assert!(
        mono_w > prop_w,
        "custom monospace font must measure wider than proportional sans on narrow glyphs: mono={mono_w}, prop={prop_w}"
    );
}

#[test]
fn tooltip_manager_normalizes_text_and_recomputes_rect_on_token_typography_change() {
    let mgr = TooltipManager::new();
    let t0 = Instant::now();
    let req = TooltipRequest {
        owner_id: "audio".to_owned(),
        text: "  Audio · Built-in Speaker (65%)\n\n".to_owned(),
        anchor_rect: LogicalRect {
            x: 400.0,
            y: 0.0,
            width: 32.0,
            height: 30.0,
        },
        bar_edge: BarEdge::Top,
        is_panel: false,
        monitor_size: (1920.0, 1080.0),
        monitor_global_id: Some(1),
    };
    let _ = mgr.hover_enter(req, t0);
    let _ = mgr.tick(t0 + TOOLTIP_INITIAL_DELAY);

    let snap_1x = mgr.active_snapshot().expect("visible tooltip at 1x");
    assert_eq!(snap_1x.text, "Audio · Built-in Speaker (65%)");
    assert_eq!(snap_1x.rect.height, 30.0);

    let mut tokens = SemanticTokens::dark_default();
    tokens.typography.base_size = 18.0; // 1.5x font scale
    mgr.set_style_from_tokens(&tokens);

    let snap_15x = mgr.active_snapshot().expect("visible tooltip at 1.5x");
    assert!((snap_15x.font_scale - 1.5).abs() < 1e-4);
    assert!(
        snap_15x.rect.width > snap_1x.rect.width && snap_15x.rect.height > snap_1x.rect.height,
        "updating tokens typography must live-resize visible tooltip: 1x={:?}, 1.5x={:?}",
        snap_1x.rect,
        snap_15x.rect
    );
}

#[test]
fn default_inter_tooltip_sizing_ignores_thread_local_family_overrides() {
    let sample = "iiiiiiiiiiiiii";
    let baseline = estimate_tooltip_size(sample);

    let _families = rune::text::with_families("ui-monospace, monospace", "ui-monospace, monospace");
    let under_override_default = estimate_tooltip_size(sample);
    let under_override_explicit_inter = estimate_tooltip_size_with_style(
        sample,
        &TooltipStyle {
            font_family: Some("Inter".to_owned()),
            ..TooltipStyle::default()
        },
    );
    let under_override_mono = estimate_tooltip_size_with_style(
        sample,
        &TooltipStyle {
            font_family: Some("ui-monospace, monospace".to_owned()),
            ..TooltipStyle::default()
        },
    );

    assert_eq!(
        under_override_default, baseline,
        "default Inter tooltip sizing must stay locked to Inter despite thread-local Family::Sans override"
    );
    assert_eq!(under_override_explicit_inter, baseline);
    assert!(
        under_override_mono.0 > baseline.0,
        "explicit ui-monospace must still measure wider than Inter: mono={under_override_mono:?}, inter={baseline:?}"
    );
}

#[test]
fn tooltip_style_from_tokens_normalizes_unclamped_and_non_positive_base_sizes() {
    let mut zero_tokens = SemanticTokens::dark_default();
    zero_tokens.typography.base_size = 0.0;
    let zero_style = TooltipStyle::from_tokens(&zero_tokens);
    assert!(
        (zero_style.font_scale - 0.5).abs() < 1e-6,
        "finite base_size <= 0.0 must normalize to 6.0pt (font_scale = 0.5), got {}",
        zero_style.font_scale
    );

    let mut neg_tokens = SemanticTokens::dark_default();
    neg_tokens.typography.base_size = -12.0;
    let neg_style = TooltipStyle::from_tokens(&neg_tokens);
    assert!((neg_style.font_scale - 0.5).abs() < 1e-6);

    let mut nan_tokens = SemanticTokens::dark_default();
    nan_tokens.typography.base_size = f32::NAN;
    let nan_style = TooltipStyle::from_tokens(&nan_tokens);
    assert!((nan_style.font_scale - 1.0).abs() < 1e-6);

    let mut huge_tokens = SemanticTokens::dark_default();
    huge_tokens.typography.base_size = 96.0;
    let huge_style = TooltipStyle::from_tokens(&huge_tokens);
    assert!((huge_style.font_scale - 2.5).abs() < 1e-6);
}

#[test]
fn logical_rect_to_protocol_input_rect_rounds_outward_and_rejects_empty() {
    for (input, expected) in [
        ([100.0, 52.0, 380.0, 92.0], Some((100, 52, 380, 92))),
        ([1046.4, 52.2, 380.0, 92.6], Some((1046, 52, 381, 93))),
        ([10.0, 20.0, 0.0, 40.0], None),
        ([f32::NAN, 20.0, 100.0, 40.0], None),
    ] {
        let rect = LogicalRect::from_array(input);
        assert_eq!(rect.to_protocol_input_rect(), expected, "{rect:?}");
    }
}

fn assert_chrome_matches_bar(base: LogicalRect, expanded: LogicalRect, local: LogicalRect) {
    assert!((expanded.x + local.x - base.x).abs() < 1e-3);
    assert!((expanded.y + local.y - base.y).abs() < 1e-3);
    for (actual, expected) in [(local.width, base.width), (local.height, base.height)] {
        assert!((actual - expected).abs() < 1e-3);
    }
}

#[test]
fn expand_bar_rect_with_bleed_and_chrome_local_rect_match_all_edges_and_modes() {
    use crate::surface::SurfacePlacement;

    let output = (1920.0, 1080.0);
    let thickness = 30.0;
    let bleed_px = 38.0;

    for edge in [BarEdge::Top, BarEdge::Bottom, BarEdge::Left, BarEdge::Right] {
        for floating in [false, true] {
            let margins = floating.then_some((10.0, 8.0));
            let base = SurfacePlacement::Bar {
                edge,
                thickness,
                floating_margin_x: 10.0,
                floating_margin_y: 8.0,
            }
            .resolve_rect(output, floating);
            let insets = compute_bar_bleed_insets(edge, output, margins, bleed_px);
            let expanded = expand_bar_rect_with_bleed(edge, base, output, insets);
            let local = bar_chrome_local_rect(edge, base, output, insets);

            // Reconstructing output-local chrome from expanded surface + local input rect
            // must reproduce the exact visible bar rect.
            assert_chrome_matches_bar(base, expanded, local);

            // Expanded surface must stay within monitor bounds and strictly cover base + bleed.
            assert!(expanded.x >= 0.0 && expanded.y >= 0.0);
            assert!(expanded.x + expanded.width <= output.0 + 1e-3);
            assert!(expanded.y + expanded.height <= output.1 + 1e-3);
            if edge.is_horizontal() {
                assert!(expanded.height >= base.height + bleed_px - 1e-3);
            } else {
                assert!(expanded.width >= base.width + bleed_px - 1e-3);
            }

            // Origin must agree with `bar_surface_origin_with_bleed`.
            let (ox, oy) =
                bar_surface_origin_with_bleed(edge, thickness, margins, output, bleed_px);
            assert!(
                (expanded.x - ox).abs() < 1e-3 && (expanded.y - oy).abs() < 1e-3,
                "edge={edge:?} floating={floating}: expanded=({},{}) origin=({ox},{oy})",
                expanded.x,
                expanded.y
            );
        }
    }
}
