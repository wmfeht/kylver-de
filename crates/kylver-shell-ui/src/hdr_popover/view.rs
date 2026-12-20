//! Top-level Rune view layout for [`super::HdrPopoverSurface`].

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{
    PanelStyle, SegmentOption, panel_card_frame_with_effects, resolve_panel_radius,
    scale_text_style,
};
use kylver_tokens::hdr::{
    ClearableF32, InverseToneMapMode, MAX_BLACK_LEVEL_OFFSET, MAX_CUSTOM_GAMMA, MAX_EXPOSURE_EV,
    MAX_HDR_PEAK_NITS, MAX_MIDTONE_GAMMA, MAX_ROLLOFF_KNEE, MAX_SATURATION, MAX_SDR_CONTRAST,
    MAX_SDR_WHITE_NITS, MIN_BLACK_LEVEL_OFFSET, MIN_CUSTOM_GAMMA, MIN_EXPOSURE_EV,
    MIN_HDR_PEAK_NITS, MIN_MIDTONE_GAMMA, MIN_ROLLOFF_KNEE, MIN_SATURATION, MIN_SDR_CONTRAST,
    MIN_SDR_WHITE_NITS, SdrEotfMode, SdrGamutMapping, ToneMapOperator,
};
use rune::{Color, Cursor, Cx, El, Tx, col, el, row, text};

use super::adjust::{COLOR_OVERRIDES, GAMUTS, ITM_MODES, TONE_MAPS, eotf_index};
use super::controls::{
    SegmentRowSpec, SliderRowSpec, header_bar, preset_strip, revert_banner, segment_row,
    slider_row, tab_bar, target_summary_card,
};
use super::footer::{footer_bar, section_divider, small_action_btn, transparent_backdrop};
use super::output_view::output_tab;
use super::state::{
    HDR_POPOVER_CARD_WIDTH, HDR_POPOVER_MARGIN_PX, HDR_POPOVER_TOP_OFFSET_PX, HdrControlRow,
    HdrDockSide, HdrPopoverState, HdrPopoverTab,
};

pub(super) fn lerp(norm: f32, min: f32, max: f32) -> f32 {
    (min + norm.clamp(0.0, 1.0) * (max - min)).clamp(min, max)
}

/// Top-level Rune view function rendering the zero-dimming click-outside backdrop and 372px
/// frosted-glass HDR controls card.
pub(super) fn render_popover(state: &HdrPopoverState, _cx: &mut Cx<HdrPopoverState>) -> El {
    let look = &state.look;
    let style = PanelStyle::from_look(look);
    let corner_radius = state.card_corner_radius();
    let width =
        HDR_POPOVER_CARD_WIDTH.min((state.viewport.0 - 2.0 * HDR_POPOVER_MARGIN_PX).max(200.0));
    let mut children = vec![
        header_bar(state, look, style),
        target_summary_card(state, look, style),
    ];
    if let Some(banner) = revert_banner(state, look, style) {
        children.push(banner);
    }
    children.push(tab_bar(state, look, style));
    match state.active_tab {
        HdrPopoverTab::Output => children.push(output_tab(state, look, style)),
        HdrPopoverTab::Window => {
            if !state.snapshot.target_content_is_hdr && !state.snapshot.output_hdr_enabled {
                children.push(sdr_on_hdr_off_card(state, look, style));
            } else {
                if state.snapshot.target_content_is_hdr && !state.snapshot.output_hdr_enabled {
                    children.push(hdr_window_on_sdr_banner(state, look, style));
                }
                children.push(preset_strip(state, look, style));
                children.push(section_divider(look));
                if state.snapshot.target_content_is_hdr {
                    children.push(native_hdr_controls(state, look, style));
                } else {
                    children.push(sdr_to_hdr_controls(state, look, style));
                }
                children.push(section_divider(look));
                children.push(footer_bar(state, look, style));
            }
        }
    }

    let card = panel_card_frame_with_effects(
        "hdr-popover-card",
        "HDR Controls",
        width,
        corner_radius,
        1.0,
        look,
        None,
        children,
    )
    .on_layout(|s: &mut HdrPopoverState, rect: [f32; 4]| {
        s.measured_card_rect = Some(rect);
    })
    .on_background_press(|_s: &mut HdrPopoverState, tx: &mut Tx| {
        tx.live_only();
    })
    .preserve_focus_on_press(true);

    let max_h = (state.viewport.1 - HDR_POPOVER_TOP_OFFSET_PX - HDR_POPOVER_MARGIN_PX).max(160.0);
    let card_x = match state.dock_side {
        HdrDockSide::Left => HDR_POPOVER_MARGIN_PX,
        HdrDockSide::Right => {
            (state.viewport.0 - width - HDR_POPOVER_MARGIN_PX).max(HDR_POPOVER_MARGIN_PX)
        }
    };
    let card_slot = col()
        .key("hdr-popover-card-slot")
        .absolute(card_x, HDR_POPOVER_TOP_OFFSET_PX)
        .max_h(max_h)
        .child(card);

    el().key("hdr-popover-stage")
        .w_full()
        .h_full()
        .fill(Color::TRANSPARENT)
        .child(transparent_backdrop())
        .child(card_slot)
}

