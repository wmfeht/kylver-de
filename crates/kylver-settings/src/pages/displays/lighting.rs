// SPDX-License-Identifier: MIT

use super::*;
use crate::search::SearchMeta;

const NIGHT_LIGHT_MIN_KELVIN: u32 = 2500;
const NIGHT_LIGHT_MAX_KELVIN: u32 = 6500;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NightLightSchedule {
    Manual,
    AutoSolar,
    Custom,
}

impl NightLightSchedule {
    #[must_use]
    pub const fn as_mode_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::AutoSolar => "auto-solar",
            Self::Custom => "schedule",
        }
    }

    #[must_use]
    pub fn from_mode_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "manual" => Some(Self::Manual),
            "auto-solar" | "solar" => Some(Self::AutoSolar),
            "schedule" | "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Manual => "Manual",
            Self::AutoSolar => "Sunset\u{2013}Sunrise",
            Self::Custom => "Custom",
        }
    }
}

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

const BACKLIGHT_META: SearchMeta = SearchMeta::new(
    "displays-backlight",
    "brightness (Built-in)",
    "Internal panel sysfs backlight brightness (1–100%).",
    "displays display monitor brightness backlight internal luminance",
);
const DDC_META: SearchMeta = SearchMeta::new(
    "displays-ddc-brightness",
    "brightness (DDC/CI)",
    "External monitor hardware luminance controlled via DDC/CI (0–100%).",
    "displays display monitor brightness ddc luminance external",
);
const DDC_UNAVAILABLE_META: SearchMeta = SearchMeta::new(
    "displays-ddc-unavailable",
    "Display brightness",
    "External monitor brightness requires DDC/CI support. Enable DDC/CI in the monitor OSD menu and verify i2c-dev permissions.",
    "displays display monitor brightness ddc luminance external unavailable",
);
const NIGHT_LIGHT_META: SearchMeta = SearchMeta::new(
    "displays-night-light-enabled",
    "Night Light",
    "Shift display colors warmer in the evening using hardware CRTC color-temperature matrices.",
    "night light color temperature warm amber ctm filter eye strain linear gpu color pipeline status",
);
const SCHEDULE_META: SearchMeta = SearchMeta::new(
    "displays-night-light-schedule",
    "Schedule",
    "Apply warmth manually, automatically from sunset to sunrise, or on custom hours.",
    "night light schedule manual sunset sunrise solar custom auto",
);
const START_HOUR_META: SearchMeta = SearchMeta::new(
    "displays-night-light-start",
    "Start hour",
    "Local 24-hour time when Night Light begins warming the display.",
    "night light schedule custom start hour time",
);
const END_HOUR_META: SearchMeta = SearchMeta::new(
    "displays-night-light-end",
    "End hour",
    "Local 24-hour time when Night Light returns to daylight white.",
    "night light schedule custom end hour time",
);
const TEMPERATURE_META: SearchMeta = SearchMeta::new(
    "displays-night-light-kelvin",
    "Color temperature",
    "Target warmth from 2500 K (warm amber) to 6500 K (daylight white; 4000 K balanced).",
    "night light color temperature kelvin warm amber daylight",
);

fn backlight_description(available: bool, device: Option<&str>) -> std::borrow::Cow<'static, str> {
    match (available, device) {
        (true, Some(dev)) => {
            std::borrow::Cow::Owned(format!("Internal panel backlight via {dev} (1–100%)."))
        }
        (true, None) => std::borrow::Cow::Borrowed(BACKLIGHT_META.description),
        (false, _) => std::borrow::Cow::Borrowed(
            "No kernel sysfs backlight interface detected. Verify GPU backlight drivers or use display hardware controls.",
        ),
    }
}

fn backlight_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    let backlight = &state.displays.backlight;
    let dev = if backlight.available {
        backlight.device.as_deref().unwrap_or("")
    } else {
        ""
    };
    let status = if backlight.available {
        ""
    } else {
        "Backlight unavailable"
    };
    let desc = backlight_description(backlight.available, backlight.device.as_deref());
    BACKLIGHT_META.matches_with(query, &[dev, status, desc.as_ref()])
}

