// SPDX-License-Identifier: MIT

use std::borrow::Cow;
use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_protocol::ipc::OutputSummary;
use kylver_tokens::hdr::{
    CalibrationPresetKind, CalibrationTargetMode, calibration_preset_by_slug,
    calibration_presets_for,
};
use rune::{El, Tx, col, el, row, text};

use super::hdr_calibration::{
    CalibrationErrorState, CalibrationEvent, CalibrationLutOption, CalibrationPhase,
    CalibrationReviewData, CalibrationSelection, CalibrationStepKind, CalibrationWindowArea,
    CalibrationWizardState, HardwareAdjustState, SweepProgress,
};
use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, OwnedSegmentChoice, PickHandler, RowSpec, action_button,
    badge_pill, choice_menu, compact_font, control_border, group_card, option_row, row_desc_font,
    row_title_font, segmented_toggles_owned, small_medium_font, switch_row,
};
use crate::host::CalibrationPreflightReport;
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

const PROGRESS_BAR_HEIGHT: f32 = 8.0;

const DISPLAY_TYPE_OPTIONS: &[(&str, &str)] = &[
    ("", "Auto"),
    ("l", "LCD"),
    ("c", "CRT"),
    ("O", "OLED"),
    ("W", "WOLED"),
    ("Q", "QD-OLED"),
];

pub(super) const WIZARD_META: SearchMeta = SearchMeta::new(
    "hdr-calibration-wizard",
    "Calibration wizard",
    "Guided ArgyllCMS colorimeter profiling, 3D LUT generation, and delta-E verification.",
    "hdr calibration wizard argyll spotread colprof collink ccss 3d lut delta-e verify",
);

const ACTIVE_STEPS: &[CalibrationStepKind] = &[
    CalibrationStepKind::PreflightCheck,
    CalibrationStepKind::SelectCorrection,
    CalibrationStepKind::HardwareAdjust,
    CalibrationStepKind::Measuring,
    CalibrationStepKind::Computing,
    CalibrationStepKind::Verifying,
    CalibrationStepKind::ReviewAndActivate,
];

struct CorrectionViewCtx<'a> {
    state: &'a SettingsState,
    preflight: &'a CalibrationPreflightReport,
    selection: &'a CalibrationSelection,
}

pub(super) fn wizard_matches_query(query: &SearchQuery) -> bool {
    WIZARD_META.matches(query)
}

pub(super) fn calibration_wizard_section(
    state: &SettingsState,
    selected: &OutputSummary,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let look = &state.look;
    let wizard = &state.hdr.calibration_wizard;
    let active_here = wizard.is_active() && wizard.active_output() == Some(selected.name.as_str());
    if !active_here {
        return group_card(look, vec![Some(calibration_entry_row(state, selected))]);
    }
    let mut rows = vec![Some(step_indicator_row(look, wizard.step_kind()))];
    append_active_phase_rows(state, wizard, menu_layer, &mut rows);
    rows.push(Some(cancel_footer(look, wizard.step_kind())));
    group_card(look, rows)
}

fn append_active_phase_rows(
    state: &SettingsState,
    wizard: &CalibrationWizardState,
    menu_layer: &mut Vec<El>,
    rows: &mut Vec<Option<El>>,
) {
    let look = &state.look;
    match &wizard.phase {
        CalibrationPhase::Idle => {}
        CalibrationPhase::PreflightCheck { report } => {
            rows.push(Some(preflight_view(look, report.as_ref())));
        }
        CalibrationPhase::SelectCorrection {
            preflight,
            selection,
        } => {
            let ctx = CorrectionViewCtx {
                state,
                preflight,
                selection,
            };
            append_correction_rows(&ctx, menu_layer, rows);
        }
        CalibrationPhase::HardwareAdjust { selection, adjust } => {
            append_hardware_rows(look, selection, adjust, rows);
        }
        CalibrationPhase::Measuring { progress, .. } => {
            rows.push(Some(sweep_progress_view(
                look,
                "Measuring patches",
                "Raw bypass active (calibration LUT disabled)",
                progress,
            )));
        }
        CalibrationPhase::Computing { stage, .. } => {
            rows.push(Some(computing_view(look, stage)));
        }
        CalibrationPhase::Verifying { progress, .. } => {
            rows.push(Some(sweep_progress_view(
                look,
                "Verifying profile",
                "Applying generated 3D LUT for independent check",
                progress,
            )));
        }
        CalibrationPhase::ReviewAndActivate { review, .. } => {
            rows.push(Some(review_view(look, review)));
        }
        CalibrationPhase::Error(err) => {
            rows.push(Some(error_view(look, err)));
        }
    }
}