fn sdr_on_hdr_off_card(state: &HdrPopoverState, look: &KylverLook, style: PanelStyle) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let out_name = if state.snapshot.output_name.is_empty() {
        "this display"
    } else {
        state.snapshot.output_name.as_str()
    };
    let capable =
        state.snapshot.output_hdr_capable || state.snapshot.output_config.force_hdr_capable;
    let mut actions = row().w_full().gap(6.0);
    if capable {
        let label = format!("Turn HDR On ({out_name})");
        actions = actions.child(small_action_btn(
            "hdr-btn-turn-on",
            &label,
            true,
            true,
            look,
            style,
            |s| s.toggle_output_hdr(true),
        ));
    }
    actions = actions.child(small_action_btn(
        "hdr-btn-open-display-settings",
        "Open Display Settings",
        false,
        true,
        look,
        style,
        HdrPopoverState::open_display_settings,
    ));

    col()
        .key("hdr-off-compact-card")
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(resolve_panel_radius(look.round(8.0), style.corner_radius))
        .fill(look.fill.muted)
        .border(1.0, kit.alpha(c.std_border, c.std_border.a * 0.5))
        .child(
            text(format!("HDR is off on {out_name}"))
                .font(scale_text_style(kit.ty.ui_medium, style.font_scale))
                .color(c.text_strong),
        )
        .child(
            text("Enable HDR to unlock SDR brightness, OLED gamma, and AutoHDR controls.")
                .font(scale_text_style(kit.ty.small, style.font_scale))
                .color(c.text_muted),
        )
        .child(actions)
}

fn hdr_window_on_sdr_banner(state: &HdrPopoverState, look: &KylverLook, style: PanelStyle) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let out_name = if state.snapshot.output_name.is_empty() {
        "Display"
    } else {
        state.snapshot.output_name.as_str()
    };
    let capable =
        state.snapshot.output_hdr_capable || state.snapshot.output_config.force_hdr_capable;
    let mut bar = row()
        .key("hdr-on-sdr-banner")
        .w_full()
        .padding(8.0)
        .gap(6.0)
        .items_center()
        .radius(resolve_panel_radius(look.round(8.0), style.corner_radius))
        .fill(kit.alpha(c.bg_accent, 0.12))
        .border(1.0, kit.alpha(c.bg_accent, 0.45))
        .child(icon_el(IconName::Warning, 13.0, c.text_accent))
        .child(
            text(format!(
                "{out_name} is in SDR mode — tone-mapping HDR to SDR"
            ))
            .font(scale_text_style(kit.ty.small, style.font_scale))
            .color(c.text_strong)
            .truncate(),
        );
    if capable {
        bar = bar.child(small_action_btn(
            "hdr-btn-turn-on-inline",
            "Turn HDR On",
            true,
            true,
            look,
            style,
            |s| s.toggle_output_hdr(true),
        ));
    }
    bar
}

