// SPDX-License-Identifier: MIT

//! HDR calibration controls and section re-exports on the Displays & Color page.

use std::borrow::Cow;
use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_protocol::ipc::OutputSummary;
use kylver_tokens::hdr::{
    ClearableF32, DEFAULT_DISPLAY_MAX_FALL_NITS, DEFAULT_DISPLAY_MIN_NITS,
    DEFAULT_DISPLAY_PEAK_NITS, HdrContentConfig, HdrMetadataMode, MAX_DESKTOP_SDR_WHITE_NITS,
    MIN_DESKTOP_SDR_WHITE_NITS, OutputBpc, OutputHdrConfig, OutputHdrPatch, SdrToHdrConfig,
};
use rune::{El, Tx, row};

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, OwnedSegmentChoice, PickHandler, Range, RowSpec,
    action_button, badge_pill, choice_menu, group_card, keyed_slider_control, option_row,
    segmented_toggles_owned, switch_control, switch_row,
};
use crate::state::SettingsState;

pub(super) use super::hdr_capture::capture_section;
pub(super) use super::hdr_mapping::{hdr_content_section, sdr_mapping_section};

/// Resolves the effective SDR -> HDR defaults for `output` by overlaying its sparse
/// `sdr_defaults` onto global `[defaults.sdr]`.
#[must_use]
pub(super) fn effective_output_sdr(state: &SettingsState, cfg: &OutputHdrConfig) -> SdrToHdrConfig {
    let base = state.hdr.defaults.sdr;
    let mut resolved = base;
    cfg.sdr_defaults.apply_to(&mut resolved, &base);
    resolved
}

/// Resolves the effective HDR content defaults for `output` by overlaying its sparse
/// `hdr_defaults` onto global `[defaults.hdr]`.
#[must_use]
pub(super) fn effective_output_hdr(
    state: &SettingsState,
    cfg: &OutputHdrConfig,
) -> HdrContentConfig {
    let base = state.hdr.defaults.hdr;
    let mut resolved = base;
    cfg.hdr_defaults.apply_to(&mut resolved, &base);
    resolved
}

pub(super) fn calibration_section(
    state: &SettingsState,
    selected: &OutputSummary,
    matches: &impl Fn(&str) -> bool,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    if !matches(
        "hdr calibration peak luminance maxcll maxfall min black floor edid dimmer brightness scale peak cap desktop white link metadata manual auto bpc 10-bit 12-bit unverified override",
    ) {
        return None;
    }
    let look = &state.look;
    let cfg = state.hdr_output_config(&selected.name);
    let show_full = selected.hdr_capable || cfg.force_hdr_capable;
    let mut rows = Vec::new();
    if show_full {
        let sdr = effective_output_sdr(state, &cfg);
        rows.extend(luminance_rows(state, selected, &cfg));
        rows.push(Some(dimmer_row(state, selected, &cfg, sdr.sdr_white_nits)));
        rows.push(Some(peak_cap_row(state, selected, &cfg)));
        rows.push(Some(desktop_white_row(
            state,
            selected,
            &cfg,
            sdr.sdr_white_nits,
        )));
        rows.push(Some(metadata_mode_row(state, selected, &cfg, menu_layer)));
        rows.push(Some(output_bpc_row(look, selected, &cfg)));
    }
    rows.push(Some(force_capable_row(look, selected, &cfg)));
    group_card(look, rows)
}

