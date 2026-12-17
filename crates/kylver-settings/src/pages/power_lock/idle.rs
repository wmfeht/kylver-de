// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_services::IdleConfig;
use rune::{El, col, row, text};

use crate::controls::{
    DISABLED_OPACITY, Range, RowSpec, card_surface, control_border, group_card,
    keyed_slider_control, option_row, panel_border, readable_accent_ink, row_desc_font,
    small_medium_font, switch_row,
};

use crate::state::SettingsState;

use super::{format_idle_stage_duration, idle_pipeline_ordering_warnings};

pub(super) fn inhibitor_matches(state: &SettingsState, needle: &str) -> bool {
    state.power_lock.active_inhibitors.iter().any(|inh| {
        inh.app.to_ascii_lowercase().contains(needle)
            || inh.reason.to_ascii_lowercase().contains(needle)
    })
}

pub(super) fn section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let idle = &state.shell_config.idle;
    let mut rows = Vec::new();

    let inhibitor_match = !needle.is_empty() && inhibitor_matches(state, needle);
    if matches("power idle stay awake inhibit inhibitor caffeine sleep") || inhibitor_match {
        stay_awake_rows(state, look, &mut rows);
    }

    if matches("power idle pipeline dim screensaver dpms display off lock suspend sleep timeout") {
        rows.push(Some(idle_progression_row(look, idle)));
    }

    timeout_rows(state, matches, &mut rows);
    group_card(look, rows)
}

fn stay_awake_rows(state: &SettingsState, look: &KylverLook, rows: &mut Vec<Option<El>>) {
    let pl = &state.power_lock;
    rows.push(Some(switch_row(
        look,
        RowSpec::new(
            "power-stay-awake",
            "Stay awake",
            "Inhibit automatic screen dimming, display power-off, locking, and suspend.",
        ),
        pl.stay_awake,
        |s, on, _| s.power_set_stay_awake(on),
    )));

    if !pl.active_inhibitors.is_empty() {
        rows.push(Some(inhibitors(state, look)));
    }
}

fn inhibitors(state: &SettingsState, look: &KylverLook) -> El {
    let pl = &state.power_lock;
    let c = &look.kit.c;
    let count = pl.active_inhibitors.len();
    let count_label = if count == 1 {
        "1 active inhibitor".to_owned()
    } else {
        format!("{count} active inhibitors")
    };
    let fill = look.kit.alpha(c.bg_accent, 0.14);
    let border = look.kit.alpha(c.bg_accent, 0.40);
    let ink = readable_accent_ink(look, card_surface(look), fill, c.text_accent);

    let mut badges = row().gap(6.0).items_center().child(
        row()
            .key("power-inhibitor-count-pill")
            .px(8.0)
            .py(2.0)
            .items_center()
            .radius(look.round(999.0).min(10.0))
            .fill(fill)
            .border(1.0, border)
            .child(text(count_label).font(small_medium_font(look)).color(ink)),
    );

    for (idx, inh) in pl.active_inhibitors.iter().take(4).enumerate() {
        let label = if inh.reason.trim().is_empty() {
            inh.app.clone()
        } else {
            format!("{} · {}", inh.app, inh.reason)
        };
        badges = badges.child(
            row()
                .key(format!("power-inhibitor-app-{idx}"))
                .px(8.0)
                .py(2.0)
                .items_center()
                .radius(look.round(999.0).min(10.0))
                .fill(look.fill.muted)
                .border(1.0, panel_border(look))
                .child(
                    text(label)
                        .font(small_medium_font(look))
                        .color(c.text_muted),
                ),
        );
    }

    option_row(
        look,
        RowSpec::new(
            "power-active-inhibitors",
            "Active app inhibitors",
            "Applications currently holding org.freedesktop.ScreenSaver inhibit leases.",
        )
        .indented(),
        badges,
    )
}

struct Timeout {
    key: &'static str,
    title: &'static str,
    action: &'static str,
    secs: u64,
    range: Range,
    apply: fn(&mut SettingsState, u64),
}

impl Timeout {
    fn row(self, state: &SettingsState) -> El {
        let desc = if self.secs == 0 {
            format!(
                "{} after inactivity (currently Disabled; 0 = Disabled).",
                self.action
            )
        } else {
            format!(
                "{} after {} of inactivity (0 = Disabled).",
                self.action,
                format_idle_stage_duration(self.secs)
            )
        };
        let slider = keyed_slider_control(
            state,
            &state.look,
            self.key.to_owned(),
            self.title.to_owned(),
            self.secs as f64,
            self.range,
            "s",
            move |s, v, _| (self.apply)(s, v.round().max(0.0) as u64),
        );
        option_row(
            &state.look,
            RowSpec::new(self.key, self.title, &desc),
            slider,
        )
    }
}