fn lut_basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn calibration_entry_summary(state: &SettingsState, selected: &OutputSummary) -> String {
    let cfg = state.hdr_output_config(&selected.name);
    let active_lut = cfg.calibration_enabled.then(|| {
        state
            .hdr
            .calibration_status
            .get(&selected.name)
            .and_then(|st| st.active_lut.as_ref())
            .map(|lut| lut.profile.as_str())
            .or(cfg.calibration_profile.as_deref())
            .map(lut_basename)
    });
    let de_summary = match (
        cfg.calibration_avg_de2000.as_option(),
        cfg.calibration_max_de2000.as_option(),
    ) {
        (Some(avg), Some(max)) => Some(format!("avg \u{0394}E {avg:.2}, max {max:.2}")),
        _ => None,
    };
    match (active_lut.flatten(), de_summary) {
        (Some(name), Some(de)) => format!("Active LUT: {name} \u{00B7} {de}"),
        (Some(name), None) => format!("Active LUT: {name}"),
        (None, Some(de)) => format!("Last profile: {de}"),
        (None, None) => WIZARD_META.description.to_owned(),
    }
}

pub(super) fn calibration_entry_row(state: &SettingsState, selected: &OutputSummary) -> El {
    let look = &state.look;
    let cfg = state.hdr_output_config(&selected.name);
    let summary = calibration_entry_summary(state, selected);
    let output = selected.name.clone();
    let hdr_active = selected.hdr_active;
    let start_btn = action_button(
        look,
        format!("hdr-cal-start-{}", selected.name),
        "Start Calibration",
        Some(IconName::Sliders),
        true,
        !selected.enabled,
        move |s, _| s.start_hdr_calibration(&output, hdr_active),
    );
    let mut controls = row().gap(8.0).items_center();
    if cfg.calibration_enabled {
        controls = controls.child(badge_pill(look, "Active", BadgeTone::Accent));
    }
    controls = controls.child(start_btn);
    option_row(
        look,
        RowSpec::new(WIZARD_META.id, "HDR Calibration", &summary),
        controls,
    )
}

fn step_indicator_row(look: &KylverLook, current: CalibrationStepKind) -> El {
    let mut strip = row()
        .key("hdr-cal-step-indicator")
        .w_full()
        .px(18.0)
        .py(12.0)
        .gap(6.0)
        .items_center();
    for &step in ACTIVE_STEPS {
        let tone = if step == current {
            BadgeTone::Accent
        } else {
            BadgeTone::Muted
        };
        strip = strip.child(badge_pill(look, step.label(), tone));
    }
    strip
}

fn preflight_view(look: &KylverLook, report: Option<&CalibrationPreflightReport>) -> El {
    let Some(report) = report else {
        return option_row(
            look,
            RowSpec::new(
                "hdr-cal-preflight",
                "Checking ArgyllCMS & colorimeter",
                "Probing spotread, colprof, collink, USB sensor access, and CCSS files.",
            ),
            badge_pill(look, "Probing", BadgeTone::Accent),
        );
    };
    let tools_label = if report.tools.all_present() {
        "Tools OK".to_owned()
    } else {
        format!("Missing: {}", report.tools.missing().join(", "))
    };
    let sensor_label = report
        .sensor
        .instrument_name
        .as_deref()
        .unwrap_or(if report.sensor.connected {
            "Sensor ready"
        } else {
            "No sensor"
        })
        .to_owned();
    let ccss_label = format!("{} CCSS", report.ccss_entries.len());
    option_row(
        look,
        RowSpec::new(
            "hdr-cal-preflight",
            "Preflight status",
            "Required tools, connected colorimeter, and discovered spectral corrections.",
        ),
        row()
            .gap(6.0)
            .items_center()
            .child(badge_pill(
                look,
                tools_label,
                if report.tools.all_present() {
                    BadgeTone::Accent
                } else {
                    BadgeTone::Muted
                },
            ))
            .child(badge_pill(
                look,
                sensor_label,
                if report.sensor.connected {
                    BadgeTone::Accent
                } else {
                    BadgeTone::Muted
                },
            ))
            .child(badge_pill(look, ccss_label, BadgeTone::Muted)),
    )
}

