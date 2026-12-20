// SPDX-License-Identifier: MIT

//! Expandable override drawer editors with clickable per-field `clear_fields` reset dots for
//! saved HDR window rules and live session overrides.

use kylver_tokens::hdr::{
    HdrContentConfig, HdrContentPatch, HdrPatchField, MAX_BLACK_LEVEL_OFFSET, MAX_EXPOSURE_EV,
    MAX_MIDTONE_GAMMA, MAX_SATURATION, MAX_SDR_CONTRAST, MAX_SDR_WHITE_NITS,
    MIN_BLACK_LEVEL_OFFSET, MIN_EXPOSURE_EV, MIN_MIDTONE_GAMMA, MIN_SATURATION, MIN_SDR_CONTRAST,
    MIN_SDR_WHITE_NITS, SdrPatchField, SdrToHdrConfig, SdrToHdrPatch, WindowHdrRule,
};
use rune::{Cursor, El, col, el, row, text};

use crate::controls::{Range, keyed_slider_control, row_desc_font};
use crate::state::SettingsState;

struct OverrideSliderSpec<'a> {
    slider_key: String,
    dot_key: String,
    title: &'a str,
    value: f64,
    range: Range,
    unit: &'a str,
    overridden: bool,
}

pub(super) fn rule_override_drawer(state: &SettingsState, rule: &WindowHdrRule) -> El {
    let base_sdr = state.hdr.defaults.sdr;
    let base_hdr = state.hdr.defaults.hdr;
    let mut sdr = base_sdr;
    let mut hdr = base_hdr;
    rule.sdr.apply_to(&mut sdr, &base_sdr);
    rule.hdr.apply_to(&mut hdr, &base_hdr);
    let rule_id = rule.id.clone();

    col()
        .w_full()
        .px(24.0)
        .pb(12.0)
        .gap(4.0)
        .child(override_slider_row(
            state,
            OverrideSliderSpec {
                slider_key: format!("hdr-rule-{rule_id}-sdr-white"),
                dot_key: format!("hdr-rule-{rule_id}-reset-sdr-white"),
                title: "SDR white",
                value: f64::from(sdr.sdr_white_nits),
                range: Range::new(
                    f64::from(MIN_SDR_WHITE_NITS),
                    f64::from(MAX_SDR_WHITE_NITS),
                    1.0,
                )
                .page(25.0),
                unit: " nit",
                overridden: rule.sdr.sdr_white_nits.is_some(),
            },
            {
                let id = rule_id.clone();
                move |s, v| update_rule_sdr(s, &id, |p| p.sdr_white_nits = Some(v as f32))
            },
            {
                let id = rule_id.clone();
                move |s| s.clear_hdr_rule_sdr_field(&id, SdrPatchField::SdrWhiteNits)
            },
        ))
        .child(override_slider_row(
            state,
            OverrideSliderSpec {
                slider_key: format!("hdr-rule-{rule_id}-sdr-contrast"),
                dot_key: format!("hdr-rule-{rule_id}-reset-sdr-contrast"),
                title: "SDR contrast",
                value: f64::from(sdr.contrast),
                range: Range::new(
                    f64::from(MIN_SDR_CONTRAST),
                    f64::from(MAX_SDR_CONTRAST),
                    0.02,
                )
                .page(0.1),
                unit: "\u{00D7}",
                overridden: rule.sdr.contrast.is_some(),
            },
            {
                let id = rule_id.clone();
                move |s, v| update_rule_sdr(s, &id, |p| p.contrast = Some(v as f32))
            },
            {
                let id = rule_id.clone();
                move |s| s.clear_hdr_rule_sdr_field(&id, SdrPatchField::Contrast)
            },
        ))
        .child(override_slider_row(
            state,
            OverrideSliderSpec {
                slider_key: format!("hdr-rule-{rule_id}-exposure-ev"),
                dot_key: format!("hdr-rule-{rule_id}-reset-exposure-ev"),
                title: "HDR exposure",
                value: f64::from(hdr.exposure_ev),
                range: Range::new(f64::from(MIN_EXPOSURE_EV), f64::from(MAX_EXPOSURE_EV), 0.05)
                    .page(0.25),
                unit: " EV",
                overridden: rule.hdr.exposure_ev.is_some(),
            },
            {
                let id = rule_id.clone();
                move |s, v| update_rule_hdr(s, &id, |p| p.exposure_ev = Some(v as f32))
            },
            {
                let id = rule_id.clone();
                move |s| s.clear_hdr_rule_hdr_field(&id, HdrPatchField::ExposureEv)
            },
        ))
        .child(override_slider_row(
            state,
            OverrideSliderSpec {
                slider_key: format!("hdr-rule-{rule_id}-midtone-gamma"),
                dot_key: format!("hdr-rule-{rule_id}-reset-midtone-gamma"),
                title: "Midtone gamma",
                value: f64::from(hdr.midtone_gamma),
                range: Range::new(
                    f64::from(MIN_MIDTONE_GAMMA),
                    f64::from(MAX_MIDTONE_GAMMA),
                    0.02,
                )
                .page(0.1),
                unit: "",
                overridden: rule.hdr.midtone_gamma.is_some(),
            },
            {
                let id = rule_id.clone();
                move |s, v| update_rule_hdr(s, &id, |p| p.midtone_gamma = Some(v as f32))
            },
            {
                let id = rule_id.clone();
                move |s| s.clear_hdr_rule_hdr_field(&id, HdrPatchField::MidtoneGamma)
            },
        ))
        .child(override_slider_row(
            state,
            OverrideSliderSpec {
                slider_key: format!("hdr-rule-{rule_id}-black-level"),
                dot_key: format!("hdr-rule-{rule_id}-reset-black-level"),
                title: "HDR black floor",
                value: f64::from(hdr.black_level_offset),
                range: Range::new(
                    f64::from(MIN_BLACK_LEVEL_OFFSET),
                    f64::from(MAX_BLACK_LEVEL_OFFSET),
                    0.002,
                )
                .page(0.005),
                unit: "",
                overridden: rule.hdr.black_level_offset.is_some(),
            },
            {
                let id = rule_id.clone();
                move |s, v| update_rule_hdr(s, &id, |p| p.black_level_offset = Some(v as f32))
            },
            {
                let id = rule_id.clone();
                move |s| s.clear_hdr_rule_hdr_field(&id, HdrPatchField::BlackLevelOffset)
            },
        ))
        .child(override_slider_row(
            state,
            OverrideSliderSpec {
                slider_key: format!("hdr-rule-{rule_id}-saturation"),
                dot_key: format!("hdr-rule-{rule_id}-reset-saturation"),
                title: "HDR saturation",
                value: f64::from(hdr.saturation),
                range: Range::new(f64::from(MIN_SATURATION), f64::from(MAX_SATURATION), 0.02)
                    .page(0.1),
                unit: "\u{00D7}",
                overridden: rule.hdr.saturation.is_some(),
            },
            {
                let id = rule_id.clone();
                move |s, v| update_rule_hdr(s, &id, |p| p.saturation = Some(v as f32))
            },
            move |s| s.clear_hdr_rule_hdr_field(&rule_id, HdrPatchField::Saturation),
        ))
}