fn timeout_rows(
    state: &SettingsState,
    matches: &impl Fn(&str) -> bool,
    rows: &mut Vec<Option<El>>,
) {
    let idle = &state.shell_config.idle;
    if matches("power idle pipeline dim screen screensaver timeout seconds") {
        rows.push(Some(
            Timeout {
                key: "power-idle-dim-secs",
                title: "Dim screen",
                action: "Dim display brightness",
                secs: idle.screensaver_secs,
                range: Range::new(0.0, 3600.0, 15.0),
                apply: SettingsState::set_screensaver_timeout_secs,
            }
            .row(state),
        ));
    }
    if matches("power idle pipeline dpms display power off blank timeout seconds") {
        rows.push(Some(
            Timeout {
                key: "power-idle-dpms-secs",
                title: "Display power off (DPMS)",
                action: "Turn displays off via DPMS",
                secs: idle.dpms_secs,
                range: Range::new(0.0, 3600.0, 15.0),
                apply: SettingsState::set_dpms_timeout_secs,
            }
            .row(state),
        ));
    }
    if matches("power idle pipeline lock screen timeout seconds") {
        rows.push(Some(
            Timeout {
                key: "power-idle-lock-secs",
                title: "Lock screen",
                action: "Lock the session automatically",
                secs: idle.lock_secs,
                range: Range::new(0.0, 7200.0, 30.0),
                apply: SettingsState::set_lock_timeout_secs,
            }
            .row(state),
        ));
    }
    if matches("power idle pipeline auto suspend sleep timeout seconds") {
        suspend_rows(state, rows);
    }
}

fn suspend_rows(state: &SettingsState, rows: &mut Vec<Option<El>>) {
    let look = &state.look;
    let pl = &state.power_lock;
    let idle = &state.shell_config.idle;
    rows.push(Some(
        Timeout {
            key: "power-idle-suspend-secs",
            title: "Auto-suspend",
            action: "Suspend the system automatically",
            secs: idle.suspend_secs,
            range: Range::new(0.0, 14_400.0, 60.0),
            apply: SettingsState::set_suspend_timeout_secs,
        }
        .row(state),
    ));
    if pl.power.battery.is_present {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "power-idle-suspend-battery-only",
                "Auto-suspend only on battery",
                "Skip automatic idle suspend while connected to AC power.",
            )
            .indented()
            .disabled(idle.suspend_secs == 0),
            idle.suspend_on_battery_only,
            |s, on, _| s.set_suspend_on_battery_only(on),
        )));
    }
}

fn idle_progression_row(look: &KylverLook, idle: &IdleConfig) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let strip = progression_strip(look, idle);
    let mut container = col()
        .key("power-idle-progression-row")
        .w_full()
        .px(18.0)
        .py(12.0)
        .gap(8.0)
        .child(
            text("Idle progression")
                .key("power-idle-progression-label")
                .font(small_medium_font(look))
                .color(c.text_muted),
        )
        .child(strip);

    let warnings = idle_pipeline_ordering_warnings(idle);
    if !warnings.is_empty() {
        let warn_ink = readable_accent_ink(look, card_surface(look), c.warning.bg, c.warning.fg);
        container = container.child(
            row()
                .key("power-idle-order-warning")
                .w_full()
                .px(12.0)
                .py(8.0)
                .gap(8.0)
                .items_center()
                .radius(look.round(8.0))
                .fill(c.warning.bg)
                .border(1.0, c.warning.border)
                .child(look.icon_el(IconName::Warning, 14.0, warn_ink))
                .child(
                    text(warnings.join(" "))
                        .font(row_desc_font(look))
                        .color(warn_ink)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    }

    container
}

fn progression_strip(look: &KylverLook, idle: &IdleConfig) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let stages = [
        ("Dim", idle.screensaver_secs),
        ("Display Off", idle.dpms_secs),
        ("Lock", idle.lock_secs),
        ("Suspend", idle.suspend_secs),
    ];

    let active_fill = kit.alpha(c.bg_accent, 0.16);
    let active_border = kit.alpha(c.bg_accent, 0.45);
    let active_ink = readable_accent_ink(look, card_surface(look), active_fill, c.text_accent);

    let stage_pill = |idx: usize, stage_label: &str, secs: u64| {
        let enabled = secs > 0;
        let pill_text = if enabled {
            format!("{stage_label} {}", format_idle_stage_duration(secs))
        } else {
            format!("{stage_label} Off")
        };
        let mut pill = row()
            .key(format!("power-idle-stage-{idx}"))
            .px(8.0)
            .py(3.0)
            .items_center()
            .radius(look.round(999.0).min(10.0))
            .fill(if enabled {
                active_fill
            } else {
                look.fill.muted
            })
            .border(
                1.0,
                if enabled {
                    active_border
                } else {
                    control_border(look)
                },
            )
            .child(
                text(pill_text)
                    .font(small_medium_font(look))
                    .color(if enabled { active_ink } else { c.text_muted }),
            );
        if !enabled {
            pill = pill.layer_opacity(DISABLED_OPACITY);
        }
        pill
    };
    let mut strip = row()
        .key("power-idle-progression-strip")
        .gap(6.0)
        .items_center();

    for (idx, (stage_label, secs)) in stages.iter().enumerate() {
        if idx > 0 {
            strip = strip.child(
                text("\u{2192}")
                    .key(format!("power-idle-stage-arrow-{idx}"))
                    .font(small_medium_font(look))
                    .color(c.text_muted),
            );
        }
        strip = strip.child(stage_pill(idx, stage_label, *secs));
    }
    strip
}