fn native_hdr_controls(state: &HdrPopoverState, look: &KylverLook, style: PanelStyle) -> El {
    let hdr = state.snapshot.resolved_window.hdr;
    let auto_peak = state.snapshot.output_calibration.effective_peak_nits;
    let peak_val = hdr.target_peak_nits.as_option().unwrap_or(auto_peak);
    let peak_label = match hdr.target_peak_nits {
        ClearableF32::Auto => format!("{auto_peak:.0} nit (Auto)"),
        ClearableF32::Value(v) => format!("{v:.0} nit"),
    };
    let tm_idx = TONE_MAPS
        .iter()
        .position(|&m| m == hdr.tone_map)
        .unwrap_or(1);
    let tm_opts = [
        SegmentOption {
            id: "pass",
            label: "Pass",
            disabled: false,
        },
        SegmentOption {
            id: "bt2390",
            label: "BT.2390",
            disabled: false,
        },
        SegmentOption {
            id: "spline",
            label: "Spline",
            disabled: false,
        },
        SegmentOption {
            id: "clip",
            label: "Clip",
            disabled: false,
        },
    ];

    let mut body = col()
        .key("hdr-native-controls")
        .w_full()
        .gap(5.0)
        .child(slider_row(
            state,
            SliderRowSpec {
                key: "hdr-exposure-ev",
                label: "Exposure Trim",
                value_label: &format!("{:+.2} EV", hdr.exposure_ev),
                row_id: HdrControlRow::ExposureEv,
                value: f64::from(hdr.exposure_ev),
                min: f64::from(MIN_EXPOSURE_EV),
                max: f64::from(MAX_EXPOSURE_EV),
                step: Some(0.05),
            },
            look,
            style,
            |s, norm, _tx| s.set_hdr_exposure(lerp(norm, MIN_EXPOSURE_EV, MAX_EXPOSURE_EV)),
        ))
        .child(slider_row(
            state,
            SliderRowSpec {
                key: "hdr-target-peak",
                label: "Target Peak",
                value_label: &peak_label,
                row_id: HdrControlRow::TargetPeakNits,
                value: f64::from(peak_val),
                min: f64::from(MIN_HDR_PEAK_NITS),
                max: f64::from(MAX_HDR_PEAK_NITS),
                step: Some(50.0),
            },
            look,
            style,
            |s, norm, _tx| {
                s.set_hdr_target_peak(ClearableF32::Value(lerp(
                    norm,
                    MIN_HDR_PEAK_NITS,
                    MAX_HDR_PEAK_NITS,
                )));
            },
        ))
        .child(segment_row(
            state,
            SegmentRowSpec {
                key: "hdr-tone-map",
                label: "Tone Mapping",
                row_id: HdrControlRow::ToneMap,
                options: &tm_opts,
                selected: tm_idx,
            },
            look,
            style,
            |s, idx| s.set_hdr_tone_map(TONE_MAPS[idx.min(TONE_MAPS.len() - 1)]),
        ));

    if hdr.tone_map == ToneMapOperator::SplineRolloff {
        body = body.child(slider_row(
            state,
            SliderRowSpec {
                key: "hdr-rolloff-knee",
                label: "Rolloff Knee",
                value_label: &format!("{:.0}%", hdr.rolloff_knee * 100.0),
                row_id: HdrControlRow::RolloffKnee,
                value: f64::from(hdr.rolloff_knee),
                min: f64::from(MIN_ROLLOFF_KNEE),
                max: f64::from(MAX_ROLLOFF_KNEE),
                step: Some(0.01),
            },
            look,
            style,
            |s, norm, _tx| s.set_hdr_rolloff_knee(lerp(norm, MIN_ROLLOFF_KNEE, MAX_ROLLOFF_KNEE)),
        ));
    }

    body = body
        .child(slider_row(
            state,
            SliderRowSpec {
                key: "hdr-midtone-gamma",
                label: "Midtone Gamma",
                value_label: &format!("{:.2}", hdr.midtone_gamma),
                row_id: HdrControlRow::MidtoneGamma,
                value: f64::from(hdr.midtone_gamma),
                min: f64::from(MIN_MIDTONE_GAMMA),
                max: f64::from(MAX_MIDTONE_GAMMA),
                step: Some(0.02),
            },
            look,
            style,
            |s, norm, _tx| {
                s.set_hdr_midtone_gamma(lerp(norm, MIN_MIDTONE_GAMMA, MAX_MIDTONE_GAMMA))
            },
        ))
        .child(slider_row(
            state,
            SliderRowSpec {
                key: "hdr-black-floor",
                label: "Black Floor Trim",
                value_label: &format!("{:+.3}", hdr.black_level_offset),
                row_id: HdrControlRow::HdrBlackLevel,
                value: f64::from(hdr.black_level_offset),
                min: f64::from(MIN_BLACK_LEVEL_OFFSET),
                max: f64::from(MAX_BLACK_LEVEL_OFFSET),
                step: Some(0.001),
            },
            look,
            style,
            |s, norm, _tx| {
                s.set_hdr_black_level(lerp(norm, MIN_BLACK_LEVEL_OFFSET, MAX_BLACK_LEVEL_OFFSET));
            },
        ))
        .child(slider_row(
            state,
            SliderRowSpec {
                key: "hdr-saturation",
                label: "Color Saturation",
                value_label: &format!("{:.2}×", hdr.saturation),
                row_id: HdrControlRow::HdrSaturation,
                value: f64::from(hdr.saturation),
                min: f64::from(MIN_SATURATION),
                max: f64::from(MAX_SATURATION),
                step: Some(0.05),
            },
            look,
            style,
            |s, norm, _tx| s.set_hdr_saturation(lerp(norm, MIN_SATURATION, MAX_SATURATION)),
        ))
        .child(advanced_section(state, look, style));

    body
}

