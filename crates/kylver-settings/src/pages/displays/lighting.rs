// SPDX-License-Identifier: MIT

use super::*;

const NIGHT_LIGHT_MIN_KELVIN: u32 = 2500;
const NIGHT_LIGHT_MAX_KELVIN: u32 = 6500;
/// Scheduling mode exposed by the Night Light segmented selector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NightLightSchedule {
    /// Always warm while Night Light is enabled (`"manual"`).
    Manual,
    /// Follow local sunset and sunrise transitions (`"auto-solar"`).
    AutoSolar,
    /// Fixed daily start and end schedule (`"schedule"`).
    Custom,
}

impl NightLightSchedule {
    /// Canonical protocol/config mode string accepted by `NightLightCommand::Set`.
    #[must_use]
    pub const fn as_mode_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::AutoSolar => "auto-solar",
            Self::Custom => "schedule",
        }
    }

    /// Parses a protocol/config Night Light mode string into a [`NightLightSchedule`].
    #[must_use]
    pub fn from_mode_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "manual" => Some(Self::Manual),
            "auto-solar" | "solar" => Some(Self::AutoSolar),
            "schedule" | "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    /// Human-readable label shown in the Night Light schedule segmented control.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Manual => "Manual",
            Self::AutoSolar => "Sunset\u{2013}Sunrise",
            Self::Custom => "Custom",
        }
    }
}

/// Toggles Night Light on or off while preserving a configured schedule/solar mode cleanly.
#[must_use]
pub fn toggle_night_light(current: &NightLightSettings, enabled: bool) -> NightLightSettings {
    let mut next = current.clone();
    next.enabled = enabled;
    if enabled {
        if NightLightSchedule::from_mode_str(&next.mode).is_none() {
            next.mode = NightLightSchedule::Manual.as_mode_str().to_owned();
        }
    } else if matches!(
        next.mode.trim().to_ascii_lowercase().as_str(),
        "" | "manual" | "off"
    ) {
        next.mode = "off".to_owned();
    }
    next
}

/// Approximates a blackbody color swatch in linear [`rune::Color`] space for a Kelvin color
/// temperature (`2500 K` warm amber → `4500 K` soft neutral → `6500 K` daylight white).
///
/// Red stays saturated (`1.0`) while green and blue increase monotonically across
/// `2500..=6500 K`, with all channels guaranteed finite in `[0.0, 1.0]`.
#[must_use]
pub fn kelvin_to_rune_color(kelvin: u32) -> Color {
    let k = f64::from(kelvin.clamp(1700, 6600));
    let t = k / 100.0;

    let r_srgb = 1.0_f32;
    let g_srgb = ((99.470_802_586_1 * t.ln() - 161.119_568_166_1) / 255.0).clamp(0.0, 1.0) as f32;
    let b_srgb = if t <= 19.0 {
        0.0_f32
    } else {
        ((138.517_731_223_1 * (t - 10.0).ln() - 305.044_792_730_7) / 255.0).clamp(0.0, 1.0) as f32
    };

    Color {
        r: rune::color::srgb_decode(r_srgb),
        g: rune::color::srgb_decode(g_srgb),
        b: rune::color::srgb_decode(b_srgb),
        a: 1.0,
    }
}

pub(super) fn brightness_section(
    state: &SettingsState,
    look: &KylverLook,
    selected: Option<&OutputSummary>,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    if !matches("displays display monitor brightness backlight ddc luminance internal external") {
        return None;
    }

    let mut rows = Vec::new();
    let backlight = &state.displays.backlight;

    if let Some(sel) = selected {
        rows.push(Some(selected_brightness(state, sel)));
        if sel.hdr_enabled {
            rows.push(Some(hdr_brightness_hint_row(look, sel)));
        }
        // Compact overview for other connected outputs that support brightness control.
        for other in &state.display_draft_outputs {
            if other.name == sel.name {
                continue;
            }
            if let Some(row) = other_brightness(state, other) {
                rows.push(Some(row));
            }
        }
    } else if backlight.available {
        rows.push(Some(internal_backlight_row(state, "Built-in", false)));
    }

    group_card(look, rows)
}

