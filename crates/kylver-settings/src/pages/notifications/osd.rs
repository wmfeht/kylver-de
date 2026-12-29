// SPDX-License-Identifier: MIT

use kylver_kit::KylverLook;
use kylver_services::{
    MAX_OSD_BOTTOM_MARGIN, MAX_OSD_TIMEOUT_MS, MIN_OSD_BOTTOM_MARGIN, MIN_OSD_TIMEOUT_MS, OsdConfig,
};
use rune::El;

use super::search::{
    OSD_BOTTOM_MARGIN_META, OSD_SHOW_BRIGHTNESS_META, OSD_SHOW_KBD_BRIGHTNESS_META,
    OSD_SHOW_KBD_LAYOUT_META, OSD_SHOW_LOCK_KEYS_META, OSD_SHOW_MIC_META,
    OSD_SHOW_NIGHT_LIGHT_META, OSD_SHOW_POWER_PROFILE_META, OSD_SHOW_VOLUME_META, OSD_TIMEOUT_META,
};
use crate::controls::{Range, RowSpec, group_card, keyed_number_stepper, option_row, switch_row};
use crate::search::SearchQuery;
use crate::state::SettingsState;

type OsdToggleSpec = (crate::search::SearchMeta, bool, fn(&mut OsdConfig, bool));

pub(super) fn osd_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let cfg = &state.shell_config.osd;
    let mut rows = Vec::new();

    if OSD_TIMEOUT_META.matches(query) {
        rows.push(Some(timeout_row(state, look, cfg)));
    }
    if OSD_BOTTOM_MARGIN_META.matches(query) {
        rows.push(Some(bottom_margin_row(state, look, cfg)));
    }

    let toggles: [OsdToggleSpec; 8] = [
        (OSD_SHOW_VOLUME_META, cfg.show_volume, |c, on| {
            c.show_volume = on
        }),
        (OSD_SHOW_MIC_META, cfg.show_mic, |c, on| c.show_mic = on),
        (OSD_SHOW_BRIGHTNESS_META, cfg.show_brightness, |c, on| {
            c.show_brightness = on
        }),
        (
            OSD_SHOW_KBD_BRIGHTNESS_META,
            cfg.show_kbd_brightness,
            |c, on| c.show_kbd_brightness = on,
        ),
        (OSD_SHOW_KBD_LAYOUT_META, cfg.show_kbd_layout, |c, on| {
            c.show_kbd_layout = on
        }),
        (OSD_SHOW_LOCK_KEYS_META, cfg.show_lock_keys, |c, on| {
            c.show_lock_keys = on
        }),
        (
            OSD_SHOW_POWER_PROFILE_META,
            cfg.show_power_profile,
            |c, on| c.show_power_profile = on,
        ),
        (OSD_SHOW_NIGHT_LIGHT_META, cfg.show_night_light, |c, on| {
            c.show_night_light = on
        }),
    ];
    for (meta, enabled, assign) in toggles {
        if meta.matches(query) {
            rows.push(Some(osd_switch(look, meta.row_spec(), enabled, assign)));
        }
    }

    group_card(look, rows)
}

fn timeout_row(state: &SettingsState, look: &KylverLook, cfg: &OsdConfig) -> El {
    let ctrl = keyed_number_stepper(
        state,
        look,
        "notifications-osd-timeout".to_owned(),
        "OSD auto-dismiss timeout".to_owned(),
        f64::from(cfg.timeout_ms),
        Range::new(
            f64::from(MIN_OSD_TIMEOUT_MS),
            f64::from(MAX_OSD_TIMEOUT_MS),
            100.0,
        ),
        "ms",
        false,
        |s, v, _| {
            let clamped = (v.round().max(0.0) as u32).clamp(MIN_OSD_TIMEOUT_MS, MAX_OSD_TIMEOUT_MS);
            s.update_shell_config(|shell| shell.osd.timeout_ms = clamped);
        },
    );
    option_row(look, OSD_TIMEOUT_META.row_spec(), ctrl)
}

fn bottom_margin_row(state: &SettingsState, look: &KylverLook, cfg: &OsdConfig) -> El {
    let ctrl = keyed_number_stepper(
        state,
        look,
        "notifications-osd-bottom-margin".to_owned(),
        "OSD bottom margin".to_owned(),
        f64::from(cfg.bottom_margin),
        Range::new(
            f64::from(MIN_OSD_BOTTOM_MARGIN),
            f64::from(MAX_OSD_BOTTOM_MARGIN),
            4.0,
        ),
        "px",
        false,
        |s, v, _| {
            let clamped =
                (v.round().max(0.0) as u32).clamp(MIN_OSD_BOTTOM_MARGIN, MAX_OSD_BOTTOM_MARGIN);
            s.update_shell_config(|shell| shell.osd.bottom_margin = clamped);
        },
    );
    option_row(look, OSD_BOTTOM_MARGIN_META.row_spec(), ctrl)
}

fn osd_switch(
    look: &KylverLook,
    spec: RowSpec<'_>,
    enabled: bool,
    assign: fn(&mut OsdConfig, bool),
) -> El {
    switch_row(look, spec, enabled, move |s, on, _| {
        s.update_shell_config(|shell| assign(&mut shell.osd, on));
    })
}