fn luminance_rows(
    state: &SettingsState,
    selected: &OutputSummary,
    cfg: &OutputHdrConfig,
) -> Vec<Option<El>> {
    let edid_peak = f64::from(
        selected
            .edid_max_luminance_nits
            .unwrap_or(DEFAULT_DISPLAY_PEAK_NITS as u32),
    );
    let edid_fall = f64::from(
        selected
            .edid_max_fall_nits
            .unwrap_or(DEFAULT_DISPLAY_MAX_FALL_NITS as u32),
    );
    let edid_min = selected
        .edid_min_luminance_10000th_nits
        .map_or(f64::from(DEFAULT_DISPLAY_MIN_NITS), |v| {
            f64::from(v) / 10_000.0
        });

    let peak_val = cfg
        .peak_luminance_nits
        .as_option()
        .map_or(edid_peak, f64::from);
    let fall_val = cfg
        .max_frame_avg_luminance_nits
        .as_option()
        .map_or(edid_fall, f64::from);
    let min_val = cfg
        .min_luminance_nits
        .as_option()
        .map_or(edid_min, f64::from);

    let out_p = selected.name.clone();
    let out_pr = selected.name.clone();
    let out_f = selected.name.clone();
    let out_fr = selected.name.clone();
    let out_m = selected.name.clone();
    let out_mr = selected.name.clone();

    vec![
        Some(clearable_nits_row(
            state,
            ClearableNitsSpec {
                key: &format!("hdr-peak-{}", selected.name),
                title: "Peak luminance (MaxCLL)",
                desc: "Maximum display peak luminance in cd/m\u{00B2} (200–10000 nits).",
                value: peak_val,
                range: Range::new(200.0, 10_000.0, 50.0).page(200.0),
                unit: " nit",
                is_manual: matches!(cfg.peak_luminance_nits, ClearableF32::Value(_)),
            },
            move |s, v| {
                s.update_hdr_output(
                    &out_p,
                    OutputHdrPatch {
                        peak_luminance_nits: Some(ClearableF32::Value(v as f32)),
                        ..OutputHdrPatch::default()
                    },
                );
            },
            move |s| {
                s.update_hdr_output(
                    &out_pr,
                    OutputHdrPatch {
                        peak_luminance_nits: Some(ClearableF32::Auto),
                        ..OutputHdrPatch::default()
                    },
                );
            },
        )),
        Some(clearable_nits_row(
            state,
            ClearableNitsSpec {
                key: &format!("hdr-maxfall-{}", selected.name),
                title: "Sustained luminance (MaxFALL)",
                desc: "Maximum full-frame average luminance in cd/m\u{00B2} (100–4000 nits).",
                value: fall_val,
                range: Range::new(100.0, 4000.0, 25.0).page(100.0),
                unit: " nit",
                is_manual: matches!(cfg.max_frame_avg_luminance_nits, ClearableF32::Value(_)),
            },
            move |s, v| {
                s.update_hdr_output(
                    &out_f,
                    OutputHdrPatch {
                        max_frame_avg_luminance_nits: Some(ClearableF32::Value(v as f32)),
                        ..OutputHdrPatch::default()
                    },
                );
            },
            move |s| {
                s.update_hdr_output(
                    &out_fr,
                    OutputHdrPatch {
                        max_frame_avg_luminance_nits: Some(ClearableF32::Auto),
                        ..OutputHdrPatch::default()
                    },
                );
            },
        )),
        Some(clearable_nits_row(
            state,
            ClearableNitsSpec {
                key: &format!("hdr-min-{}", selected.name),
                title: "Black floor (Min luminance)",
                desc: "Minimum panel luminance in cd/m\u{00B2} (0.0000–1.0000 nits).",
                value: min_val,
                range: Range::new(0.0, 1.0, 0.0001).page(0.01),
                unit: " nit",
                is_manual: matches!(cfg.min_luminance_nits, ClearableF32::Value(_)),
            },
            move |s, v| {
                s.update_hdr_output(
                    &out_m,
                    OutputHdrPatch {
                        min_luminance_nits: Some(ClearableF32::Value(v as f32)),
                        ..OutputHdrPatch::default()
                    },
                );
            },
            move |s| {
                s.update_hdr_output(
                    &out_mr,
                    OutputHdrPatch {
                        min_luminance_nits: Some(ClearableF32::Auto),
                        ..OutputHdrPatch::default()
                    },
                );
            },
        )),
    ]
}

struct ClearableNitsSpec<'a> {
    key: &'a str,
    title: &'a str,
    desc: &'a str,
    value: f64,
    range: Range,
    unit: &'a str,
    is_manual: bool,
}

fn clearable_nits_row(
    state: &SettingsState,
    spec: ClearableNitsSpec<'_>,
    on_set: impl Fn(&mut SettingsState, f64) + 'static,
    on_reset: impl Fn(&mut SettingsState) + 'static,
) -> El {
    let look = &state.look;
    let slider = keyed_slider_control(
        state,
        look,
        spec.key.to_owned(),
        spec.title.to_owned(),
        spec.value,
        spec.range,
        spec.unit,
        move |s, v, _| on_set(s, v),
    );
    let reset = action_button(
        look,
        format!("{}-reset-edid", spec.key),
        "Reset EDID",
        Some(IconName::Refresh),
        false,
        !spec.is_manual,
        move |s, _| on_reset(s),
    );
    option_row(
        look,
        RowSpec::new(spec.key, spec.title, spec.desc).overridden(spec.is_manual),
        row().gap(8.0).items_center().child(slider).child(reset),
    )
}

pub(super) fn dimmer_description(sdr_white_nits: f32, scale: f32) -> String {
    let clamped = scale.clamp(0.25, 1.0);
    if clamped < 0.999 {
        let effective_sdr = (sdr_white_nits * clamped).round();
        format!(
            "Software master HDR dimmer (25–100%). Effective scaled SDR white: {effective_sdr:.0} nit (capped at 100% to avoid clipping)."
        )
    } else {
        "Software master HDR dimmer (25–100%, capped at 100% to avoid post-tonemap HDR clipping)."
            .to_owned()
    }
}