fn append_correction_rows(
    ctx: &CorrectionViewCtx<'_>,
    menu_layer: &mut Vec<El>,
    rows: &mut Vec<Option<El>>,
) {
    let look = &ctx.state.look;
    rows.push(Some(target_mode_row(look, ctx.selection)));
    rows.push(Some(display_type_row(ctx, menu_layer)));
    rows.push(Some(ccss_row(ctx, menu_layer)));
    rows.push(Some(patch_preset_row(ctx, menu_layer)));
    rows.push(Some(window_area_row(look, ctx.selection)));
    rows.push(Some(lut_size_row(look, ctx.selection)));
    rows.push(Some(switch_row(
        look,
        RowSpec::new(
            "hdr-cal-tetrahedral",
            "Tetrahedral interpolation",
            "Use 6-simplex tetrahedral lookup for smoother gradients (recommended for 33\u{00B3}).",
        ),
        ctx.selection.tetrahedral,
        |s, on, _| {
            s.dispatch_calibration_event(CalibrationEvent::SelectTetrahedral(on));
        },
    )));
    let next_btn = action_button(
        look,
        "hdr-cal-continue-adjust".to_owned(),
        "Continue to Adjust",
        Some(IconName::Check),
        true,
        false,
        |s, _| s.dispatch_calibration_event(CalibrationEvent::ContinueToHardwareAdjust),
    );
    rows.push(Some(
        row()
            .key("hdr-cal-correction-actions")
            .w_full()
            .px(18.0)
            .py(12.0)
            .child(el().grow(1.0))
            .child(next_btn),
    ));
}

struct SegmentEventSpec<'a, T> {
    row: RowSpec<'a>,
    current: T,
    items: &'a [(&'a str, T)],
    make_event: fn(T) -> CalibrationEvent,
}

fn segmented_event_row<T: Copy + PartialEq + 'static>(
    look: &KylverLook,
    spec: SegmentEventSpec<'_, T>,
) -> El {
    let make_event = spec.make_event;
    let choices: Vec<OwnedSegmentChoice> = spec
        .items
        .iter()
        .map(|&(label, value)| {
            (
                label.to_owned(),
                spec.current == value,
                Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                    s.dispatch_calibration_event(make_event(value));
                }) as PickHandler,
            )
        })
        .collect();
    option_row(
        look,
        spec.row,
        segmented_toggles_owned(look, spec.row.key, choices),
    )
}

fn target_mode_row(look: &KylverLook, selection: &CalibrationSelection) -> El {
    segmented_event_row(
        look,
        SegmentEventSpec {
            row: RowSpec::new(
                "hdr-cal-target-mode",
                "Target mode",
                "Choose HDR10 ST 2084 PQ or wide-gamut SDR calibration.",
            ),
            current: selection.target_mode,
            items: &[
                ("HDR10 PQ", CalibrationTargetMode::Hdr10Pq),
                ("SDR RGB", CalibrationTargetMode::SdrRgb),
            ],
            make_event: CalibrationEvent::SelectTargetMode,
        },
    )
}

fn display_type_row(ctx: &CorrectionViewCtx<'_>, menu_layer: &mut Vec<El>) -> El {
    let look = &ctx.state.look;
    let current_code = ctx.selection.display_type.as_deref().unwrap_or("");
    let current_label = DISPLAY_TYPE_OPTIONS
        .iter()
        .find(|(code, _)| *code == current_code)
        .map_or("Auto", |(_, label)| *label);
    let options = DISPLAY_TYPE_OPTIONS
        .iter()
        .map(|&(code, label)| {
            let value = (!code.is_empty()).then(|| code.to_owned());
            ChoiceOption::new(label, current_code == code, move |s, _| {
                s.dispatch_calibration_event(CalibrationEvent::SelectDisplayType(value.clone()));
            })
        })
        .collect();
    let menu = choice_menu(
        ctx.state,
        look,
        ChoiceSpec {
            id: Cow::Borrowed("hdr-cal-display-type"),
            title: Cow::Borrowed("Display type"),
            current: current_label.to_owned(),
            disabled: false,
            options,
        },
        menu_layer,
    );
    option_row(
        look,
        RowSpec::new(
            "hdr-cal-display-type",
            "Display type (-y)",
            "ArgyllCMS instrument display-type selector.",
        ),
        menu,
    )
}