pub(super) fn session_window_drawer(state: &SettingsState, win_id: u64) -> El {
    let profile = state.hdr.window_profiles.get(&win_id);
    let sdr: SdrToHdrConfig = profile.map_or(state.hdr.defaults.sdr, |p| p.sdr);
    let hdr: HdrContentConfig = profile.map_or(state.hdr.defaults.hdr, |p| p.hdr);
    let mask = profile.map(|p| p.overridden_fields).unwrap_or_default();

    col()
        .w_full()
        .px(24.0)
        .pb(12.0)
        .gap(4.0)
        .child(override_slider_row(
            state,
            OverrideSliderSpec {
                slider_key: format!("hdr-win-{win_id}-sdr-white"),
                dot_key: format!("hdr-win-{win_id}-reset-sdr-white"),
                title: "SDR white",
                value: f64::from(sdr.sdr_white_nits),
                range: Range::new(
                    f64::from(MIN_SDR_WHITE_NITS),
                    f64::from(MAX_SDR_WHITE_NITS),
                    1.0,
                )
                .page(25.0),
                unit: " nit",
                overridden: mask.is_sdr_overridden(SdrPatchField::SdrWhiteNits),
            },
            move |s, v| {
                s.update_hdr_window_override(
                    win_id,
                    Some(SdrToHdrPatch {
                        sdr_white_nits: Some(v as f32),
                        ..SdrToHdrPatch::default()
                    }),
                    None,
                );
            },
            move |s| s.clear_hdr_window_sdr_field(win_id, SdrPatchField::SdrWhiteNits),
        ))
        .child(override_slider_row(
            state,
            OverrideSliderSpec {
                slider_key: format!("hdr-win-{win_id}-exposure-ev"),
                dot_key: format!("hdr-win-{win_id}-reset-exposure-ev"),
                title: "HDR exposure",
                value: f64::from(hdr.exposure_ev),
                range: Range::new(f64::from(MIN_EXPOSURE_EV), f64::from(MAX_EXPOSURE_EV), 0.05)
                    .page(0.25),
                unit: " EV",
                overridden: mask.is_hdr_overridden(HdrPatchField::ExposureEv),
            },
            move |s, v| {
                s.update_hdr_window_override(
                    win_id,
                    None,
                    Some(HdrContentPatch {
                        exposure_ev: Some(v as f32),
                        ..HdrContentPatch::default()
                    }),
                );
            },
            move |s| s.clear_hdr_window_hdr_field(win_id, HdrPatchField::ExposureEv),
        ))
        .child(override_slider_row(
            state,
            OverrideSliderSpec {
                slider_key: format!("hdr-win-{win_id}-saturation"),
                dot_key: format!("hdr-win-{win_id}-reset-saturation"),
                title: "HDR saturation",
                value: f64::from(hdr.saturation),
                range: Range::new(f64::from(MIN_SATURATION), f64::from(MAX_SATURATION), 0.02)
                    .page(0.1),
                unit: "\u{00D7}",
                overridden: mask.is_hdr_overridden(HdrPatchField::Saturation),
            },
            move |s, v| {
                s.update_hdr_window_override(
                    win_id,
                    None,
                    Some(HdrContentPatch {
                        saturation: Some(v as f32),
                        ..HdrContentPatch::default()
                    }),
                );
            },
            move |s| s.clear_hdr_window_hdr_field(win_id, HdrPatchField::Saturation),
        ))
}