fn hdr_brightness_hint_row(look: &KylverLook, sel: &OutputSummary) -> El {
    let is_laptop_panel = sel.internal || sel.name.starts_with("eDP-");
    let (key, message) = if is_laptop_panel {
        (
            format!("displays-hdr-backlight-hint-{}", sel.name),
            "HDR active: /sys/class/backlight remains usable, though lowering backlight reduces physical peak HDR headroom. Use SDR White or Output dimmer below to adjust relative brightness.",
        )
    } else {
        (
            format!("displays-hdr-ddc-hint-{}", sel.name),
            "HDR active: external monitor firmware often locks DDC/CI brightness in HDR mode. Use the software Output dimmer (25–100%) in HDR Output & Calibration below.",
        )
    };
    row()
        .key(key)
        .w_full()
        .pl(28.0)
        .pr(18.0)
        .py(10.0)
        .gap(8.0)
        .items_center()
        .child(look.icon_el(IconName::Info, 14.0, look.kit.c.icon_accent))
        .child(
            text(message)
                .font(row_desc_font(look))
                .color(look.kit.c.text_muted)
                .wrap(),
        )
}

fn selected_brightness(state: &SettingsState, sel: &OutputSummary) -> El {
    let look = &state.look;
    if sel.internal {
        return internal_backlight_row(state, &sel.name, false);
    }
    if let Some(&pct) = state.displays.ddc_brightness.get(&sel.name) {
        return external_ddc_row(state, &sel.name, pct, false);
    }
    let unavail_key = format!("displays-ddc-unavailable-{}", sel.name);
    option_row(
        look,
        RowSpec::new(
            &unavail_key,
            "Display brightness",
            "External monitor brightness requires hardware DDC/CI support over DisplayPort or HDMI.",
        ),
        badge_pill(look, "DDC/CI unavailable on this display", BadgeTone::Muted),
    )
}

fn other_brightness(state: &SettingsState, other: &OutputSummary) -> Option<El> {
    if other.internal {
        return state
            .displays
            .backlight
            .available
            .then(|| internal_backlight_row(state, &other.name, true));
    }
    let pct = *state.displays.ddc_brightness.get(&other.name)?;
    Some(external_ddc_row(state, &other.name, pct, true))
}

fn internal_backlight_row(state: &SettingsState, connector: &str, indented: bool) -> El {
    let look = &state.look;
    let backlight = &state.displays.backlight;
    let available = backlight.available;
    let percent = backlight.percent;
    let device = backlight.device.as_deref();
    let row_key = format!("displays-backlight-{connector}");
    let title = format!("{connector} brightness (Built-in)");
    let desc = match (available, device) {
        (true, Some(dev)) => format!("Internal panel backlight via {dev} (1–100%)."),
        (true, None) => "Internal panel sysfs backlight brightness (1–100%).".to_owned(),
        (false, _) => "No kernel sysfs backlight interface detected for this panel.".to_owned(),
    };
    let control = if available {
        keyed_slider_control(
            state,
            look,
            row_key.clone(),
            format!("{connector} backlight brightness"),
            f64::from(percent.clamp(1, 100)),
            Range::new(1.0, 100.0, 1.0).page(10.0),
            "%",
            |s, val, _| {
                s.set_display_backlight((val.round() as u32).clamp(1, 100));
            },
        )
    } else {
        badge_pill(look, "Backlight unavailable", BadgeTone::Muted)
    };
    let mut spec = RowSpec::new(&row_key, &title, &desc);
    if indented {
        spec = spec.indented();
    }
    option_row(look, spec, control)
}

fn external_ddc_row(state: &SettingsState, connector: &str, percent: u32, indented: bool) -> El {
    let look = &state.look;
    let row_key = format!("displays-ddc-brightness-{connector}");
    let title = format!("{connector} brightness (DDC/CI)");
    let target_conn = connector.to_owned();
    let slider = keyed_slider_control(
        state,
        look,
        format!("displays-ddc-{connector}"),
        format!("{connector} DDC/CI brightness"),
        f64::from(percent.min(100)),
        Range::new(0.0, 100.0, 1.0).page(10.0),
        "%",
        move |s, val, _| {
            s.set_display_ddc_brightness(&target_conn, (val.round() as u32).min(100));
        },
    );
    let mut spec = RowSpec::new(
        &row_key,
        &title,
        "External monitor hardware luminance controlled via DDC/CI (0–100%).",
    );
    if indented {
        spec = spec.indented();
    }
    option_row(look, spec, slider)
}

