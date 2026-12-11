//! Page 7: System & Integrations — idle & power timeouts, stay-awake inhibition, preferred text
//! editor with live auto-detection badge, compositor IPC socket status, and XDG Desktop Portal
//! color-scheme sync.
//!
//! Display and monitor arrangement settings are intentionally excluded from this page and remain
//! exclusively in the `kylver.monitor` bar popup.

use kylver_kit::{IconName, KylverLook};
use rune::{El, col, el, row, text};

use crate::controls::{
    BadgeTone, Range, RowSpec, badge_pill, control_border, group_card, icon_button,
    keyed_apply_text_field, keyed_number_stepper, middle_truncate, mono_font, option_row,
    section_heading, switch_row,
};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the System & Integrations page.
pub const SEARCH_KEYWORDS: &str = "system integrations idle power stay awake inhibit screensaver dim lock timeout seconds editor visual xdg-open compositor ipc socket connected offline portal xdg desktop dark light accent";

/// Returns `true` if `needle` (already lowercased) matches any setting or live diagnostic on this
/// page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    needle.is_empty()
        || SEARCH_KEYWORDS.contains(needle)
        || state
            .diagnostics
            .detected_editor
            .to_ascii_lowercase()
            .contains(needle)
        || state
            .diagnostics
            .socket_path
            .to_ascii_lowercase()
            .contains(needle)
        || state
            .diagnostics
            .portal_accent_hex
            .to_ascii_lowercase()
            .contains(needle)
}

/// Builds all visible System & Integrations page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    let mut out = Vec::new();
    let mut first = true;

    if let Some(card) = idle_power_section(state, look, &matches) {
        out.push(section_heading(look, "IDLE & POWER", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = editor_integrations_section(state, look, &needle, &matches) {
        out.push(section_heading(look, "EDITOR & INTEGRATIONS", first));
        out.push(card);
    }

    out
}

fn idle_power_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();
    let idle = &state.shell_config.idle;

    if matches("system integrations idle power stay awake inhibit screensaver sleep caffeine") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "system-stay-awake",
                "Stay awake",
                "Inhibit idle dimming, screensaver activation, and automatic screen locking.",
            ),
            state.diagnostics.stay_awake,
            |s, on, _| s.set_stay_awake(on),
        )));
    }

    if matches("idle power screensaver dim timeout seconds disabled") {
        let stepper = keyed_number_stepper(
            look,
            "system-screensaver-timeout".to_owned(),
            "Screensaver / dim timeout".to_owned(),
            idle.screensaver_secs as f64,
            Range::new(0.0, 3600.0, 15.0),
            "s",
            false,
            |s, val, _| s.set_screensaver_timeout_secs(val.round().max(0.0) as u64),
        );
        let desc = if idle.screensaver_secs == 0 {
            "Seconds of inactivity before dimming or starting the screensaver (0 = Disabled; currently disabled)."
        } else {
            "Seconds of inactivity before dimming or starting the screensaver (0 = Disabled)."
        };
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "system-screensaver-timeout",
                "Screensaver / dim timeout",
                desc,
            ),
            stepper,
        )));
    }

    if matches("idle power screen lock timeout seconds disabled") {
        let stepper = keyed_number_stepper(
            look,
            "system-lock-timeout".to_owned(),
            "Screen lock timeout".to_owned(),
            idle.lock_secs as f64,
            Range::new(0.0, 7200.0, 30.0),
            "s",
            false,
            |s, val, _| s.set_lock_timeout_secs(val.round().max(0.0) as u64),
        );
        let desc = if idle.lock_secs == 0 {
            "Seconds of inactivity before locking the session automatically (0 = Disabled; currently disabled)."
        } else {
            "Seconds of inactivity before locking the session automatically (0 = Disabled)."
        };
        rows.push(Some(option_row(
            look,
            RowSpec::new("system-lock-timeout", "Screen lock timeout", desc),
            stepper,
        )));
    }

    group_card(look, rows)
}

fn editor_integrations_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();
    let diag = &state.diagnostics;
    let c = &look.kit.c;

    let editor_matches =
        matches("system integrations preferred text editor visual xdg-open code nvim zed detected")
            || (!needle.is_empty() && diag.detected_editor.to_ascii_lowercase().contains(needle));

    if editor_matches {
        let current = state.shell_config.general.editor.as_deref().unwrap_or("");
        let has_override = !current.is_empty();

        let field = keyed_apply_text_field(
            state,
            look,
            "system-preferred-editor".to_owned(),
            "Preferred text editor".to_owned(),
            "Auto ($VISUAL / $EDITOR / xdg-open)".to_owned(),
            current,
            230.0,
            |s, value, _| {
                let next = if value.trim().is_empty() {
                    None
                } else {
                    Some(value)
                };
                s.set_preferred_editor(next);
            },
        );

        let mut input_row = row().gap(8.0).items_center().child(field);
        if has_override {
            input_row = input_row.child(icon_button(
                look,
                "system-preferred-editor-clear".to_owned(),
                "Clear preferred editor override",
                IconName::Close,
                false,
                |s, _| s.set_preferred_editor(None),
            ));
        }

        let controls = col()
            .gap(6.0)
            .items_end()
            .child(input_row)
            .child(badge_pill(
                look,
                format!("Detected: {}", diag.detected_editor),
                BadgeTone::Muted,
            ));

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "system-preferred-editor",
                "Preferred text editor",
                "Command used when opening .toml or .luau files from Settings. Leave blank for automatic detection.",
            )
            .overridden(has_override),
            controls,
        )));
    }

    let ipc_matches = matches("compositor ipc socket path connected offline kylver")
        || (!needle.is_empty() && diag.socket_path.to_ascii_lowercase().contains(needle));

    if ipc_matches {
        let (status_label, status_tone) = if diag.compositor_connected {
            ("Connected", BadgeTone::Accent)
        } else {
            ("Offline", BadgeTone::Danger)
        };
        let truncated = middle_truncate(&diag.socket_path, 38);
        let controls = row()
            .gap(10.0)
            .items_center()
            .child(
                text(truncated)
                    .key("system-ipc-socket-path")
                    .font(mono_font(look))
                    .color(c.text_muted),
            )
            .child(badge_pill(look, status_label, status_tone));

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "system-compositor-ipc",
                "Compositor IPC socket",
                "Live control socket used for theme, layout, decoration, workflow, and shell synchronization.",
            ),
            controls,
        )));
    }

    let portal_matches = matches("xdg desktop portal sync polarity dark light accent color scheme")
        || (!needle.is_empty() && diag.portal_accent_hex.to_ascii_lowercase().contains(needle));

    if portal_matches {
        let polarity = if diag.portal_is_light {
            "Light"
        } else {
            "Dark"
        };
        let swatch = el()
            .key("system-portal-accent-swatch")
            .size(14.0, 14.0)
            .radius(look.round(999.0).min(7.0))
            .fill(c.bg_accent)
            .border(1.0, control_border(look))
            .a11y_hidden();

        let controls = row()
            .gap(8.0)
            .items_center()
            .child(badge_pill(look, polarity, BadgeTone::Muted))
            .child(swatch)
            .child(
                text(diag.portal_accent_hex.clone())
                    .key("system-portal-accent-hex")
                    .font(mono_font(look))
                    .color(c.text_base),
            );

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "system-portal-sync",
                "XDG Desktop Portal sync",
                "Mirrors Kylver's active polarity and accent color to org.freedesktop.portal.Settings.",
            ),
            controls,
        )));
    }

    group_card(look, rows)
}