fn advanced_section(state: &HdrPopoverState, look: &KylverLook, style: PanelStyle) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let hdr = state.snapshot.resolved_window.hdr;
    let icon = if state.advanced_expanded {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    let toggle = row()
        .key("hdr-advanced-toggle")
        .role("button")
        .label("Toggle Advanced HDR Controls")
        .w_full()
        .h(24.0)
        .px(4.0)
        .gap(5.0)
        .items_center()
        .radius(resolve_panel_radius(look.round(6.0), style.corner_radius))
        .hover_fill(c.hover)
        .cursor(Cursor::Pointer)
        .on_press(HdrPopoverState::toggle_advanced)
        .child(icon_el(icon, 13.0, c.text_muted))
        .child(
            text("Advanced (Source MaxCLL · Color Override)")
                .font(scale_text_style(kit.ty.small_medium, style.font_scale))
                .color(c.text_muted),
        );

    let mut sec = col()
        .key("hdr-advanced-section")
        .w_full()
        .gap(4.0)
        .child(toggle);
    if state.advanced_expanded {
        let src_val = hdr.source_max_nits_override.as_option().unwrap_or(1000.0);
        let src_label = match hdr.source_max_nits_override {
            ClearableF32::Auto => "Auto".to_owned(),
            ClearableF32::Value(v) => format!("{v:.0} nit"),
        };
        let co_idx = COLOR_OVERRIDES
            .iter()
            .position(|&m| m == hdr.color_override)
            .unwrap_or(0);
        let co_opts = [
            SegmentOption {
                id: "auto",
                label: "Auto",
                disabled: false,
            },
            SegmentOption {
                id: "sdr",
                label: "SDR",
                disabled: false,
            },
            SegmentOption {
                id: "pq",
                label: "PQ",
                disabled: false,
            },
            SegmentOption {
                id: "scrgb",
                label: "scRGB",
                disabled: false,
            },
        ];
        sec = sec
            .child(slider_row(
                state,
                SliderRowSpec {
                    key: "hdr-source-max-nits",
                    label: "Source MaxCLL Override",
                    value_label: &src_label,
                    row_id: HdrControlRow::SourceMaxNitsOverride,
                    value: f64::from(src_val),
                    min: f64::from(MIN_HDR_PEAK_NITS),
                    max: f64::from(MAX_HDR_PEAK_NITS),
                    step: Some(50.0),
                },
                look,
                style,
                |s, norm, _tx| {
                    s.set_hdr_source_max(ClearableF32::Value(lerp(
                        norm,
                        MIN_HDR_PEAK_NITS,
                        MAX_HDR_PEAK_NITS,
                    )));
                },
            ))
            .child(segment_row(
                state,
                SegmentRowSpec {
                    key: "hdr-color-override",
                    label: "Color Override",
                    row_id: HdrControlRow::ColorOverride,
                    options: &co_opts,
                    selected: co_idx,
                },
                look,
                style,
                |s, idx| {
                    s.set_hdr_color_override(COLOR_OVERRIDES[idx.min(COLOR_OVERRIDES.len() - 1)]);
                },
            ));
    }
    sec
}