pub(super) fn night_light_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();
    let nl = &state.displays.night_light;
    let schedule =
        NightLightSchedule::from_mode_str(&nl.mode).unwrap_or(NightLightSchedule::Manual);

    let has_hdr_night_light = nl.enabled
        && nl.active
        && state
            .displays
            .outputs
            .iter()
            .any(|o| o.enabled && o.hdr_active);

    if matches("night light color temperature warm amber ctm filter eye strain hdr linear") {
        append_status(look, nl, has_hdr_night_light, &mut rows);
    }
    if matches("night light schedule manual sunset sunrise solar custom auto") {
        rows.push(Some(schedule_row(look, nl, schedule)));
    }
    let custom = nl.enabled && schedule == NightLightSchedule::Custom;
    if custom && matches("night light schedule custom start end hour time") {
        rows.extend(custom_hours(look, nl));
    }
    if matches("night light color temperature kelvin warm amber daylight") {
        rows.push(Some(temperature_row(state)));
    }
    group_card(look, rows)
}

fn append_status(
    look: &KylverLook,
    nl: &NightLightSettings,
    has_hdr_night_light: bool,
    rows: &mut Vec<Option<El>>,
) {
    let mut status_badges = row().gap(8.0).items_center();
    if nl.enabled && nl.active {
        status_badges = status_badges.child(badge_pill(
            look,
            format!("Active \u{00B7} {} K", nl.effective_kelvin),
            BadgeTone::Accent,
        ));
    }
    if nl.hardware_ctm_active {
        status_badges = status_badges.child(badge_pill(look, "Hardware CTM", BadgeTone::Muted));
    }
    if has_hdr_night_light {
        status_badges = status_badges.child(
            badge_pill(look, "Linear HDR GPU", BadgeTone::Muted)
                .key("displays-night-light-linear-hdr-badge"),
        );
    }

    rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "displays-night-light-enabled",
                "Night Light",
                "Shift display colors warmer in the evening using hardware CRTC color-temperature matrices.",
            ),
            nl.enabled,
            |s, on, _| {
                let next = toggle_night_light(&s.displays.night_light, on);
                s.set_night_light(next);
            },
        )));

    if nl.enabled && has_pipeline_status(nl, has_hdr_night_light) {
        let mut status_row = row()
            .key("displays-night-light-status")
            .w_full()
            .pl(28.0)
            .pr(18.0)
            .py(10.0)
            .gap(8.0)
            .items_center()
            .child(look.icon_el(IconName::Moon, 14.0, look.kit.c.icon_accent))
            .child(
                text("Color pipeline status")
                    .font(row_desc_font(look))
                    .color(look.kit.c.text_muted)
                    .grow(1.0),
            )
            .child(status_badges);
        if !nl.yielded_outputs.is_empty() {
            status_row = status_row.child(badge_pill(
                look,
                format!("Yielded: {}", nl.yielded_outputs.join(", ")),
                BadgeTone::Muted,
            ));
        }
        rows.push(Some(status_row));
    }
}

fn has_pipeline_status(nl: &NightLightSettings, has_hdr_night_light: bool) -> bool {
    nl.active || nl.hardware_ctm_active || has_hdr_night_light || !nl.yielded_outputs.is_empty()
}

fn schedule_row(look: &KylverLook, nl: &NightLightSettings, schedule: NightLightSchedule) -> El {
    let disabled = !nl.enabled;
    let control = if disabled {
        let labels = [
            NightLightSchedule::Manual.label(),
            NightLightSchedule::AutoSolar.label(),
            NightLightSchedule::Custom.label(),
        ];
        let active_idx = match schedule {
            NightLightSchedule::Manual => Some(0),
            NightLightSchedule::AutoSolar => Some(1),
            NightLightSchedule::Custom => Some(2),
        };
        disabled_segmented_preview(look, &labels, active_idx)
    } else {
        segmented_toggles(
            look,
            "displays-night-light-schedule",
            [
                NightLightSchedule::Manual,
                NightLightSchedule::AutoSolar,
                NightLightSchedule::Custom,
            ]
            .into_iter()
            .map(|mode| {
                (
                    mode.label(),
                    schedule == mode,
                    Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                        let mut next = s.displays.night_light.clone();
                        next.enabled = true;
                        next.mode = mode.as_mode_str().to_owned();
                        s.set_night_light(next);
                    }) as PickHandler,
                )
            })
            .collect(),
        )
    };

    option_row(
        look,
        RowSpec::new(
            "displays-night-light-schedule",
            "Schedule",
            "Apply warmth manually, automatically from sunset to sunrise, or on custom hours.",
        )
        .indented()
        .disabled(disabled),
        control,
    )
}