pub(super) fn selected_brightness_matches(
    state: &SettingsState,
    sel: &OutputSummary,
    query: &SearchQuery,
) -> bool {
    if sel.internal {
        return backlight_matches(state, query);
    }
    let meta = if state.displays.ddc_brightness.contains_key(&sel.name) {
        DDC_META
    } else {
        DDC_UNAVAILABLE_META
    };
    meta.matches(query)
}

fn backlight_hit(
    state: &SettingsState,
    sel: &OutputSummary,
    query: &SearchQuery,
) -> Option<crate::search_results::SearchResult> {
    use crate::search_results::{HitSpec, SearchResult};
    use crate::state::SettingsPage;

    if !backlight_matches(state, query) {
        return None;
    }
    let display_label =
        crate::display_identity::format_display_label(&state.display_draft_outputs, &sel.name);
    let bl = &state.displays.backlight;
    let value = if bl.available {
        format!("{}%", bl.percent)
    } else {
        "Unavailable".to_owned()
    };
    let focus_key = if bl.available {
        format!("displays-backlight-{}-slider", sel.name)
    } else {
        String::new()
    };
    let mut item = SearchResult::from_spec(HitSpec {
        id: format!("displays-backlight-{}", sel.name),
        page: SettingsPage::Displays,
        destination: format!("Displays \u{00B7} {display_label}").into(),
        title: format!("{display_label} brightness (Built-in)"),
        current_value: value,
        scroll_key: format!("settings-row-displays-backlight-{}", sel.name),
        focus_key,
    })
    .with_connector(sel.name.clone());
    if !bl.available {
        item = item.with_unavailable(
            "No kernel sysfs backlight detected. Check GPU backlight drivers or use monitor controls.",
        );
    }
    Some(item)
}

fn ddc_hit(
    state: &SettingsState,
    sel: &OutputSummary,
    query: &SearchQuery,
) -> Option<crate::search_results::SearchResult> {
    use crate::search_results::{HitSpec, SearchResult};
    use crate::state::SettingsPage;

    if !selected_brightness_matches(state, sel, query) {
        return None;
    }
    let display_label =
        crate::display_identity::format_display_label(&state.display_draft_outputs, &sel.name);
    let ddc = state.displays.ddc_brightness.get(&sel.name).copied();
    let scroll_key = if ddc.is_some() {
        format!("settings-row-displays-ddc-brightness-{}", sel.name)
    } else {
        format!("settings-row-displays-ddc-unavailable-{}", sel.name)
    };
    let focus_key = if ddc.is_some() {
        format!("displays-ddc-{}-slider", sel.name)
    } else {
        String::new()
    };
    let mut item = SearchResult::from_spec(HitSpec {
        id: format!("displays-ddc-{}", sel.name),
        page: SettingsPage::Displays,
        destination: format!("Displays \u{00B7} {display_label}").into(),
        title: format!("{display_label} brightness (DDC/CI)"),
        current_value: ddc.map_or_else(|| "Unavailable".to_owned(), |p| format!("{p}%")),
        scroll_key,
        focus_key,
    })
    .with_connector(sel.name.clone());
    if ddc.is_none() {
        item = item.with_unavailable(
            "Enable DDC/CI in the monitor OSD menu and verify i2c-dev permissions.",
        );
    }
    Some(item)
}

fn night_light_hit(
    meta: SearchMeta,
    value: String,
    focus: &str,
) -> crate::search_results::SearchResult {
    crate::search_results::SearchResult::from_spec(crate::search_results::HitSpec {
        id: meta.id.to_owned(),
        page: crate::state::SettingsPage::Displays,
        destination: "Displays \u{00B7} Night Light".into(),
        title: meta.label.to_owned(),
        current_value: value,
        scroll_key: format!("settings-row-{}", meta.id),
        focus_key: focus.to_owned(),
    })
}

const NIGHT_LIGHT_CHILD_PREFIXES: &[&str] = &[
    "displays-night-light-schedule",
    "displays-night-light-start-hour",
    "displays-night-light-end-hour",
    "displays-night-light-kelvin",
];
const CUSTOM_HOUR_PREFIXES: &[&str] = &[
    "displays-night-light-start-hour",
    "displays-night-light-end-hour",
];

