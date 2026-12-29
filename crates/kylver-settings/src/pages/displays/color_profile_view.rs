// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_protocol::ipc::OutputSummary;
use kylver_tokens::hdr::OutputHdrConfig;
use rune::{El, col, el, row, text};

use super::SectionContext;
use super::color_profile_state::ColorProfileProgressState;
use crate::controls::{
    BadgeTone, RowSpec, action_button, badge_pill, compact_font, control_border, group_card,
    option_row, row_desc_font, row_title_font, switch_control,
};
use crate::host::OutputCalibrationStatusSnapshot;
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

const PROGRESS_BAR_HEIGHT: f32 = 8.0;

pub(super) const COLOR_PROFILE_META: SearchMeta = SearchMeta::new(
    "displays-color-profile",
    "Color profile",
    "Assign, enable, export, or reset per-monitor ICC/ICM or 3D LUT calibration profiles.",
    "color profile icc icm cube calibration vcgt gamut delta-e sdr hdr import export reset default",
);

pub(super) fn matches_query(query: &SearchQuery) -> bool {
    COLOR_PROFILE_META.matches(query)
}

fn should_show_section(ctx: &SectionContext<'_>, selected: &OutputSummary) -> bool {
    selected.enabled && (ctx.output_hit || matches_query(ctx.query))
}

pub(super) fn color_profile_section(
    ctx: &SectionContext<'_>,
    selected: &OutputSummary,
) -> Option<El> {
    if !should_show_section(ctx, selected) {
        return None;
    }
    let state = ctx.state;
    let look = &state.look;
    let cfg = state.hdr_output_config(&selected.name);
    let status = state
        .hdr
        .calibration_status
        .get(&selected.name)
        .filter(|s| s.hdr_enabled == selected.hdr_enabled);
    let slot_spec = active_slot_spec(&cfg, selected.hdr_enabled);
    let error = state
        .hardware_ops
        .color_profile_ui
        .error_for(&selected.name)
        .or_else(|| status.and_then(|s| s.last_error.as_deref()));

    let mut rows = vec![Some(active_profile_row(
        state,
        ActiveProfileRowData {
            selected,
            cfg: &cfg,
            status,
            slot_spec,
        },
    ))];
    if let Some(err_text) = error {
        rows.push(Some(fallback_error_row(look, &selected.name, err_text)));
    }
    rows.push(Some(profile_actions_row(
        look,
        selected,
        slot_spec.is_some(),
        state.is_calibration_mutation_locked(Some(&selected.name)),
    )));
    group_card(look, rows).map(|card| card.key("displays-color-profile-card"))
}

fn active_slot_spec(cfg: &OutputHdrConfig, hdr_enabled: bool) -> Option<&str> {
    let raw = if hdr_enabled {
        cfg.calibration_profile.as_deref()
    } else {
        cfg.calibration_sdr_profile.as_deref()
    };
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn profile_basename(spec: &str) -> &str {
    spec.rsplit('/').next().unwrap_or(spec)
}

fn active_profile_description(
    cfg: &OutputHdrConfig,
    status: Option<&OutputCalibrationStatusSnapshot>,
    slot_spec: Option<&str>,
) -> String {
    let Some(spec) = slot_spec else {
        return "Default (EDID / sRGB)".to_owned();
    };
    let name = status
        .and_then(|s| s.active_lut.as_ref())
        .and_then(|lut| lut.description.as_deref())
        .filter(|d| !d.trim().is_empty())
        .unwrap_or_else(|| profile_basename(spec));
    let mut parts = vec![name.to_owned()];
    if !cfg.calibration_enabled {
        parts.push("Disabled (A/B bypass)".to_owned());
    }
    if let (Some(avg), Some(max)) = (
        cfg.calibration_avg_de2000.as_option(),
        cfg.calibration_max_de2000.as_option(),
    ) {
        parts.push(format!("avg \u{0394}E {avg:.2}, max {max:.2}"));
    }
    parts.join(" \u{00B7} ")
}

struct ActiveProfileRowData<'a> {
    selected: &'a OutputSummary,
    cfg: &'a OutputHdrConfig,
    status: Option<&'a OutputCalibrationStatusSnapshot>,
    slot_spec: Option<&'a str>,
}

fn active_profile_row(state: &SettingsState, data: ActiveProfileRowData<'_>) -> El {
    let ActiveProfileRowData {
        selected,
        cfg,
        status,
        slot_spec,
    } = data;
    let look = &state.look;
    let desc = active_profile_description(cfg, status, slot_spec);
    let slot_label = if selected.hdr_enabled { "HDR" } else { "SDR" };
    let slot_tone = if selected.hdr_enabled {
        BadgeTone::Accent
    } else {
        BadgeTone::Muted
    };
    let vcgt = status
        .and_then(|s| s.active_lut.as_ref())
        .is_some_and(|l| l.vcgt_present);
    let locked = state.is_calibration_mutation_locked(Some(&selected.name));
    let toggle_disabled = slot_spec.is_none() || locked;
    let conn = selected.name.clone();
    let toggle = switch_control(
        look,
        format!("color-profile-enable-{}", selected.name),
        &format!("Enable color profile on {}", selected.name),
        cfg.calibration_enabled && slot_spec.is_some(),
        toggle_disabled,
        move |s, on, _| {
            s.toggle_color_profile_enabled(&conn, on);
        },
    );
    let mut trailing = row().gap(8.0).items_center();
    if vcgt {
        trailing = trailing.child(badge_pill(look, "vcgt", BadgeTone::Muted));
    }
    trailing = trailing
        .child(badge_pill(look, slot_label, slot_tone))
        .child(toggle);
    option_row(
        look,
        RowSpec::new(
            &format!("color-profile-active-{}", selected.name),
            "Active color profile",
            &desc,
        ),
        trailing,
    )
}

