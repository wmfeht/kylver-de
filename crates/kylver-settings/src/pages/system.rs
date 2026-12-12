//! Page 7: System & Integrations — idle & power timeouts, stay-awake inhibition, preferred text
//! editor with live auto-detection badge, compositor IPC socket status, and XDG Desktop Portal
//! color-scheme sync.
//!
//! Display and monitor arrangement settings are intentionally excluded from this page and remain
//! exclusively in the `kylver.monitor` bar popup.

use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_services::{LidCloseAction, PowerButtonAction};
use rune::{El, Tx, col, el, row, text};

use crate::controls::{
    BadgeTone, PickHandler, Range, RowSpec, badge_pill, control_border, group_card, icon_button,
    keyed_apply_text_field, keyed_number_stepper, middle_truncate, mono_font, option_row,
    section_heading, segmented_toggles, switch_row,
};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the System & Integrations page.
pub const SEARCH_KEYWORDS: &str = "system integrations idle power stay awake inhibit screensaver dim brightness percent dpms screen off blank lock timeout auto suspend sleep battery vt virtual terminal return media keys audio laptop lid close clamshell power button shutdown menu seconds editor visual xdg-open compositor ipc socket connected offline portal xdg desktop dark light accent";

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
        out.push(section_heading(look, "IDLE, LOCK & POWER", first));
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
    let lock = &state.shell_config.lock;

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

    if matches("idle power dim brightness level percent backlight") {
        let stepper = keyed_number_stepper(
            look,
            "system-dim-percent".to_owned(),
            "Dim brightness level".to_owned(),
            f64::from(idle.dim_percent.clamp(5, 80)),
            Range::new(5.0, 80.0, 5.0),
            "%",
            false,
            |s, val, _| s.set_dim_percent(val.round().clamp(5.0, 80.0) as u32),
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "system-dim-percent",
                "Dim brightness level",
                "Target screen brightness percentage during idle dimming (5%–80%).",
            ),
            stepper,
        )));
    }

    if matches("idle power screen off blank dpms timeout sleep seconds disabled") {
        let stepper = keyed_number_stepper(
            look,
            "system-dpms-timeout".to_owned(),
            "Display off (DPMS) timeout".to_owned(),
            idle.dpms_secs as f64,
            Range::new(0.0, 7200.0, 30.0),
            "s",
            false,
            |s, val, _| s.set_dpms_timeout_secs(val.round().max(0.0) as u64),
        );
        let desc = if idle.dpms_secs == 0 {
            "Seconds of inactivity before powering displays off via DPMS (0 = Disabled; currently disabled)."
        } else {
            "Seconds of inactivity before powering displays off via DPMS (0 = Disabled)."
        };
        rows.push(Some(option_row(
            look,
            RowSpec::new("system-dpms-timeout", "Display off (DPMS) timeout", desc),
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

    if matches("idle power auto suspend sleep timeout seconds disabled") {
        let stepper = keyed_number_stepper(
            look,
            "system-suspend-timeout".to_owned(),
            "Auto-suspend timeout".to_owned(),
            idle.suspend_secs as f64,
            Range::new(0.0, 14_400.0, 60.0),
            "s",
            false,
            |s, val, _| s.set_suspend_timeout_secs(val.round().max(0.0) as u64),
        );
        let desc = if idle.suspend_secs == 0 {
            "Seconds of inactivity before suspending the system automatically (0 = Disabled; currently disabled)."
        } else {
            "Seconds of inactivity before suspending the system automatically (0 = Disabled)."
        };
        rows.push(Some(option_row(
            look,
            RowSpec::new("system-suspend-timeout", "Auto-suspend timeout", desc),
            stepper,
        )));
    }

    if matches("idle power suspend battery ac plugged in laptop") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "system-suspend-battery-only",
                "Suspend only on battery",
                "Suppress automatic idle suspend while connected to AC power.",
            ),
            idle.suspend_on_battery_only,
            |s, on, _| s.set_suspend_on_battery_only(on),
        )));
    }

    if matches("lock sleep suspend prepare for sleep security") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "system-lock-on-sleep",
                "Lock before suspend",
                "Hold system suspend until the screen is locked and censored.",
            ),
            lock.lock_on_sleep,
            |s, on, _| s.set_lock_on_sleep(on),
        )));
    }

    if matches("lock vt virtual terminal switch return tty security") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "system-lock-on-vt-return",
                "Lock on VT return",
                "Lock the session immediately when returning from another Linux virtual terminal.",
            ),
            lock.lock_on_vt_return,
            |s, on, _| s.set_lock_on_vt_return(on),
        )));
    }

    if matches("lock screen allow media keys audio volume brightness keys") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "system-lock-allow-media-keys",
                "Allow media & brightness keys on lock screen",
                "Let hardware volume, media playback, and backlight keys work while the session is locked.",
            ),
            lock.allow_media_keys,
            |s, on, _| s.set_allow_media_keys_on_lock(on),
        )));
    }

    if matches("laptop lid close action clamshell suspend lock internal panel ignore power") {
        let current = lock.lid_close_action;
        let control = segmented_toggles(
            look,
            "system-lid-close-action",
            vec![
                (
                    "Suspend",
                    current == LidCloseAction::LockAndSuspend,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_lid_close_action(LidCloseAction::LockAndSuspend);
                    }) as PickHandler,
                ),
                (
                    "Panel Off",
                    current == LidCloseAction::DisableInternalPanel,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_lid_close_action(LidCloseAction::DisableInternalPanel);
                    }),
                ),
                (
                    "Lock",
                    current == LidCloseAction::LockOnly,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_lid_close_action(LidCloseAction::LockOnly);
                    }),
                ),
                (
                    "Ignore",
                    current == LidCloseAction::Ignore,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_lid_close_action(LidCloseAction::Ignore);
                    }),
                ),
            ],
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "system-lid-close-action",
                "Laptop lid close action",
                "Behavior when the laptop lid closes (Suspend switches to clamshell mode automatically when docked).",
            ),
            control,
        )));
    }

    if matches("power button key action menu suspend lock shutdown ignore hardware") {
        let current = lock.power_button_action;
        let control = segmented_toggles(
            look,
            "system-power-button-action",
            vec![
                (
                    "Menu",
                    current == PowerButtonAction::ShowPowerMenu,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_power_button_action(PowerButtonAction::ShowPowerMenu);
                    }) as PickHandler,
                ),
                (
                    "Suspend",
                    current == PowerButtonAction::Suspend,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_power_button_action(PowerButtonAction::Suspend);
                    }),
                ),
                (
                    "Lock",
                    current == PowerButtonAction::Lock,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_power_button_action(PowerButtonAction::Lock);
                    }),
                ),
                (
                    "Shutdown",
                    current == PowerButtonAction::Shutdown,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_power_button_action(PowerButtonAction::Shutdown);
                    }),
                ),
                (
                    "Ignore",
                    current == PowerButtonAction::Ignore,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_power_button_action(PowerButtonAction::Ignore);
                    }),
                ),
            ],
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "system-power-button-action",
                "Power button action",
                "Action triggered when pressing the hardware power button.",
            ),
            control,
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
