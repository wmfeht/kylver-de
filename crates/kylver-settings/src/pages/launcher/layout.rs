// SPDX-License-Identifier: MIT

use kylver_kit::KylverLook;
use kylver_services::MAX_RECENT_LIMIT;
use rune::{El, Tx, col, row, text};

use super::stepper::{StepperSpec, joined_stepper};
use super::{
    AUTO_INSET_META, CUSTOM_INSET_MAX_PX, CUSTOM_INSET_META, MENU_DIM_META, OPEN_WINDOWS_META,
    RECENT_FILES_META, TRANSPARENCY_META,
};
use crate::controls::{
    Range, focus_parent_if_collapsed, group_card, option_row, row_desc_font, row_title_font,
    slider_field_el, switch_row,
};
use crate::search::SearchQuery;
use crate::state::SettingsState;

pub fn apply_menu_backdrop_dim(state: &mut SettingsState, percent: f64, _tx: &mut Tx) {
    let dim = (percent.round().clamp(0.0, 100.0)) as u8;
    state.update_shell_config(|cfg| cfg.launcher.backdrop_dim = dim);
}

pub(super) fn search_results_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let mut rows = Vec::new();
    let cfg = &state.shell_config.launcher;

    if OPEN_WINDOWS_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            OPEN_WINDOWS_META.row_spec(),
            cfg.show_open_windows,
            |s, on, _| s.update_shell_config(|shell| shell.launcher.show_open_windows = on),
        )));
    }
    if RECENT_FILES_META.matches(query) {
        rows.push(Some(recent_files_row(state, look, cfg.max_recent)));
    }
    group_card(look, rows)
}

pub(super) fn layout_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let mut rows = Vec::new();
    let cfg = &state.shell_config.launcher;

    if AUTO_INSET_META.matches(query) || CUSTOM_INSET_META.matches(query) {
        rows.push(Some(auto_inset_row(
            look,
            cfg.top_inset_auto,
            cfg.top_inset_px,
        )));
    }
    if !cfg.top_inset_auto && CUSTOM_INSET_META.matches(query) {
        rows.push(Some(custom_inset_row(state)));
    }
    if MENU_DIM_META.matches(query) {
        rows.push(Some(menu_dimming_row(state)));
    }
    if TRANSPARENCY_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            TRANSPARENCY_META.row_spec(),
            cfg.transparency,
            |s, on, _| s.update_shell_config(|shell| shell.launcher.transparency = on),
        )));
    }
    group_card(look, rows)
}

fn menu_dimming_row(state: &SettingsState) -> El {
    let look = &state.look;
    let slider = slider_field_el(
        state,
        look,
        "launcher-menu-backdrop-dim",
        MENU_DIM_META.label,
        |s| &s.menu_backdrop_dim,
        |s| &mut s.menu_backdrop_dim,
        &[],
        false,
        apply_menu_backdrop_dim,
    );
    option_row(look, MENU_DIM_META.row_spec(), slider)
}

fn recent_files_row(state: &SettingsState, look: &KylverLook, max_recent: usize) -> El {
    let ctrl = joined_stepper(
        state,
        look,
        StepperSpec {
            key: "launcher-max-recent",
            label: "Max recent files",
            value: max_recent as f64,
            range: Range::new(0.0, MAX_RECENT_LIMIT as f64, 1.0),
            unit: "",
            disabled: false,
        },
        |s, v, _| {
            let count = (v.round().max(0.0) as usize).min(MAX_RECENT_LIMIT);
            s.update_shell_config(|shell| shell.launcher.max_recent = count);
        },
    );
    option_row(look, RECENT_FILES_META.row_spec(), ctrl)
}

fn auto_inset_description(top_inset_auto: bool, top_inset_px: f32) -> String {
    if top_inset_auto {
        format!(
            "Using bar height. Turn this off to edit Custom top inset ({:.0} px saved).",
            top_inset_px
        )
    } else {
        AUTO_INSET_META.description.to_owned()
    }
}

fn auto_inset_row(look: &KylverLook, top_inset_auto: bool, top_inset_px: f32) -> El {
    let description = auto_inset_description(top_inset_auto, top_inset_px);
    let mut spec = AUTO_INSET_META.row_spec();
    spec.description = &description;
    switch_row(look, spec, top_inset_auto, |s, auto, tx| {
        s.update_shell_config(|shell| shell.launcher.top_inset_auto = auto);
        if auto {
            let _ = focus_parent_if_collapsed(
                tx,
                "settings-switch-launcher-top-inset-auto",
                &["launcher-top-inset-px"],
            );
        }
    })
}

fn custom_inset_row(state: &SettingsState) -> El {
    let look = &state.look;
    let c = &look.kit.c;
    let cfg = &state.shell_config.launcher;
    let control = joined_stepper(
        state,
        look,
        StepperSpec {
            key: "launcher-top-inset-px",
            label: "Custom top inset",
            value: f64::from(cfg.top_inset_px),
            range: Range::new(0.0, CUSTOM_INSET_MAX_PX, 1.0),
            unit: "px",
            disabled: false,
        },
        |s, v, _| {
            s.update_shell_config(|shell| {
                shell.launcher.top_inset_auto = false;
                shell.launcher.top_inset_px = v.clamp(0.0, CUSTOM_INSET_MAX_PX) as f32;
            });
        },
    );
    let copy = col()
        .grow(1.0)
        .shrink()
        .min_w(220.0)
        .gap(3.0)
        .child(
            text(CUSTOM_INSET_META.label.to_owned())
                .key(format!("settings-row-title-{}", CUSTOM_INSET_META.id))
                .font(row_title_font(look))
                .color(c.text_base)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(
            text(CUSTOM_INSET_META.description.to_owned())
                .font(row_desc_font(look))
                .color(c.text_muted)
                .wrap(),
        );

    row()
        .key(format!("settings-row-{}", CUSTOM_INSET_META.id))
        .w_full()
        .min_w(0.0)
        .pl(38.0)
        .pr(18.0)
        .py(15.0)
        .flex_wrap()
        .gaps(10.0, look.space.xl)
        .items_center()
        .child(copy)
        .child(control)
}