fn dimmer_row(
    state: &SettingsState,
    selected: &OutputSummary,
    cfg: &OutputHdrConfig,
    sdr_white_nits: f32,
) -> El {
    let look = &state.look;
    let pct = (f64::from(cfg.global_hdr_luminance_scale.clamp(0.25, 1.0)) * 100.0).round();
    let desc = dimmer_description(sdr_white_nits, cfg.global_hdr_luminance_scale);
    let conn = selected.name.clone();
    let slider = keyed_slider_control(
        state,
        look,
        format!("hdr-dimmer-{}", selected.name),
        format!("{} HDR output dimmer", selected.name),
        pct,
        Range::new(25.0, 100.0, 1.0).page(10.0),
        "%",
        move |s, val, _| {
            s.update_hdr_output(
                &conn,
                OutputHdrPatch {
                    global_hdr_luminance_scale: Some((val as f32 / 100.0).clamp(0.25, 1.0)),
                    ..OutputHdrPatch::default()
                },
            );
        },
    );
    option_row(
        look,
        RowSpec::new(
            &format!("hdr-dimmer-{}", selected.name),
            "Output dimmer",
            &desc,
        ),
        slider,
    )
}

fn peak_cap_row(state: &SettingsState, selected: &OutputSummary, cfg: &OutputHdrConfig) -> El {
    let look = &state.look;
    let panel_peak = f64::from(
        cfg.peak_luminance_nits
            .as_option()
            .or_else(|| selected.edid_max_luminance_nits.map(|v| v as f32))
            .unwrap_or(DEFAULT_DISPLAY_PEAK_NITS)
            .max(150.0),
    );
    let enabled = matches!(cfg.output_max_nits_clamp, ClearableF32::Value(_));
    let current = cfg
        .output_max_nits_clamp
        .as_option()
        .map_or(panel_peak, |v| f64::from(v).clamp(150.0, panel_peak));
    let conn_t = selected.name.clone();
    let conn_s = selected.name.clone();
    let toggle = switch_control(
        look,
        format!("hdr-peak-cap-toggle-{}", selected.name),
        "Enable HDR peak cap",
        enabled,
        false,
        move |s, on, _| {
            let val = if on {
                ClearableF32::Value(panel_peak.min(600.0) as f32)
            } else {
                ClearableF32::Auto
            };
            s.update_hdr_output(
                &conn_t,
                OutputHdrPatch {
                    output_max_nits_clamp: Some(val),
                    ..OutputHdrPatch::default()
                },
            );
        },
    );
    let control = if enabled {
        let slider = keyed_slider_control(
            state,
            look,
            format!("hdr-peak-cap-{}", selected.name),
            "Peak cap ceiling".to_owned(),
            current,
            Range::new(150.0, panel_peak.max(150.0), 10.0).page(50.0),
            " nit",
            move |s, val, _| {
                s.update_hdr_output(
                    &conn_s,
                    OutputHdrPatch {
                        output_max_nits_clamp: Some(ClearableF32::Value(val as f32)),
                        ..OutputHdrPatch::default()
                    },
                );
            },
        );
        row().gap(10.0).items_center().child(slider).child(toggle)
    } else {
        row()
            .gap(10.0)
            .items_center()
            .child(badge_pill(look, "Off", BadgeTone::Muted))
            .child(toggle)
    };
    option_row(
        look,
        RowSpec::new(
            &format!("hdr-peak-cap-{}", selected.name),
            "Peak cap",
            "Optional night comfort ceiling clamping output peak luminance (150 nits to panel peak).",
        ),
        control,
    )
}

fn desktop_white_row(
    state: &SettingsState,
    selected: &OutputSummary,
    cfg: &OutputHdrConfig,
    sdr_default_white: f32,
) -> El {
    let look = &state.look;
    let linked = cfg.link_desktop_to_sdr_default;
    let shown = if linked {
        sdr_default_white
    } else {
        cfg.desktop_sdr_white_nits
    }
    .clamp(MIN_DESKTOP_SDR_WHITE_NITS, MAX_DESKTOP_SDR_WHITE_NITS);
    let conn_s = selected.name.clone();
    let conn_l = selected.name.clone();
    let link_switch = switch_control(
        look,
        format!("hdr-link-desktop-{}", selected.name),
        "Link to SDR Default",
        linked,
        false,
        move |s, on, _| {
            s.update_hdr_output(
                &conn_l,
                OutputHdrPatch {
                    link_desktop_to_sdr_default: Some(on),
                    ..OutputHdrPatch::default()
                },
            );
        },
    );
    let control = if linked {
        row()
            .gap(10.0)
            .items_center()
            .child(badge_pill(
                look,
                format!("Linked \u{00B7} {shown:.0} nit"),
                BadgeTone::Muted,
            ))
            .child(link_switch)
    } else {
        let slider = keyed_slider_control(
            state,
            look,
            format!("hdr-desktop-white-{}", selected.name),
            "Desktop & shell SDR white".to_owned(),
            f64::from(shown),
            Range::new(
                f64::from(MIN_DESKTOP_SDR_WHITE_NITS),
                f64::from(MAX_DESKTOP_SDR_WHITE_NITS),
                1.0,
            )
            .page(20.0),
            " nit",
            move |s, val, _| {
                s.update_hdr_output(
                    &conn_s,
                    OutputHdrPatch {
                        desktop_sdr_white_nits: Some(val as f32),
                        ..OutputHdrPatch::default()
                    },
                );
            },
        );
        row()
            .gap(10.0)
            .items_center()
            .child(slider)
            .child(link_switch)
    };
    option_row(
        look,
        RowSpec::new(
            &format!("hdr-desktop-white-{}", selected.name),
            "Desktop & shell SDR white",
            "Diffuse white luminance for desktop chrome (80–600 nits). Toggle switch to link with SDR Default.",
        )
        .disabled(linked),
        control,
    )
}

