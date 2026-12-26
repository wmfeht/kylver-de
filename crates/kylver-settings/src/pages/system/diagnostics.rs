// SPDX-License-Identifier: MIT

use std::path::Path;

use kylver_kit::{IconName, KylverLook};
use kylver_services::EditorTarget;
use rune::{El, col, el, row, text};

use crate::controls::{
    BadgeTone, DisclosureSpec, RowSpec, badge_pill, control_border, disclosure_row, group_card,
    icon_button, middle_truncate, mono_font, option_row, panel_border, small_medium_font,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

pub(super) const CONFIG_PATHS_DISCLOSURE_ID: &str = "system-config-paths";
pub(super) const ADVANCED_ENV_DISCLOSURE_ID: &str = "system-advanced-env";

const CONFIG_PATHS_META: SearchMeta = SearchMeta::new(
    "about-config-paths",
    "Configuration paths",
    "Config files and directories with editor handoff.",
    "configuration paths config files directories open editor",
);
const SHORTCUTS_META: SearchMeta = SearchMeta::new(
    "about-open-shortcuts",
    "Open Settings shortcut",
    "Press Ctrl+, in the Start Menu, Mod+, anywhere on the desktop, or run `kylverctl settings [page]`.",
    "shortcuts open settings ctrl comma mod comma kylverctl cli",
);
const ADVANCED_ENV_META: SearchMeta = SearchMeta::new(
    "system-advanced-env",
    "Advanced environment details",
    "Compositor IPC socket, portal color-scheme sync, and session environment variables.",
    "advanced environment details diagnostics",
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

pub(super) fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    paths_match_query(state, query) || env_matches_query(state, query)
}

fn paths_match_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if SHORTCUTS_META.matches(query) || CONFIG_PATHS_META.matches(query) {
        return true;
    }
    config_paths(state).any(|(_, label, desc, path, _)| {
        let path_str = path.to_string_lossy();
        CONFIG_PATHS_META.matches_with(query, &[label, desc, path_str.as_ref()])
    })
}

fn env_matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    let diag = &state.diagnostics;
    ADVANCED_ENV_META.matches(query)
        || IPC_META.matches_with(query, &[&diag.socket_path])
        || PORTAL_META.matches_with(query, &[&diag.portal_accent_hex])
        || SESSION_ENV_META.matches(query)
}

pub(super) fn diagnostics_paths_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let mut rows = Vec::new();
    if let Some(paths_row) = config_paths_disclosure(state, look, query) {
        rows.push(Some(paths_row));
    }
    if let Some(env_row) = advanced_env_disclosure(state, look, query) {
        rows.push(Some(env_row));
    }
    group_card(look, rows)
}

fn config_paths_disclosure(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let header_matches = CONFIG_PATHS_META.matches(query);
    let paths: Vec<_> = config_paths(state)
        .filter(|(_, label, desc, path, _)| {
            header_matches || {
                let path_str = path.to_string_lossy();
                CONFIG_PATHS_META.matches_with(query, &[label, desc, path_str.as_ref()])
            }
        })
        .collect();
    let show_shortcuts = header_matches || SHORTCUTS_META.matches(query);
    if paths.is_empty() && !show_shortcuts {
        return None;
    }

    let total_paths = config_paths(state).count();
    let expanded = state.is_disclosure_open(CONFIG_PATHS_DISCLOSURE_ID, !query.is_empty());
    let spec = DisclosureSpec::new(
        CONFIG_PATHS_DISCLOSURE_ID,
        "Configuration paths",
        "Config files, Luau directories, editor handoff, and Settings shortcuts.",
        expanded,
    )
    .summary(format!("{total_paths} paths"));

    Some(disclosure_row(look, spec, || {
        let mut inner: Vec<Option<El>> = paths
            .into_iter()
            .map(|entry| {
                let path_str = entry.3.display().to_string();
                Some(config_path_row(look, entry, &path_str))
            })
            .collect();
        if show_shortcuts {
            inner.push(Some(shortcuts_row(look)));
        }
        group_card(look, inner)
    }))
}

#[derive(Clone, Copy)]
struct EnvMatches {
    ipc: bool,
    portal: bool,
    env: bool,
}

impl EnvMatches {
    fn from_state(state: &SettingsState, query: &SearchQuery) -> Self {
        let diag = &state.diagnostics;
        let all = ADVANCED_ENV_META.matches(query);
        Self {
            ipc: all || IPC_META.matches_with(query, &[&diag.socket_path]),
            portal: all || PORTAL_META.matches_with(query, &[&diag.portal_accent_hex]),
            env: all || SESSION_ENV_META.matches(query),
        }
    }

    const fn any(self) -> bool {
        self.ipc || self.portal || self.env
    }
}