fn night_light_schedule_focus_key(schedule: NightLightSchedule) -> &'static str {
    match schedule {
        NightLightSchedule::Manual => "displays-night-light-schedule-0",
        NightLightSchedule::AutoSolar => "displays-night-light-schedule-1",
        NightLightSchedule::Custom => "displays-night-light-schedule-2",
    }
}

fn night_light_parent_dep(
    enabled: bool,
    reason: &'static str,
) -> crate::search_results::ParentDependency {
    crate::search_results::ParentDependency {
        label: "Night Light",
        satisfied: enabled,
        state_label: crate::search_results::on_off(enabled).into(),
        reason: reason.into(),
        scroll_key: "settings-row-displays-night-light-enabled".to_owned(),
        focus_key: "settings-switch-displays-night-light-enabled".to_owned(),
    }
}

fn custom_hour_parent_dep(
    enabled: bool,
    schedule: NightLightSchedule,
    reason: &'static str,
) -> crate::search_results::ParentDependency {
    if !enabled {
        return night_light_parent_dep(false, "Turn on Night Light to configure custom hours.");
    }
    crate::search_results::ParentDependency {
        label: "Schedule",
        satisfied: schedule == NightLightSchedule::Custom,
        state_label: schedule.label().into(),
        reason: reason.into(),
        scroll_key: "settings-row-displays-night-light-schedule".to_owned(),
        focus_key: night_light_schedule_focus_key(schedule).to_owned(),
    }
}

fn push_night_light_hour_hits(
    nl: &NightLightSettings,
    schedule: NightLightSchedule,
    query: &SearchQuery,
    hits: &mut Vec<crate::search_results::SearchResult>,
) {
    let hours = [
        (
            START_HOUR_META,
            nl.start_minute,
            "displays-night-light-start-hour-inc",
            "Choose Custom schedule to edit the start hour.",
        ),
        (
            END_HOUR_META,
            nl.end_minute,
            "displays-night-light-end-hour-inc",
            "Choose Custom schedule to edit the end hour.",
        ),
    ];
    for (meta, minute, focus, reason) in hours {
        if meta.matches(query) {
            hits.push(
                night_light_hit(meta, format!("{:02}:00", (minute / 60).min(23)), focus)
                    .with_parent(custom_hour_parent_dep(nl.enabled, schedule, reason)),
            );
        }
    }
}

fn night_light_search_hits(
    state: &SettingsState,
    query: &SearchQuery,
) -> Vec<crate::search_results::SearchResult> {
    let nl = &state.displays.night_light;
    let schedule =
        NightLightSchedule::from_mode_str(&nl.mode).unwrap_or(NightLightSchedule::Manual);
    let mut hits = Vec::new();
    if NIGHT_LIGHT_META.matches(query) {
        hits.push(night_light_hit(
            NIGHT_LIGHT_META,
            crate::search_results::on_off(nl.enabled).to_owned(),
            "settings-switch-displays-night-light-enabled",
        ));
    }
    if SCHEDULE_META.matches(query) {
        let focus = if nl.enabled {
            night_light_schedule_focus_key(schedule)
        } else {
            ""
        };
        hits.push(
            night_light_hit(SCHEDULE_META, nl.mode.clone(), focus).with_parent(
                night_light_parent_dep(nl.enabled, "Turn on Night Light to change the schedule."),
            ),
        );
    }
    push_night_light_hour_hits(nl, schedule, query, &mut hits);
    if TEMPERATURE_META.matches(query) {
        hits.push(
            night_light_hit(
                TEMPERATURE_META,
                format!("{} K", nl.target_night_kelvin),
                "displays-night-light-kelvin-slider",
            )
            .with_parent(night_light_parent_dep(
                nl.enabled,
                "Turn on Night Light to adjust color temperature.",
            )),
        );
    }
    hits
}

