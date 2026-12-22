// SPDX-License-Identifier: MIT

//! System & Integrations page — quick jumps to Power & Lock and Startup Apps, preferred text
//! editor with live auto-detection badge, compositor IPC socket status, XDG Desktop Portal
//! color-scheme sync, and read-only session environment diagnostics.
//!
//! Display and monitor arrangement settings live on the dedicated Displays & Color page.

use kylver_kit::{IconName, KylverLook};
use rune::{El, col, el, row, text};

use crate::controls::{
    BadgeTone, RowSpec, action_button, badge_pill, control_border, group_card, icon_button,
    keyed_apply_text_field, middle_truncate, mono_font, option_row, panel_border, section_heading,
    small_medium_font,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::{SettingsPage, SettingsState};

/// Searchable keywords for global settings search across the System & Integrations page.
pub const SEARCH_KEYWORDS: &str = "system integrations quick jump power button lock startup autostart battery idle screensaver dim brightness dpms suspend sleep lid vt media keys editor visual xdg-open compositor ipc socket connected offline portal xdg desktop dark light accent session wayland env";

const JUMP_POWER_LOCK_META: SearchMeta = SearchMeta::new(
    "system-quick-jump-power-lock",
    "Power & Lock",
    "Configure power profiles, battery health, lid and power button actions, idle timeouts, and lock screen.",
    "system integrations quick jump power button lock battery idle screensaver dim brightness dpms suspend sleep lid vt media keys",
);
const JUMP_STARTUP_META: SearchMeta = SearchMeta::new(
    "system-quick-jump-startup",
    "Startup Apps",
    "Manage XDG autostart applications launched automatically when you sign in.",
    "system integrations quick jump startup autostart apps login xdg",
);
const PREFERRED_EDITOR_META: SearchMeta = SearchMeta::new(
    "system-preferred-editor",
    "Preferred text editor",
    "Command used when opening .toml or .luau files from Settings. Leave blank for automatic detection.",
    "system integrations preferred text editor visual xdg-open code nvim zed detected",
);
const IPC_META: SearchMeta = SearchMeta::new(
    "system-compositor-ipc",
    "Compositor IPC socket",
    "Live control socket used for theme, layout, decoration, workflow, and shell synchronization.",
    "compositor ipc socket path connected offline kylver",
);
const PORTAL_META: SearchMeta = SearchMeta::new(
    "system-portal-sync",
    "XDG Desktop Portal sync",
    "Mirrors Kylver's active polarity and accent color to org.freedesktop.portal.Settings.",
    "xdg desktop portal sync polarity dark light accent color scheme",
);
const SESSION_ENV_META: SearchMeta = SearchMeta::new(
    "system-session-env",
    "Session environment",
    "Read-only desktop session variables exported to portals and Wayland clients.",
    "system integrations session environment wayland desktop xdg env",
);

#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    matches_query(state, &SearchQuery::parse(needle))
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if query.is_empty() {
        return true;
    }
    let diag = &state.diagnostics;
    JUMP_POWER_LOCK_META.matches(query)
        || JUMP_STARTUP_META.matches(query)
        || PREFERRED_EDITOR_META.matches_with(query, &[&diag.detected_editor])
        || IPC_META.matches_with(query, &[&diag.socket_path])
        || PORTAL_META.matches_with(query, &[&diag.portal_accent_hex])
        || SESSION_ENV_META.matches(query)
}

/// Formats an optional session environment variable value, returning `"Not set"` when absent or
/// blank.
#[must_use]
pub fn format_session_env_value(raw: Option<&str>) -> String {
    match raw.map(str::trim).filter(|val| !val.is_empty()) {
        Some(val) => val.to_owned(),
        None => "Not set".to_owned(),
    }
}

/// Reads the live `(XDG_CURRENT_DESKTOP, WAYLAND_DISPLAY)` session environment diagnostic values,
/// falling back safely to `"Not set"`.
#[must_use]
pub fn read_session_environment() -> (String, String) {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").ok();
    let wayland = std::env::var("WAYLAND_DISPLAY").ok();
    (
        format_session_env_value(desktop.as_deref()),
        format_session_env_value(wayland.as_deref()),
    )
}