fn advanced_env_disclosure(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let matches = EnvMatches::from_state(state, query);
    if !matches.any() {
        return None;
    }

    let expanded = state.is_disclosure_open(ADVANCED_ENV_DISCLOSURE_ID, !query.is_empty());
    let spec = DisclosureSpec::new(
        ADVANCED_ENV_DISCLOSURE_ID,
        "Advanced environment details",
        "Compositor IPC socket, portal color-scheme sync, and session environment variables.",
        expanded,
    )
    .summary("IPC, portal, env");

    Some(disclosure_row(look, spec, || {
        let mut inner = Vec::new();
        if matches.ipc {
            inner.push(Some(ipc_row(state)));
        }
        if matches.portal {
            inner.push(Some(portal_row(state)));
        }
        if matches.env {
            inner.push(Some(session_environment_row(look)));
        }
        group_card(look, inner)
    }))
}

type ConfigPath<'a> = (&'static str, &'static str, &'static str, &'a Path, bool);

fn config_paths(state: &SettingsState) -> impl Iterator<Item = ConfigPath<'_>> {
    let diag = &state.diagnostics;
    let settings: [ConfigPath; 7] = [
        (
            "about-path-theme",
            "theme.toml",
            "Active theme preset and sparse visual token overrides.",
            &diag.theme_path,
            false,
        ),
        (
            "about-path-themes-dir",
            "themes/",
            "Custom user theme files loaded into the Theme Library.",
            &diag.themes_dir,
            true,
        ),
        (
            "about-path-shell",
            "shell.toml",
            "Bar, launcher, notifications, idle, editor, and extension settings.",
            &diag.shell_config_path,
            false,
        ),
        (
            "about-path-keybinds",
            "keybinds.toml",
            "Declarative keybind chord overrides and window resize step.",
            &diag.keybinds_path,
            false,
        ),
        (
            "about-path-layouts-config",
            "layouts.toml",
            "Persisted per-workspace window layout selections.",
            &diag.layouts_config_path,
            false,
        ),
        (
            "about-path-pins",
            "pins.toml",
            "Pinned applications and shortcuts shown in the Launcher.",
            &diag.pins_path,
            false,
        ),
        (
            "about-path-hdr",
            "hdr.toml",
            "HDR calibration, tone mapping defaults, capture policy, and per-window profiles.",
            &diag.hdr_config_path,
            false,
        ),
    ];
    settings.into_iter().chain(luau_paths(state))
}

fn luau_paths(state: &SettingsState) -> [ConfigPath<'_>; 4] {
    let diag = &state.diagnostics;
    [
        (
            "about-path-workflows",
            "workflows/",
            "User overrides for programmatic Luau keybind and session workflows.",
            &diag.workflows_dir,
            true,
        ),
        (
            "about-path-layouts",
            "layouts/",
            "Custom or overridden Luau window tiling layout plugins.",
            &diag.layouts_dir,
            true,
        ),
        (
            "about-path-decorations",
            "decorations/",
            "Custom or overridden Luau server-side window decoration packs.",
            &diag.decorations_dir,
            true,
        ),
        (
            "about-path-extensions",
            "extensions/",
            "User-installed and overridden Luau shell extensions.",
            &diag.extensions_dir,
            true,
        ),
    ]
}

fn config_path_row(look: &KylverLook, entry: ConfigPath<'_>, path_str: &str) -> El {
    let (key, label, desc, path, is_dir) = entry;
    let c = &look.kit.c;
    let target = if is_dir {
        EditorTarget::Directory(path.to_owned())
    } else {
        EditorTarget::File(path.to_owned())
    };
    let open_btn = icon_button(
        look,
        format!("{key}-open"),
        format!("Open {label} in editor"),
        IconName::ExternalLink,
        false,
        move |s, _| s.open_in_editor(&target),
    );

    let controls = row()
        .gap(10.0)
        .items_center()
        .child(
            text(middle_truncate(path_str, 40))
                .font(mono_font(look))
                .color(c.text_muted),
        )
        .child(open_btn);

    option_row(look, RowSpec::new(key, label, desc), controls)
}

fn shortcuts_row(look: &KylverLook) -> El {
    let pills = row()
        .gap(6.0)
        .items_center()
        .child(keycap_pill(look, "Ctrl ,"))
        .child(keycap_pill(look, "Mod ,"));

    option_row(look, SHORTCUTS_META.row_spec(), pills)
}

fn keycap_pill(look: &KylverLook, label: &str) -> El {
    let c = &look.kit.c;
    row()
        .px(8.0)
        .py(3.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(look.fill.muted)
        .border(1.0, control_border(look))
        .child(
            text(label.to_owned())
                .font(mono_font(look))
                .color(c.text_base),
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

    option_row(look, IPC_META.row_spec(), controls)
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

    option_row(look, PORTAL_META.row_spec(), controls)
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

    option_row(look, SESSION_ENV_META.row_spec(), controls)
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

#[must_use]
pub fn format_session_env_value(raw: Option<&str>) -> String {
    match raw.map(str::trim).filter(|val| !val.is_empty()) {
        Some(val) => val.to_owned(),
        None => "Not set".to_owned(),
    }
}

#[must_use]
pub fn read_session_environment() -> (String, String) {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").ok();
    let wayland = std::env::var("WAYLAND_DISPLAY").ok();
    (
        format_session_env_value(desktop.as_deref()),
        format_session_env_value(wayland.as_deref()),
    )
}