fn sdr_to_hdr_controls(state: &HdrPopoverState, look: &KylverLook, style: PanelStyle) -> El {
    let sdr = state.snapshot.resolved_window.sdr;
    let eotf_opts = [
        SegmentOption {
            id: "srgb",
            label: "sRGB",
            disabled: false,
        },
        SegmentOption {
            id: "g22",
            label: "2.2",
            disabled: false,
        },
        SegmentOption {
            id: "g24",
            label: "2.4",
            disabled: false,
        },
        SegmentOption {
            id: "custom",
            label: "Custom",
            disabled: false,
        },
    ];
    let gamut_opts = [
        SegmentOption {
            id: "rec709",
            label: "Rec.709",
            disabled: false,
        },
        SegmentOption {
            id: "p3",
            label: "P3",
            disabled: false,
        },
        SegmentOption {
            id: "vivid",
            label: "Vivid",
            disabled: false,
        },
    ];
    let itm_opts = [
        SegmentOption {
            id: "off",
            label: "Off",
            disabled: false,
        },
        SegmentOption {
            id: "rollout",
            label: "Rollout",
            disabled: false,
        },
        SegmentOption {
            id: "autohdr",
            label: "AutoHDR",
            disabled: false,
        },
    ];
    let gamut_idx = GAMUTS
        .iter()
        .position(|&g| g == sdr.gamut_mapping)
        .unwrap_or(0);
    let itm_idx = ITM_MODES
        .iter()
        .position(|&m| m == sdr.inverse_tone_map)
        .unwrap_or(0);

    let mut body = col()
        .key("hdr-sdr-controls")
        .w_full()
        .gap(5.0)
        .child(slider_row(
            state,
            SliderRowSpec {
                key: "sdr-white-nits",
                label: "SDR White Level",
                value_label: &format!("{:.0} nit", sdr.sdr_white_nits),
                row_id: HdrControlRow::SdrWhiteNits,
                value: f64::from(sdr.sdr_white_nits),
                min: f64::from(MIN_SDR_WHITE_NITS),
                max: f64::from(MAX_SDR_WHITE_NITS),
                step: Some(5.0),
            },
            look,
            style,
            |s, norm, _tx| s.set_sdr_white(lerp(norm, MIN_SDR_WHITE_NITS, MAX_SDR_WHITE_NITS)),
        ))
        .child(segment_row(
            state,
            SegmentRowSpec {
                key: "sdr-eotf",
                label: "SDR Curve (EOTF)",
                row_id: HdrControlRow::SdrEotf,
                options: &eotf_opts,
                selected: eotf_index(sdr.eotf),
            },
            look,
            style,
            |s, idx| {
                let mode = match idx {
                    0 => SdrEotfMode::SrgbPiecewise,
                    1 => SdrEotfMode::Gamma22,
                    2 => SdrEotfMode::Gamma24,
                    _ => SdrEotfMode::Custom { gamma: 2.2 },
                };
                s.set_sdr_eotf(mode);
            },
        ));

    if let SdrEotfMode::Custom { gamma } = sdr.eotf {
        body = body.child(slider_row(
            state,
            SliderRowSpec {
                key: "sdr-custom-gamma",
                label: "Custom Gamma",
                value_label: &format!("{gamma:.2}"),
                row_id: HdrControlRow::SdrCustomGamma,
                value: f64::from(gamma),
                min: f64::from(MIN_CUSTOM_GAMMA),
                max: f64::from(MAX_CUSTOM_GAMMA),
                step: Some(0.05),
            },
            look,
            style,
            |s, norm, _tx| {
                s.set_sdr_eotf(SdrEotfMode::Custom {
                    gamma: lerp(norm, MIN_CUSTOM_GAMMA, MAX_CUSTOM_GAMMA),
                });
            },
        ));
    }

    body = body
        .child(slider_row(
            state,
            SliderRowSpec {
                key: "sdr-contrast",
                label: "Contrast",
                value_label: &format!("{:.2}×", sdr.contrast),
                row_id: HdrControlRow::SdrContrast,
                value: f64::from(sdr.contrast),
                min: f64::from(MIN_SDR_CONTRAST),
                max: f64::from(MAX_SDR_CONTRAST),
                step: Some(0.05),
            },
            look,
            style,
            |s, norm, _tx| s.set_sdr_contrast(lerp(norm, MIN_SDR_CONTRAST, MAX_SDR_CONTRAST)),
        ))
        .child(slider_row(
            state,
            SliderRowSpec {
                key: "sdr-black-level",
                label: "Black Level",
                value_label: &format!("{:+.3}", sdr.black_level_offset),
                row_id: HdrControlRow::SdrBlackLevel,
                value: f64::from(sdr.black_level_offset),
                min: f64::from(MIN_BLACK_LEVEL_OFFSET),
                max: f64::from(MAX_BLACK_LEVEL_OFFSET),
                step: Some(0.001),
            },
            look,
            style,
            |s, norm, _tx| {
                s.set_sdr_black_level(lerp(norm, MIN_BLACK_LEVEL_OFFSET, MAX_BLACK_LEVEL_OFFSET));
            },
        ))
        .child(slider_row(
            state,
            SliderRowSpec {
                key: "sdr-saturation",
                label: "Saturation",
                value_label: &format!("{:.2}×", sdr.saturation),
                row_id: HdrControlRow::SdrSaturation,
                value: f64::from(sdr.saturation),
                min: f64::from(MIN_SATURATION),
                max: f64::from(MAX_SATURATION),
                step: Some(0.05),
            },
            look,
            style,
            |s, norm, _tx| s.set_sdr_saturation(lerp(norm, MIN_SATURATION, MAX_SATURATION)),
        ))
        .child(segment_row(
            state,
            SegmentRowSpec {
                key: "sdr-gamut",
                label: "Gamut Mapping",
                row_id: HdrControlRow::GamutMapping,
                options: &gamut_opts,
                selected: gamut_idx,
            },
            look,
            style,
            |s, idx| s.set_sdr_gamut(GAMUTS[idx.min(GAMUTS.len() - 1)]),
        ));

    if sdr.gamut_mapping != SdrGamutMapping::AccurateRec709 {
        body = body.child(slider_row(
            state,
            SliderRowSpec {
                key: "sdr-gamut-expansion",
                label: "Gamut Expansion",
                value_label: &format!("{:.0}%", sdr.gamut_expansion * 100.0),
                row_id: HdrControlRow::GamutExpansion,
                value: f64::from(sdr.gamut_expansion),
                min: 0.0,
                max: 1.0,
                step: Some(0.05),
            },
            look,
            style,
            |s, norm, _tx| s.set_sdr_gamut_expansion(norm.clamp(0.0, 1.0)),
        ));
    }

    body = body.child(segment_row(
        state,
        SegmentRowSpec {
            key: "sdr-itm",
            label: "Highlight Boost",
            row_id: HdrControlRow::InverseToneMap,
            options: &itm_opts,
            selected: itm_idx,
        },
        look,
        style,
        |s, idx| s.set_sdr_itm(ITM_MODES[idx.min(ITM_MODES.len() - 1)]),
    ));

    if sdr.inverse_tone_map != InverseToneMapMode::Off {
        body = body
            .child(slider_row(
                state,
                SliderRowSpec {
                    key: "sdr-itm-peak",
                    label: "Peak / Knee",
                    value_label: &format!(
                        "{:.0} nit · {:.0}%",
                        sdr.itm_peak_nits,
                        sdr.itm_knee * 100.0
                    ),
                    row_id: HdrControlRow::ItmPeakNits,
                    value: f64::from(sdr.itm_peak_nits),
                    min: f64::from(sdr.sdr_white_nits),
                    max: 2000.0,
                    step: Some(10.0),
                },
                look,
                style,
                |s, norm, _tx| {
                    let min = s.snapshot.resolved_window.sdr.sdr_white_nits;
                    s.set_sdr_itm_peak(lerp(norm, min, 2000.0));
                },
            ))
            .child(slider_row(
                state,
                SliderRowSpec {
                    key: "sdr-itm-knee",
                    label: "Highlight Knee",
                    value_label: &format!("{:.0}%", sdr.itm_knee * 100.0),
                    row_id: HdrControlRow::ItmKnee,
                    value: f64::from(sdr.itm_knee),
                    min: f64::from(MIN_ROLLOFF_KNEE),
                    max: f64::from(MAX_ROLLOFF_KNEE),
                    step: Some(0.01),
                },
                look,
                style,
                |s, norm, _tx| s.set_sdr_itm_knee(lerp(norm, MIN_ROLLOFF_KNEE, MAX_ROLLOFF_KNEE)),
            ));
    }
    if sdr.inverse_tone_map == InverseToneMapMode::AutoHdr {
        body = body.child(slider_row(
            state,
            SliderRowSpec {
                key: "sdr-itm-strength",
                label: "AutoHDR Strength",
                value_label: &format!("{:.0}%", sdr.itm_strength * 100.0),
                row_id: HdrControlRow::ItmStrength,
                value: f64::from(sdr.itm_strength),
                min: 0.0,
                max: 1.0,
                step: Some(0.05),
            },
            look,
            style,
            |s, norm, _tx| s.set_sdr_itm_strength(norm.clamp(0.0, 1.0)),
        ));
    }
    body
}