fn ccss_row(ctx: &CorrectionViewCtx<'_>, menu_layer: &mut Vec<El>) -> El {
    let look = &ctx.state.look;
    let selection = ctx.selection;
    let current = selection.ccss_name.as_deref().unwrap_or("None");
    let mut options = vec![ChoiceOption::new(
        "None",
        selection.ccss_name.is_none(),
        |s, _| {
            s.dispatch_calibration_event(CalibrationEvent::SelectCcss {
                name: None,
                path: None,
            });
        },
    )];
    for entry in &ctx.preflight.ccss_entries {
        let name = entry.name.clone();
        let path = entry.path.clone();
        let active = selection.ccss_path.as_deref() == Some(entry.path.as_path());
        options.push(ChoiceOption::new(
            entry.name.clone(),
            active,
            move |s, _| {
                s.dispatch_calibration_event(CalibrationEvent::SelectCcss {
                    name: Some(name.clone()),
                    path: Some(path.clone()),
                });
            },
        ));
    }
    let menu = choice_menu(
        ctx.state,
        look,
        ChoiceSpec {
            id: Cow::Borrowed("hdr-cal-ccss"),
            title: Cow::Borrowed("CCSS correction"),
            current: current.to_owned(),
            disabled: false,
            options,
        },
        menu_layer,
    );
    option_row(
        look,
        RowSpec::new(
            "hdr-cal-ccss",
            "Spectral correction (CCSS)",
            "Match panel backlight or OLED emitters for accurate colorimeter matrixing.",
        ),
        menu,
    )
}

fn patch_preset_row(ctx: &CorrectionViewCtx<'_>, menu_layer: &mut Vec<El>) -> El {
    let look = &ctx.state.look;
    let selection = ctx.selection;
    let presets = calibration_presets_for(selection.target_mode, CalibrationPresetKind::Profiling);
    let current_label = presets
        .iter()
        .find(|p| p.slug == selection.patch_preset_slug)
        .map_or_else(|| selection.patch_preset_slug.clone(), |p| p.label.clone());
    let options = presets
        .into_iter()
        .map(|preset| {
            let active = preset.slug == selection.patch_preset_slug;
            let slug = preset.slug;
            ChoiceOption::new(preset.label, active, move |s, _| {
                s.dispatch_calibration_event(CalibrationEvent::SelectPatchPreset {
                    slug: slug.clone(),
                });
            })
        })
        .collect();
    let menu = choice_menu(
        ctx.state,
        look,
        ChoiceSpec {
            id: Cow::Borrowed("hdr-cal-preset"),
            title: Cow::Borrowed("Patch preset"),
            current: current_label.to_owned(),
            disabled: false,
            options,
        },
        menu_layer,
    );
    option_row(
        look,
        RowSpec::new(
            "hdr-cal-preset",
            "Patch preset",
            "Profiling sweep pattern matching target encoding.",
        ),
        menu,
    )
}

fn window_area_row(look: &KylverLook, selection: &CalibrationSelection) -> El {
    segmented_event_row(
        look,
        SegmentEventSpec {
            row: RowSpec::new(
                "hdr-cal-window-area",
                "Patch window size",
                "Centered APL window fraction for OLED/Mini-LED stability.",
            ),
            current: selection.window_area,
            items: &[
                (
                    CalibrationWindowArea::Pct5.label(),
                    CalibrationWindowArea::Pct5,
                ),
                (
                    CalibrationWindowArea::Pct10.label(),
                    CalibrationWindowArea::Pct10,
                ),
                (
                    CalibrationWindowArea::Pct18.label(),
                    CalibrationWindowArea::Pct18,
                ),
            ],
            make_event: CalibrationEvent::SelectWindowArea,
        },
    )
}

fn lut_size_row(look: &KylverLook, selection: &CalibrationSelection) -> El {
    segmented_event_row(
        look,
        SegmentEventSpec {
            row: RowSpec::new(
                "hdr-cal-lut-size",
                "3D LUT resolution",
                "33\u{00B3} is fast (~281 KiB); 65\u{00B3} offers maximum grid density (~2.1 MiB).",
            ),
            current: selection.lut_size,
            items: &[
                ("33\u{00B3}", CalibrationLutOption::Size33),
                ("65\u{00B3}", CalibrationLutOption::Size65),
            ],
            make_event: CalibrationEvent::SelectLutSize,
        },
    )
}