pub(super) fn search_hits(
    state: &SettingsState,
    selected: Option<&OutputSummary>,
    query: &SearchQuery,
) -> Vec<crate::search_results::SearchResult> {
    let mut hits = Vec::new();
    if let Some(sel) = selected {
        let hit = if sel.internal {
            backlight_hit(state, sel, query)
        } else {
            ddc_hit(state, sel, query)
        };
        hits.extend(hit);
    }
    hits.extend(night_light_search_hits(state, query));
    hits
}

pub(super) fn brightness_matches_query(
    state: &SettingsState,
    selected: Option<&OutputSummary>,
    query: &SearchQuery,
) -> bool {
    let Some(sel) = selected else {
        return state.displays.backlight.available && backlight_matches(state, query);
    };
    if selected_brightness_matches(state, sel, query) {
        return true;
    }
    if super::hdr::is_hdr_controls_visible(sel)
        && query.matches_text(hdr_brightness_hint_message(sel))
    {
        return true;
    }
    state
        .display_draft_outputs
        .iter()
        .filter(|other| other.name != sel.name)
        .any(|other| other_brightness_matches(state, other, query))
}

fn other_brightness_matches(
    state: &SettingsState,
    other: &OutputSummary,
    query: &SearchQuery,
) -> bool {
    if other.internal {
        state.displays.backlight.available && backlight_matches(state, query)
    } else {
        (state.displays.ddc_brightness.contains_key(&other.name) && DDC_META.matches(query))
            || (state.is_shell_disabled()
                && (DDC_META.matches(query) || DDC_UNAVAILABLE_META.matches(query)))
    }
}

pub(super) fn night_light_matches_query(_state: &SettingsState, query: &SearchQuery) -> bool {
    NIGHT_LIGHT_META.matches(query)
        || SCHEDULE_META.matches(query)
        || TEMPERATURE_META.matches(query)
        || START_HOUR_META.matches(query)
        || END_HOUR_META.matches(query)
}

pub(super) fn selected_brightness_matches_any(
    state: &SettingsState,
    sel: &OutputSummary,
    query: &SearchQuery,
) -> bool {
    selected_brightness_matches(state, sel, query)
        || (super::hdr::is_hdr_controls_visible(sel)
            && query.matches_text(hdr_brightness_hint_message(sel)))
}

pub(super) fn selected_brightness_rows(
    ctx: &SectionContext<'_>,
    sel: &OutputSummary,
) -> Vec<Option<El>> {
    let state = ctx.state;
    let look = &state.look;
    if !ctx.output_hit && !selected_brightness_matches_any(state, sel, ctx.query) {
        return Vec::new();
    }
    let mut rows = Vec::new();
    if !sel.internal
        && let Some(msg) = state.shell_disabled_message()
    {
        rows.push(Some(crate::controls::shell_disabled_notice_row(
            look,
            "displays-selected-brightness-shell-disabled",
            msg,
        )));
    }
    rows.push(Some(selected_brightness(state, sel)));
    if super::hdr::is_hdr_controls_visible(sel) {
        rows.push(Some(hdr_brightness_hint_row(look, sel)));
    }
    rows
}

fn should_show_other_brightness(ctx: &SectionContext<'_>, other: &OutputSummary) -> bool {
    other_brightness_matches(ctx.state, other, ctx.query)
}

fn append_other_brightness_rows(
    ctx: &SectionContext<'_>,
    sel: &OutputSummary,
    rows: &mut Vec<Option<El>>,
) {
    let state = ctx.state;
    for other in &state.display_draft_outputs {
        if other.name == sel.name || !should_show_other_brightness(ctx, other) {
            continue;
        }
        rows.extend(other_brightness(state, other).map(Some));
    }
}

fn should_show_standalone_backlight(ctx: &SectionContext<'_>) -> bool {
    ctx.state.displays.backlight.available
        && (ctx.output_hit || backlight_matches(ctx.state, ctx.query))
}

fn has_other_external_display(ctx: &SectionContext<'_>, sel: &OutputSummary) -> bool {
    (ctx.query.is_empty() || DDC_META.matches(ctx.query) || DDC_UNAVAILABLE_META.matches(ctx.query))
        && ctx
            .state
            .display_draft_outputs
            .iter()
            .any(|other| other.name != sel.name && !other.internal)
}