fn metadata_mode_row(
    state: &SettingsState,
    selected: &OutputSummary,
    cfg: &OutputHdrConfig,
    menu_layer: &mut Vec<El>,
) -> El {
    let look = &state.look;
    let label = match cfg.hdr_metadata_mode {
        HdrMetadataMode::AutoEdid => "Auto EDID",
        HdrMetadataMode::Manual => "Manual",
    };
    let conn_a = selected.name.clone();
    let conn_m = selected.name.clone();
    let menu = choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Owned(format!("hdr-metadata-mode-{}", selected.name)),
            title: Cow::Borrowed("HDR metadata"),
            current: label.to_owned(),
            disabled: false,
            options: vec![
                ChoiceOption::new(
                    "Auto EDID",
                    cfg.hdr_metadata_mode == HdrMetadataMode::AutoEdid,
                    move |s, _| {
                        s.update_hdr_output(
                            &conn_a,
                            OutputHdrPatch {
                                hdr_metadata_mode: Some(HdrMetadataMode::AutoEdid),
                                ..OutputHdrPatch::default()
                            },
                        );
                    },
                ),
                ChoiceOption::new(
                    "Manual",
                    cfg.hdr_metadata_mode == HdrMetadataMode::Manual,
                    move |s, _| {
                        s.update_hdr_output(
                            &conn_m,
                            OutputHdrPatch {
                                hdr_metadata_mode: Some(HdrMetadataMode::Manual),
                                ..OutputHdrPatch::default()
                            },
                        );
                    },
                ),
            ],
        },
        menu_layer,
    );
    option_row(
        look,
        RowSpec::new(
            &format!("hdr-metadata-mode-{}", selected.name),
            "HDR metadata",
            "CTA-861 static HDR_OUTPUT_METADATA signaling mode sent to the monitor.",
        ),
        menu,
    )
}

fn output_bpc_row(look: &KylverLook, selected: &OutputSummary, cfg: &OutputHdrConfig) -> El {
    let modes = [
        (OutputBpc::Auto, "Auto"),
        (OutputBpc::Bpc10, "10-bit"),
        (OutputBpc::Bpc12, "12-bit"),
    ];
    let choices: Vec<OwnedSegmentChoice> = modes
        .into_iter()
        .map(|(mode, label)| {
            let conn = selected.name.clone();
            (
                label.to_owned(),
                cfg.output_bpc == mode,
                Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                    s.update_hdr_output(
                        &conn,
                        OutputHdrPatch {
                            output_bpc: Some(mode),
                            ..OutputHdrPatch::default()
                        },
                    );
                }) as PickHandler,
            )
        })
        .collect();
    option_row(
        look,
        RowSpec::new(
            &format!("hdr-bpc-{}", selected.name),
            "Bit depth (max bpc)",
            "Preferred connector bit depth negotiated under HDR mode.",
        ),
        segmented_toggles_owned(look, &format!("hdr-bpc-{}", selected.name), choices),
    )
}

fn force_capable_row(look: &KylverLook, selected: &OutputSummary, cfg: &OutputHdrConfig) -> El {
    let conn = selected.name.clone();
    switch_row(
        look,
        RowSpec::new(
            &format!("hdr-force-capable-{}", selected.name),
            "Allow unverified HDR (EDID override)",
            "Forces HDR toggle availability on displays missing CTA-861 HDR metadata blocks. May produce blank or clipped output.",
        ),
        cfg.force_hdr_capable,
        move |s, on, _| {
            s.update_hdr_output(
                &conn,
                OutputHdrPatch {
                    force_hdr_capable: Some(on),
                    ..OutputHdrPatch::default()
                },
            );
        },
    )
}