fn append_hardware_rows(
    look: &KylverLook,
    selection: &CalibrationSelection,
    adjust: &HardwareAdjustState,
    rows: &mut Vec<Option<El>>,
) {
    rows.push(Some(hardware_reading_row(look, adjust)));
    rows.push(Some(checklist_row(
        look,
        RowSpec::new(
            "hdr-cal-check-dtm",
            "Dynamic Tone Mapping (DTM) disabled",
            "Turn off monitor dynamic contrast and active tone mapping.",
        ),
        adjust.dtm_disabled_confirmed,
        |on| CalibrationEvent::ToggleChecklist {
            dtm_disabled: Some(on),
            hgig_enabled: None,
            true_black_enabled: None,
        },
    )));
    if selection.target_mode == CalibrationTargetMode::Hdr10Pq {
        rows.push(Some(checklist_row(
            look,
            RowSpec::new(
                "hdr-cal-check-hgig",
                "HGiG / static EOTF enabled",
                "Lock HDR10 clipping to native panel knee for deterministic tracking.",
            ),
            adjust.hgig_confirmed,
            |on| CalibrationEvent::ToggleChecklist {
                dtm_disabled: None,
                hgig_enabled: Some(on),
                true_black_enabled: None,
            },
        )));
    }
    rows.push(Some(checklist_row(
        look,
        RowSpec::new(
            "hdr-cal-check-black",
            "True Black / reference brightness confirmed",
            "Verify black-level mode and panel OSD preset match target viewing.",
        ),
        adjust.true_black_confirmed,
        |on| CalibrationEvent::ToggleChecklist {
            dtm_disabled: None,
            hgig_enabled: None,
            true_black_enabled: Some(on),
        },
    )));
    rows.push(Some(hardware_actions_row(look, selection, adjust)));
}

fn hardware_reading_row(look: &KylverLook, adjust: &HardwareAdjustState) -> El {
    let reading_text = match (adjust.luminance_nits, adjust.cct_k) {
        (Some(nits), Some(cct)) => format!("{nits:.1} nit \u{00B7} {cct:.0} K"),
        _ => "Waiting for live spotread reading on 100% white patch.".to_owned(),
    };
    let (label, tone) = if adjust.dtm_warning {
        ("Check DTM", BadgeTone::Accent)
    } else {
        ("Live", BadgeTone::Muted)
    };
    option_row(
        look,
        RowSpec::new("hdr-cal-live-read", "White patch reading", &reading_text),
        badge_pill(look, label, tone),
    )
}

fn checklist_row(
    look: &KylverLook,
    spec: RowSpec<'_>,
    checked: bool,
    make_event: fn(bool) -> CalibrationEvent,
) -> El {
    switch_row(look, spec, checked, move |s, on, _| {
        s.dispatch_calibration_event(make_event(on));
    })
}

fn hardware_actions_row(
    look: &KylverLook,
    selection: &CalibrationSelection,
    adjust: &HardwareAdjustState,
) -> El {
    let total =
        calibration_preset_by_slug(&selection.patch_preset_slug).map_or(0, |p| p.patches.len());
    let start_sweep = action_button(
        look,
        "hdr-cal-start-sweep".to_owned(),
        "Start Sweep",
        Some(IconName::Check),
        true,
        !adjust.checklist_complete(selection.target_mode),
        move |s, _| {
            s.dispatch_calibration_event(CalibrationEvent::ConfirmHardwareAdjust {
                total_patches: total,
            });
        },
    );
    row()
        .key("hdr-cal-adjust-actions")
        .w_full()
        .px(18.0)
        .py(12.0)
        .child(el().grow(1.0))
        .child(start_sweep)
}

fn sweep_progress_view(look: &KylverLook, title: &str, desc: &str, progress: &SweepProgress) -> El {
    let pct = (progress.fraction() * 100.0).round();
    let count = format!("{} / {} ({pct:.0}%)", progress.completed, progress.total);
    let track_w = 180.0_f32;
    let fill_w = (track_w * progress.fraction()).clamp(0.0, track_w);
    let bar = el()
        .size(track_w, PROGRESS_BAR_HEIGHT)
        .radius(PROGRESS_BAR_HEIGHT / 2.0)
        .fill(look.fill.muted)
        .border(1.0, control_border(look))
        .child(
            el().size(fill_w, PROGRESS_BAR_HEIGHT)
                .radius(PROGRESS_BAR_HEIGHT / 2.0)
                .fill(look.kit.c.bg_accent),
        );
    let detail = if progress.eta_secs > 0 {
        format!("{desc} \u{00B7} ETA {}s", progress.eta_secs)
    } else {
        desc.to_owned()
    };
    option_row(
        look,
        RowSpec::new("hdr-cal-sweep-progress", title, &detail),
        row().gap(10.0).items_center().child(bar).child(
            text(count)
                .font(compact_font(look))
                .color(look.kit.c.text_base),
        ),
    )
}