fn override_slider_row(
    state: &SettingsState,
    spec: OverrideSliderSpec<'_>,
    on_change: impl Fn(&mut SettingsState, f64) + 'static,
    on_reset: impl Fn(&mut SettingsState) + 'static,
) -> El {
    let look = &state.look;
    let c = &look.kit.c;
    let slider = keyed_slider_control(
        state,
        look,
        spec.slider_key.clone(),
        spec.title.to_owned(),
        spec.value,
        spec.range,
        spec.unit,
        move |s, v, _| on_change(s, v),
    );
    let mut label_row = row().gap(6.0).items_center().child(
        text(spec.title.to_owned())
            .font(row_desc_font(look))
            .color(c.text_base),
    );
    if spec.overridden {
        label_row = label_row.child(
            el().key(spec.dot_key)
                .role("button")
                .label(format!("Reset {} override", spec.title))
                .size(14.0, 14.0)
                .center()
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .on_press(move |s: &mut SettingsState| on_reset(s))
                .child(el().size(6.0, 6.0).radius(3.0).fill(c.bg_accent)),
        );
    }
    row()
        .key(format!("hdr-override-row-{}", spec.slider_key))
        .w_full()
        .py(6.0)
        .gap(12.0)
        .items_center()
        .child(label_row.grow(1.0))
        .child(slider)
}

fn update_rule_sdr(s: &mut SettingsState, id: &str, mutate: impl FnOnce(&mut SdrToHdrPatch)) {
    let Some(mut rule) = s.hdr.window_rules.iter().find(|r| r.id == id).cloned() else {
        return;
    };
    mutate(&mut rule.sdr);
    s.upsert_hdr_rule(rule);
}

fn update_rule_hdr(s: &mut SettingsState, id: &str, mutate: impl FnOnce(&mut HdrContentPatch)) {
    let Some(mut rule) = s.hdr.window_rules.iter().find(|r| r.id == id).cloned() else {
        return;
    };
    mutate(&mut rule.hdr);
    s.upsert_hdr_rule(rule);
}