#[must_use]
pub fn build(state: &SettingsState) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);

    let mut out = Vec::new();
    let mut first = true;

    if let Some(card) = quick_jump_section(look, &query) {
        out.push(section_heading(look, "QUICK JUMP", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = editor_integrations_section(state, look, &query) {
        out.push(section_heading(look, "EDITOR & INTEGRATIONS", first));
        out.push(card);
    }

    out
}

fn quick_jump_section(look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let mut rows = Vec::new();

    if JUMP_POWER_LOCK_META.matches(query) {
        let btn = action_button(
            look,
            "system-jump-power-lock".to_owned(),
            "Open Power & Lock",
            Some(IconName::ArrowRight),
            false,
            false,
            |s, _| s.navigate_to(SettingsPage::PowerLock),
        );
        rows.push(Some(option_row(look, JUMP_POWER_LOCK_META.row_spec(), btn)));
    }

    if JUMP_STARTUP_META.matches(query) {
        let btn = action_button(
            look,
            "system-jump-startup".to_owned(),
            "Manage Startup Apps",
            Some(IconName::ArrowRight),
            false,
            false,
            |s, _| s.navigate_to(SettingsPage::Startup),
        );
        rows.push(Some(option_row(look, JUMP_STARTUP_META.row_spec(), btn)));
    }

    group_card(look, rows)
}

fn editor_integrations_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let mut rows = Vec::new();
    let diag = &state.diagnostics;
    if PREFERRED_EDITOR_META.matches_with(query, &[&diag.detected_editor]) {
        rows.push(Some(preferred_editor_row(state)));
    }
    if IPC_META.matches_with(query, &[&diag.socket_path]) {
        rows.push(Some(ipc_row(state)));
    }
    if PORTAL_META.matches_with(query, &[&diag.portal_accent_hex]) {
        rows.push(Some(portal_row(state)));
    }
    if SESSION_ENV_META.matches(query) {
        rows.push(Some(session_environment_row(look)));
    }
    group_card(look, rows)
}

fn preferred_editor_row(state: &SettingsState) -> El {
    let look = &state.look;
    let diag = &state.diagnostics;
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

    let mut input_row = row()
        .gap(8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center()
        .child(field);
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
        .min_w(0.0)
        .max_w_full()
        .items_end()
        .child(input_row)
        .child(badge_pill(
            look,
            format!("Detected: {}", diag.detected_editor),
            BadgeTone::Muted,
        ));

    option_row(
            look,
            RowSpec::new(
                "system-preferred-editor",
                "Preferred text editor",
                "Command used when opening .toml or .luau files from Settings. Leave blank for automatic detection.",
            )
            .overridden(has_override),
            controls,
        )
}

fn ipc_row(state: &SettingsState) -> El {
    let look = &state.look;
    let diag = &state.diagnostics;
    let c = &look.kit.c;
    let (status_label, status_tone) = if diag.compositor_connected {
        ("Connected", BadgeTone::Accent)
    } else {
        ("Offline", BadgeTone::Danger)
    };
    let truncated = middle_truncate(&diag.socket_path, 38);
    let controls = row()
        .gaps(6.0, 10.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center()
        .child(
            text(truncated)
                .key("system-ipc-socket-path")
                .font(mono_font(look))
                .color(c.text_muted)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(badge_pill(look, status_label, status_tone));

    option_row(
        look,
        RowSpec::new(
            "system-compositor-ipc",
            "Compositor IPC socket",
            "Live control socket used for theme, layout, decoration, workflow, and shell synchronization.",
        ),
        controls,
    )
}

fn portal_row(state: &SettingsState) -> El {
    let look = &state.look;
    let diag = &state.diagnostics;
    let c = &look.kit.c;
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
        .gaps(6.0, 8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center()
        .child(badge_pill(look, polarity, BadgeTone::Muted))
        .child(swatch)
        .child(
            text(diag.portal_accent_hex.clone())
                .key("system-portal-accent-hex")
                .font(mono_font(look))
                .color(c.text_base),
        );

    option_row(
        look,
        RowSpec::new(
            "system-portal-sync",
            "XDG Desktop Portal sync",
            "Mirrors Kylver's active polarity and accent color to org.freedesktop.portal.Settings.",
        ),
        controls,
    )
}

fn session_environment_row(look: &KylverLook) -> El {
    let (xdg_desktop, wayland_socket) = read_session_environment();
    let controls = col()
        .key("system-session-env-values")
        .gap(6.0)
        .min_w(0.0)
        .max_w_full()
        .items_end()
        .child(env_diag_chip(
            look,
            "system-env-xdg-desktop",
            "XDG_CURRENT_DESKTOP",
            &xdg_desktop,
        ))
        .child(env_diag_chip(
            look,
            "system-env-wayland",
            "WAYLAND_DISPLAY",
            &wayland_socket,
        ));

    option_row(
        look,
        RowSpec::new(
            "system-session-env",
            "Session environment",
            "Read-only desktop session variables exported to portals and Wayland clients.",
        ),
        controls,
    )
}

fn env_diag_chip(look: &KylverLook, key: &str, var_name: &str, value: &str) -> El {
    let c = &look.kit.c;
    row()
        .key(key)
        .px(8.0)
        .py(3.0)
        .gaps(4.0, 6.0)
        .flex_wrap()
        .max_w_full()
        .items_center()
        .radius(look.round(6.0))
        .fill(look.fill.muted)
        .border(1.0, panel_border(look))
        .child(
            text(format!("{var_name}:"))
                .font(small_medium_font(look))
                .color(c.text_muted),
        )
        .child(
            text(middle_truncate(value, 24))
                .font(mono_font(look))
                .color(c.text_base),
        )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_shell_core::CpuPanelRuntime;
    use rune::FontSmoothing;

    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::state::{SettingsPage, SettingsState};
    use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

    #[test]
    fn quick_jump_and_session_environment_diagnostics() {
        assert_eq!(format_session_env_value(Some("Kylver")), "Kylver");
        assert_eq!(format_session_env_value(Some("  wayland-1  ")), "wayland-1");
        assert_eq!(format_session_env_value(Some("   ")), "Not set");
        assert_eq!(format_session_env_value(None), "Not set");

        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::System);

        // Quick Jump + Editor & Integrations render 2 sections (4 top-level elements).
        let els = build(&state);
        assert_eq!(els.len(), 4);

        // Quick-jump navigation targets work cleanly.
        state.navigate_to(SettingsPage::PowerLock);
        assert_eq!(state.page, SettingsPage::PowerLock);
        state.navigate_to(SettingsPage::Startup);
        assert_eq!(state.page, SettingsPage::Startup);
        state.navigate_to(SettingsPage::System);
        assert_eq!(state.page, SettingsPage::System);

        // New keywords match and produce non-empty builds while display/monitor stay excluded.
        for word in ["session", "wayland", "desktop", "startup", "power"] {
            assert!(matches_search(&state, word), "must match `{word}`");
            state.search_query.replace_text(word.to_owned());
            assert!(!build(&state).is_empty(), "must render for `{word}`");
        }
        for forbidden in [
            "monitor",
            "display",
            "resolution",
            "refresh rate",
            "rotation",
        ] {
            assert!(!SEARCH_KEYWORDS.contains(forbidden));
            assert!(!matches_search(&state, forbidden));
        }
    }

    #[test]
    fn headless_cpu_panel_runtime_renders_refined_system_page() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let state = SettingsState::new(host, SettingsPage::System);

        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create CpuPanelRuntime for System");
        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

        let commit = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step System page frame")
            .expect("System page frame commit");
        assert!(commit.instance_count > 10);
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    }
}