fn computing_view(look: &KylverLook, stage: &str) -> El {
    option_row(
        look,
        RowSpec::new("hdr-cal-computing", "Computing ICC & 3D LUT", stage),
        badge_pill(look, "Working", BadgeTone::Accent),
    )
}

fn review_view(look: &KylverLook, review: &CalibrationReviewData) -> El {
    let s = &review.after;
    let top_row = metric_row(
        look,
        [
            ("Avg \u{0394}E2000", format!("{:.2}", s.avg_de2000)),
            ("Max \u{0394}E2000", format!("{:.2}", s.max_de2000)),
            ("White CCT", format!("{:.0} K", s.white_point_cct_k)),
        ],
    );
    let bottom_row = metric_row(
        look,
        [
            ("Peak", format!("{:.1} nit", s.peak_nits)),
            ("Black", format!("{:.4} nit", s.min_nits)),
            ("EOTF max err", format!("{:.2}%", s.eotf_max_error_pct)),
        ],
    );
    let actions = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(el().grow(1.0))
        .child(action_button(
            look,
            "hdr-cal-discard".to_owned(),
            "Discard",
            Some(IconName::Close),
            false,
            false,
            |s, _| s.dispatch_calibration_event(CalibrationEvent::DiscardProfile),
        ))
        .child(action_button(
            look,
            "hdr-cal-activate".to_owned(),
            "Activate Profile",
            Some(IconName::Check),
            true,
            false,
            |s, _| s.dispatch_calibration_event(CalibrationEvent::ActivateProfile),
        ));
    col()
        .key("hdr-cal-review")
        .w_full()
        .px(18.0)
        .py(14.0)
        .gap(10.0)
        .child(
            text("Verification Summary")
                .font(row_title_font(look))
                .color(look.kit.c.text_strong),
        )
        .child(top_row)
        .child(bottom_row)
        .child(actions)
}

fn metric_row(look: &KylverLook, items: [(&str, String); 3]) -> El {
    let mut strip = row().w_full().gap(8.0).items_center();
    for (label, value) in items {
        strip = strip.child(metric_chip(look, label, value).grow(1.0).min_w(0.0));
    }
    strip
}

fn metric_chip(look: &KylverLook, label: &str, value: String) -> El {
    col()
        .px(10.0)
        .py(8.0)
        .gap(2.0)
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(1.0, control_border(look))
        .child(
            text(label.to_owned())
                .font(small_medium_font(look))
                .color(look.kit.c.text_muted),
        )
        .child(
            text(value)
                .font(compact_font(look))
                .color(look.kit.c.text_strong),
        )
}

fn error_view(look: &KylverLook, err: &CalibrationErrorState) -> El {
    let mut actions = row().gap(8.0).items_center();
    if err.recoverable {
        actions = actions.child(action_button(
            look,
            "hdr-cal-retry".to_owned(),
            "Retry",
            Some(IconName::Refresh),
            true,
            false,
            |s, _| s.dispatch_calibration_event(CalibrationEvent::Retry),
        ));
    }
    actions = actions.child(action_button(
        look,
        "hdr-cal-dismiss-error".to_owned(),
        "Dismiss",
        Some(IconName::Close),
        false,
        false,
        |s, _| s.dispatch_calibration_event(CalibrationEvent::DismissError),
    ));
    option_row(
        look,
        RowSpec::new("hdr-cal-error", "Calibration error", &err.reason),
        actions,
    )
}

fn cancel_footer(look: &KylverLook, step: CalibrationStepKind) -> El {
    let note = if matches!(
        step,
        CalibrationStepKind::Measuring | CalibrationStepKind::Verifying
    ) {
        "HDR mutations locked during active measurement."
    } else {
        "Cancelling immediately clears any active calibration patch."
    };
    row()
        .key("hdr-cal-cancel-footer")
        .w_full()
        .px(18.0)
        .py(12.0)
        .gap(12.0)
        .items_center()
        .child(
            text(note)
                .font(row_desc_font(look))
                .color(look.kit.c.text_muted)
                .grow(1.0)
                .wrap(),
        )
        .child(action_button(
            look,
            "hdr-cal-cancel".to_owned(),
            "Cancel",
            Some(IconName::Close),
            false,
            false,
            |s, _| s.dispatch_calibration_event(CalibrationEvent::Cancel),
        ))
}