pub(super) fn brightness_section(ctx: &SectionContext<'_>) -> Option<El> {
    let state = ctx.state;
    let look = &state.look;
    let mut rows = Vec::new();
    if let Some(sel) = ctx.selected {
        if let Some(msg) = state.shell_disabled_message()
            && has_other_external_display(ctx, sel)
        {
            rows.push(Some(crate::controls::shell_disabled_notice_row(
                look,
                "displays-brightness-shell-disabled",
                msg,
            )));
        }
        append_other_brightness_rows(ctx, sel, &mut rows);
    } else if should_show_standalone_backlight(ctx) {
        rows.push(Some(internal_backlight_row(state, "Built-in", false)));
    }
    group_card(look, rows)
}

fn hdr_brightness_hint_message(sel: &OutputSummary) -> &'static str {
    let is_laptop_panel = sel.internal || sel.name.starts_with("eDP-");
    if is_laptop_panel {
        "HDR active: /sys/class/backlight remains usable, though lowering backlight reduces physical peak HDR headroom. Use SDR content brightness below to adjust relative brightness."
    } else {
        "HDR active: external monitor firmware often locks DDC/CI brightness in HDR mode. Use SDR content brightness below to adjust relative brightness."
    }
}

fn hdr_brightness_hint_row(look: &KylverLook, sel: &OutputSummary) -> El {
    let is_laptop_panel = sel.internal || sel.name.starts_with("eDP-");
    let key = if is_laptop_panel {
        format!("displays-hdr-backlight-hint-{}", sel.name)
    } else {
        format!("displays-hdr-ddc-hint-{}", sel.name)
    };
    let message = hdr_brightness_hint_message(sel);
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
    let (badge_label, desc) = if state.is_shell_disabled() {
        (
            "Shell disabled",
            "External monitor brightness (DDC/CI) requires Kylver Shell live controls.",
        )
    } else {
        (
            "DDC/CI unavailable on this display",
            DDC_UNAVAILABLE_META.description,
        )
    };
    let unavail_key = format!("displays-ddc-unavailable-{}", sel.name);
    option_row(
        look,
        RowSpec {
            key: &unavail_key,
            description: desc,
            ..DDC_UNAVAILABLE_META.row_spec()
        },
        badge_pill(look, badge_label, BadgeTone::Muted),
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
    let title = if connector == "Built-in" {
        "Built-in brightness".to_owned()
    } else {
        format!(
            "{} brightness (Built-in)",
            crate::display_identity::format_display_label(&state.display_draft_outputs, connector)
        )
    };
    let desc = backlight_description(available, device);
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
    let title = format!(
        "{} brightness (DDC/CI)",
        crate::display_identity::format_display_label(&state.display_draft_outputs, connector)
    );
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
    let mut spec = RowSpec {
        key: &row_key,
        title: &title,
        ..DDC_META.row_spec()
    };
    if indented {
        spec = spec.indented();
    }
    option_row(look, spec, slider)
}

fn should_show_night_light_parent(query: &SearchQuery) -> bool {
    [
        NIGHT_LIGHT_META,
        SCHEDULE_META,
        START_HOUR_META,
        END_HOUR_META,
        TEMPERATURE_META,
    ]
    .iter()
    .any(|meta| meta.matches(query))
}

pub(super) fn night_light_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let mut rows = Vec::new();
    let nl = &state.displays.night_light;
    let has_hdr_night_light = nl.enabled && nl.active && has_active_hdr_output(state);

    if should_show_night_light_parent(query) {
        append_status(look, nl, has_hdr_night_light, &mut rows);
    }
    if nl.enabled {
        append_enabled_night_light_rows(state, query, &mut rows);
    }
    group_card(look, rows)
}