fn fallback_error_row(look: &KylverLook, output_name: &str, err_text: &str) -> El {
    let danger = &look.kit.c.danger;
    row()
        .key(format!("color-profile-error-{output_name}"))
        .role("alert")
        .w_full()
        .px(18.0)
        .py(11.0)
        .gap(10.0)
        .items_center()
        .fill(danger.bg)
        .border(1.0, danger.border)
        .child(look.icon_el(IconName::Warning, 16.0, danger.icon))
        .child(
            text(format!("Fallback active (default output): {err_text}"))
                .font(row_desc_font(look))
                .color(danger.fg)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
}

fn profile_actions_row(
    look: &KylverLook,
    selected: &OutputSummary,
    has_assigned: bool,
    locked: bool,
) -> El {
    let conn_sel = selected.name.clone();
    let conn_exp = selected.name.clone();
    let conn_clr = selected.name.clone();
    row()
        .key(format!("color-profile-actions-{}", selected.name))
        .w_full()
        .px(18.0)
        .py(12.0)
        .gap(8.0)
        .flex_wrap()
        .items_center()
        .child(action_button(
            look,
            format!("color-profile-select-{}", selected.name),
            "Select profile from file\u{2026}",
            Some(IconName::Folder),
            true,
            locked,
            move |s, _| {
                s.select_color_profile_from_file(&conn_sel);
            },
        ))
        .child(action_button(
            look,
            format!("color-profile-export-{}", selected.name),
            "Export current profile\u{2026}",
            Some(IconName::Download),
            false,
            false,
            move |s, _| {
                s.export_current_color_profile(&conn_exp);
            },
        ))
        .child(action_button(
            look,
            format!("color-profile-clear-{}", selected.name),
            "Clear",
            Some(IconName::Refresh),
            false,
            locked || !has_assigned,
            move |s, _| {
                s.clear_color_profile(&conn_clr);
            },
        ))
}

fn modal_surface_bg(look: &KylverLook) -> rune::Color {
    if look.transparency.enabled {
        look.transparency.overlay_color(look.bg_overlay)
    } else {
        look.bg_overlay
    }
}

fn progress_bar_track(look: &KylverLook, fraction: f32) -> El {
    let frac = fraction.clamp(0.0, 1.0);
    let fill = |grow: f32| {
        el().grow(grow)
            .min_w(0.0)
            .h_full()
            .radius(PROGRESS_BAR_HEIGHT / 2.0)
            .fill(look.kit.c.bg_accent)
    };
    let mut track = row()
        .grow(1.0)
        .min_w(0.0)
        .h(PROGRESS_BAR_HEIGHT)
        .radius(PROGRESS_BAR_HEIGHT / 2.0)
        .fill(look.fill.muted)
        .border(1.0, control_border(look));
    if frac >= 1.0 {
        track = track.child(fill(1.0));
    } else if frac > 0.0 {
        track = track
            .child(fill(frac))
            .child(el().grow(1.0 - frac).min_w(0.0).h_full());
    }
    track
}

fn progress_bar_row(look: &KylverLook, job: &ColorProfileProgressState) -> El {
    row()
        .w_full()
        .gap(10.0)
        .items_center()
        .child(progress_bar_track(look, job.fraction))
        .child(
            text(format!("{:>3}%", job.percent()))
                .font(compact_font(look))
                .color(look.kit.c.text_base)
                .min_w(42.0),
        )
}

pub(crate) fn color_profile_progress_modal(
    look: &KylverLook,
    job: &ColorProfileProgressState,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let dialog = col()
        .key("color-profile-progress-modal")
        .role("dialog")
        .label(job.kind.title())
        .w_full()
        .max_w(460.0)
        .padding(20.0)
        .gap(14.0)
        .radius(look.round(12.0))
        .fill(modal_surface_bg(look))
        .border(1.0, control_border(look))
        .modal_tx(false, |s: &mut SettingsState, _| {
            s.cancel_color_profile_op();
        })
        .child(
            row()
                .w_full()
                .gap(10.0)
                .items_center()
                .child(
                    text(job.kind.title())
                        .font(row_title_font(look))
                        .color(c.text_strong)
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(badge_pill(look, job.output.clone(), BadgeTone::Muted)),
        )
        .child(
            text(job.stage.clone())
                .font(row_desc_font(look))
                .color(c.text_muted)
                .wrap(),
        )
        .child(progress_bar_row(look, job))
        .child(
            row()
                .w_full()
                .pt(2.0)
                .child(el().grow(1.0))
                .child(action_button(
                    look,
                    "color-profile-progress-cancel".to_owned(),
                    "Cancel",
                    Some(IconName::Close),
                    false,
                    false,
                    |s, _| s.cancel_color_profile_op(),
                )),
        );

    el().key("color-profile-progress-overlay")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .padding(24.0)
        .fill(look.fill.panel_scrim)
        .child(kit.elevate(dialog, &kit.elevation.overlay))
}