fn custom_hours(look: &KylverLook, nl: &NightLightSettings) -> Vec<Option<El>> {
    let mut rows = Vec::new();
    let start_hour = (nl.start_minute / 60).min(23);
    let start_stepper = keyed_number_stepper(
        look,
        "displays-night-light-start-hour".to_owned(),
        "Night Light start hour".to_owned(),
        f64::from(start_hour),
        Range::new(0.0, 23.0, 1.0).page(4.0),
        ":00",
        false,
        |s, hour, _| {
            let mut next = s.displays.night_light.clone();
            let h = (hour.round().clamp(0.0, 23.0) as u16) % 24;
            next.start_minute = h * 60;
            s.set_night_light(next);
        },
    );
    rows.push(Some(option_row(
        look,
        RowSpec::new(
            "displays-night-light-start",
            "Start hour",
            "Local 24-hour time when Night Light begins warming the display.",
        )
        .indented(),
        start_stepper,
    )));

    let end_hour = (nl.end_minute / 60).min(23);
    let end_stepper = keyed_number_stepper(
        look,
        "displays-night-light-end-hour".to_owned(),
        "Night Light end hour".to_owned(),
        f64::from(end_hour),
        Range::new(0.0, 23.0, 1.0).page(4.0),
        ":00",
        false,
        |s, hour, _| {
            let mut next = s.displays.night_light.clone();
            let h = (hour.round().clamp(0.0, 23.0) as u16) % 24;
            next.end_minute = h * 60;
            s.set_night_light(next);
        },
    );
    rows.push(Some(option_row(
        look,
        RowSpec::new(
            "displays-night-light-end",
            "End hour",
            "Local 24-hour time when Night Light returns to daylight white.",
        )
        .indented(),
        end_stepper,
    )));
    rows
}

fn temperature_row(state: &SettingsState) -> El {
    let look = &state.look;
    let nl = &state.displays.night_light;
    let disabled = !nl.enabled;
    let clamped_k = nl
        .target_night_kelvin
        .clamp(NIGHT_LIGHT_MIN_KELVIN, NIGHT_LIGHT_MAX_KELVIN);
    let temp_range = Range::new(
        f64::from(NIGHT_LIGHT_MIN_KELVIN),
        f64::from(NIGHT_LIGHT_MAX_KELVIN),
        100.0,
    )
    .page(500.0);

    let swatch_color = kelvin_to_rune_color(clamped_k);
    let mut swatch = el()
        .key("displays-night-light-kelvin-swatch")
        .size(28.0, 22.0)
        .radius(look.round(6.0))
        .fill(swatch_color)
        .border(1.0, control_border(look))
        .a11y_hidden();
    if disabled {
        swatch = swatch.layer_opacity(DISABLED_OPACITY);
    }

    let slider = if disabled {
        disabled_slider_preview(look, f64::from(clamped_k), temp_range, " K")
    } else {
        keyed_slider_control(
            state,
            look,
            "displays-night-light-kelvin".to_owned(),
            "Night Light color temperature".to_owned(),
            f64::from(clamped_k),
            temp_range,
            " K",
            |s, val, _| {
                let mut next = s.displays.night_light.clone();
                next.target_night_kelvin =
                    (val.round() as u32).clamp(NIGHT_LIGHT_MIN_KELVIN, NIGHT_LIGHT_MAX_KELVIN);
                s.set_night_light(next);
            },
        )
    };

    let control = row().gap(10.0).items_center().child(swatch).child(slider);

    option_row(
        look,
        RowSpec::new(
            "displays-night-light-kelvin",
            "Color temperature",
            "Target warmth from 2500 K (warm amber) to 6500 K (daylight white; 4000 K balanced).",
        )
        .indented()
        .disabled(disabled),
        control,
    )
}