fn append_enabled_night_light_rows(
    state: &SettingsState,
    query: &SearchQuery,
    rows: &mut Vec<Option<El>>,
) {
    let look = &state.look;
    let nl = &state.displays.night_light;
    let schedule =
        NightLightSchedule::from_mode_str(&nl.mode).unwrap_or(NightLightSchedule::Manual);
    let show_schedule = SCHEDULE_META.matches(query)
        || START_HOUR_META.matches(query)
        || END_HOUR_META.matches(query);
    if show_schedule {
        rows.push(Some(schedule_row(look, nl, schedule)));
    }
    if schedule == NightLightSchedule::Custom {
        push_custom_hours(state, nl, query, rows);
    }
    if TEMPERATURE_META.matches(query) {
        rows.push(Some(temperature_row(state)));
    }
}

fn has_active_hdr_output(state: &SettingsState) -> bool {
    state
        .displays
        .outputs
        .iter()
        .any(|o| o.enabled && o.hdr_active)
}

fn push_custom_hours(
    state: &SettingsState,
    nl: &NightLightSettings,
    query: &SearchQuery,
    rows: &mut Vec<Option<El>>,
) {
    let look = &state.look;
    if START_HOUR_META.matches(query) {
        rows.push(Some(start_hour_row(state, look, nl)));
    }
    if END_HOUR_META.matches(query) {
        rows.push(Some(end_hour_row(state, look, nl)));
    }
}

fn night_light_status_badges(
    look: &KylverLook,
    nl: &NightLightSettings,
    has_hdr_night_light: bool,
) -> El {
    let mut status_badges = row().gap(8.0).items_center();
    if nl.active {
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
    status_badges
}

fn append_status(
    look: &KylverLook,
    nl: &NightLightSettings,
    has_hdr_night_light: bool,
    rows: &mut Vec<Option<El>>,
) {
    rows.push(Some(switch_row(
        look,
        NIGHT_LIGHT_META.row_spec(),
        nl.enabled,
        |s, on, tx| {
            let next = toggle_night_light(&s.displays.night_light, on);
            s.set_night_light(next);
            if !on {
                let _ = crate::controls::focus_parent_if_collapsed(
                    tx,
                    "settings-switch-displays-night-light-enabled",
                    NIGHT_LIGHT_CHILD_PREFIXES,
                );
            }
        },
    )));

    if !nl.enabled || !has_pipeline_status(nl, has_hdr_night_light) {
        return;
    }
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
        .child(night_light_status_badges(look, nl, has_hdr_night_light));
    if !nl.yielded_outputs.is_empty() {
        status_row = status_row.child(badge_pill(
            look,
            format!("Yielded: {}", nl.yielded_outputs.join(", ")),
            BadgeTone::Muted,
        ));
    }
    rows.push(Some(status_row));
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
                    Rc::new(move |s: &mut SettingsState, tx: &mut Tx| {
                        let mut next = s.displays.night_light.clone();
                        next.enabled = true;
                        next.mode = mode.as_mode_str().to_owned();
                        s.set_night_light(next);
                        if mode != NightLightSchedule::Custom {
                            let _ = crate::controls::focus_parent_if_collapsed(
                                tx,
                                night_light_schedule_focus_key(mode),
                                CUSTOM_HOUR_PREFIXES,
                            );
                        }
                    }) as PickHandler,
                )
            })
            .collect(),
        )
    };

    let mut spec = SCHEDULE_META.row_spec().indented().disabled(disabled);
    if disabled {
        spec.description = "Requires Night Light to be turned on.";
    }
    option_row(look, spec, control)
}

fn start_hour_row(state: &SettingsState, look: &KylverLook, nl: &NightLightSettings) -> El {
    let start_hour = (nl.start_minute / 60).min(23);
    let start_stepper = keyed_number_stepper(
        state,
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
    option_row(look, START_HOUR_META.row_spec().indented(), start_stepper)
}

fn end_hour_row(state: &SettingsState, look: &KylverLook, nl: &NightLightSettings) -> El {
    let end_hour = (nl.end_minute / 60).min(23);
    let end_stepper = keyed_number_stepper(
        state,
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
    option_row(look, END_HOUR_META.row_spec().indented(), end_stepper)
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

    let mut spec = TEMPERATURE_META.row_spec().indented().disabled(disabled);
    if disabled {
        spec.description = "Requires Night Light to be turned on.";
    }
    option_row(look, spec, control)
}
