// SPDX-License-Identifier: MIT

//! Page 8: About & Diagnostics — identity card, live extension & runtime diagnostics,
//! configuration paths with 1-click editor handoff, open shortcuts reference, and maintenance
//! controls (`Reload All` and two-step `Reset Defaults`).

use std::path::Path;

use kylver_kit::{IconName, KylverLook};
use kylver_services::EditorTarget;
use rune::{Cursor, El, col, el, row, text};

use crate::controls::{
    BadgeTone, RowSpec, action_button, badge_pill, card_surface, control_border,
    danger_action_button, group_card, icon_button, middle_truncate, mono_font, option_row,
    page_title_font, panel_border, readable_accent_ink, row_desc_font, row_title_font,
    section_heading,
};
use crate::host::{ExtensionHealth, ReloadAllReport, ReloadStatus, ResetGroup};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the About & Diagnostics page.
pub const SEARCH_KEYWORDS: &str = "about diagnostics version kylver smithay vulkan wgpu rune memfd luau extensions active configured unavailable disabled errors paths theme.toml themes shell.toml input.toml keybinds.toml layouts.toml pins.toml hdr.toml workflows layouts decorations shortcut kylverctl reload all retry reset defaults maintenance";

const IDENTITY_META: SearchMeta = SearchMeta::new(
    "about-identity-card",
    "Kylver \u{00B7} Desktop Settings",
    "kylver-de \u{00B7} Smithay \u{00B7} Vulkan/wgpu \u{00B7} Rune memfd Bridge \u{00B7} Luau VM",
    concat!(
        "about kylver desktop settings version ",
        env!("CARGO_PKG_VERSION"),
        " smithay vulkan wgpu rune memfd bridge luau vm"
    ),
);
const EXT_DIAG_META: SearchMeta = SearchMeta::new(
    "about-ext-diag",
    "Extension diagnostics",
    "Installed Luau extensions active, configured, unavailable, disabled, and errors.",
    "extension diagnostics installed luau active configured unavailable disabled errors health",
);
const RUNTIME_DIAG_META: SearchMeta = SearchMeta::new(
    "about-runtime-diag",
    "Runtime diagnostics",
    "Compositor IPC and notification daemon D-Bus status.",
    "runtime diagnostics compositor ipc notification daemon dbus status active offline standby dnd",
);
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
const RELOAD_ALL_META: SearchMeta = SearchMeta::new(
    "about-reload-all",
    "Reload desktop configuration",
    "Reload compositor, shell, workflows, input.toml, and theme.toml.",
    "maintenance reload all retry theme shell input.toml keybinds extensions decorations workflows unreachable failed",
);
const RESET_DEFAULTS_META: SearchMeta = SearchMeta::new(
    "about-reset-defaults",
    "Reset defaults",
    "Restore factory configuration defaults with confirmation and backup.",
    "maintenance reset defaults factory restore confirm cancel layouts backup",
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
    if [
        IDENTITY_META,
        EXT_DIAG_META,
        RUNTIME_DIAG_META,
        SHORTCUTS_META,
        RELOAD_ALL_META,
        RESET_DEFAULTS_META,
    ]
    .iter()
    .any(|meta| meta.matches(query))
    {
        return true;
    }
    config_paths(state).any(|(_, label, desc, path, _)| {
        let path_str = path.to_string_lossy();
        CONFIG_PATHS_META.matches_with(query, &[label, desc, path_str.as_ref()])
    })
}

#[must_use]
pub fn build(state: &SettingsState) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);

    let mut out = Vec::new();
    let mut first = true;

    if let Some(card) = identity_card(look, &query) {
        out.push(card);
        first = false;
    }

    if let Some(card) = diagnostics_section(state, look, &query) {
        out.push(section_heading(look, "EXTENSION DIAGNOSTICS", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = config_paths_section(state, look, &query) {
        out.push(section_heading(look, "CONFIGURATION PATHS", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = maintenance_section(state, look, &query) {
        out.push(section_heading(look, "MAINTENANCE", first));
        out.push(card);
    }

    out
}

fn identity_card(look: &KylverLook, query: &SearchQuery) -> Option<El> {
    if !IDENTITY_META.matches(query) {
        return None;
    }
    let version = env!("CARGO_PKG_VERSION");

    let kit = &look.kit;
    let c = &kit.c;

    let badge = el()
        .key("about-identity-logo")
        .size(54.0, 54.0)
        .center()
        .radius(look.round(12.0))
        .fill(kit.alpha(c.bg_accent, 0.16))
        .border(1.0, kit.alpha(c.bg_accent, 0.45))
        .child(look.icon_el(IconName::KylverLogo, 30.0, c.icon_accent));

    let title_row = row()
        .gap(10.0)
        .items_center()
        .child(
            text("Kylver \u{00B7} Desktop Settings")
                .key("about-identity-title")
                .font(page_title_font(look))
                .color(c.text_base),
        )
        .child(badge_pill(look, format!("v{version}"), BadgeTone::Accent));

    let stack_subtitle = text(
        "kylver-de \u{00B7} Smithay \u{00B7} Vulkan/wgpu \u{00B7} Rune memfd Bridge \u{00B7} Luau VM",
    )
    .key("about-identity-stack")
    .font(row_desc_font(look))
    .color(c.text_muted)
    .wrap();

    let card_row = row()
        .key("about-identity-card")
        .w_full()
        .min_w(0.0)
        .px(20.0)
        .py(18.0)
        .gap(16.0)
        .items_center()
        .child(badge)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(4.0)
                .child(title_row)
                .child(stack_subtitle),
        );

    group_card(look, vec![Some(card_row)])
}

fn diagnostics_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let mut rows = Vec::new();

    if EXT_DIAG_META.matches(query) {
        rows.push(Some(extension_health_row(state)));
    }
    if RUNTIME_DIAG_META.matches(query) {
        rows.push(Some(runtime_services_row(state)));
    }
    group_card(look, rows)
}

#[derive(Default)]
struct ExtensionHealthCounts {
    active: usize,
    configured: usize,
    disabled: usize,
    errors: usize,
}

impl ExtensionHealthCounts {
    fn from_extensions(extensions: &[crate::host::ExtensionSettingsDescriptor]) -> Self {
        let mut counts = Self::default();
        for ext in extensions {
            match &ext.health {
                ExtensionHealth::Active => counts.active += 1,
                ExtensionHealth::Configured => counts.configured += 1,
                ExtensionHealth::Disabled => counts.disabled += 1,
                ExtensionHealth::Error(_) => counts.errors += 1,
            }
        }
        counts
    }
}

fn extension_health_row(state: &SettingsState) -> El {
    let look = &state.look;
    let counts = ExtensionHealthCounts::from_extensions(&state.extensions);
    let description = if counts.configured > 0 {
        "Shell IPC is unavailable; showing widgets from bar configuration instead of running extensions."
    } else {
        "Live health summary across all discovered bundled and user shell extensions."
    };

    option_row(
        look,
        RowSpec::new(
            "about-extension-health",
            "Installed Luau extensions",
            description,
        ),
        extension_health_pills(look, &counts),
    )
}

fn extension_health_pills(look: &KylverLook, counts: &ExtensionHealthCounts) -> El {
    let error_tone = if counts.errors > 0 {
        BadgeTone::Danger
    } else {
        BadgeTone::Muted
    };
    let mut pills = row().gap(8.0).flex_wrap().items_center();
    if counts.configured > 0 {
        pills = pills
            .child(badge_pill(look, "Shell unavailable", BadgeTone::Warning))
            .child(badge_pill(
                look,
                format!("{} configured", counts.configured),
                BadgeTone::Muted,
            ));
        if counts.active > 0 {
            pills = pills.child(badge_pill(
                look,
                format!("{} active", counts.active),
                BadgeTone::Accent,
            ));
        }
    } else {
        pills = pills.child(badge_pill(
            look,
            format!("{} active", counts.active),
            BadgeTone::Accent,
        ));
    }
    pills
        .child(badge_pill(
            look,
            format!("{} disabled", counts.disabled),
            BadgeTone::Muted,
        ))
        .child(badge_pill(
            look,
            format!("{} errors", counts.errors),
            error_tone,
        ))
}

fn runtime_services_row(state: &SettingsState) -> El {
    let look = &state.look;
    let diag = &state.diagnostics;
    let (comp_label, comp_tone) = if diag.compositor_connected {
        ("Compositor: Connected", BadgeTone::Accent)
    } else {
        ("Compositor: Offline", BadgeTone::Danger)
    };

    let nstat = &diag.notifications_status;
    let (notif_label, notif_tone) = if nstat.dbus_owned {
        if nstat.dnd {
            ("Notifications: Active (DND)", BadgeTone::Accent)
        } else {
            ("Notifications: Active", BadgeTone::Accent)
        }
    } else {
        ("Notifications: Standby", BadgeTone::Muted)
    };

    let shell_offline = state
        .extensions
        .iter()
        .any(|ext| matches!(ext.health, ExtensionHealth::Configured));

    let mut pills = row()
        .gap(8.0)
        .flex_wrap()
        .items_center()
        .child(badge_pill(look, comp_label, comp_tone));
    if shell_offline {
        pills = pills.child(badge_pill(look, "Shell: Unavailable", BadgeTone::Warning));
    }
    pills = pills.child(badge_pill(look, notif_label, notif_tone));

    option_row(
        look,
        RowSpec::new(
            "about-runtime-services",
            "Desktop services",
            "Connection state for the kylver compositor IPC and org.freedesktop.Notifications daemon.",
        ),
        pills,
    )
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
            "HDR display calibration, tone mapping defaults, capture policy, and per-window profiles.",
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

fn config_paths_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let mut rows = Vec::new();
    for entry @ (_, label, desc, path, _) in config_paths(state) {
        let path_str = path.display().to_string();
        if !CONFIG_PATHS_META.matches_with(query, &[label, desc, &path_str]) {
            continue;
        }

        rows.push(Some(config_path_row(look, entry, &path_str)));
    }
    if SHORTCUTS_META.matches(query) {
        rows.push(Some(shortcuts_row(look)));
    }
    group_card(look, rows)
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

fn maintenance_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let mut rows = Vec::new();

    if RELOAD_ALL_META.matches(query) {
        rows.push(Some(reload_row(look)));
        if let Some(report) = &state.last_reload_report
            && report.has_failures()
        {
            rows.push(Some(reload_status_row(look, report)));
        }
    }
    if RESET_DEFAULTS_META.matches(query) {
        rows.push(Some(reset_row(look)));
    }
    group_card(look, rows)
}

fn reload_row(look: &KylverLook) -> El {
    let reload_btn = action_button(
        look,
        "about-reload-all".to_owned(),
        "Reload All",
        Some(IconName::Refresh),
        true,
        false,
        |s, _| s.reload_all(),
    );
    option_row(look, RELOAD_ALL_META.row_spec(), reload_btn)
}

fn reload_status_row(look: &KylverLook, report: &ReloadAllReport) -> El {
    let c = &look.kit.c;
    let retry_btn = action_button(
        look,
        "about-reload-retry".to_owned(),
        "Retry",
        Some(IconName::Refresh),
        false,
        false,
        |s, _| s.reload_all(),
    );
    let pills = row()
        .key("about-reload-subsystem-pills")
        .gap(6.0)
        .flex_wrap()
        .items_center()
        .children(report.outcomes.iter().map(|outcome| {
            let (status_label, tone) = match &outcome.status {
                ReloadStatus::Ok => ("OK", BadgeTone::Success),
                ReloadStatus::Unreachable(_) => ("Unreachable", BadgeTone::Warning),
                ReloadStatus::Failed(_) => ("Failed", BadgeTone::Danger),
            };
            badge_pill(
                look,
                format!("{}: {status_label}", outcome.subsystem.display_name()),
                tone,
            )
        }));

    row()
        .key("about-reload-report")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(12.0)
        .gap(12.0)
        .items_center()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(8.0)
                .child(pills)
                .child(
                    text(report.summary_message())
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .wrap(),
                ),
        )
        .child(retry_btn)
}

fn reset_row(look: &KylverLook) -> El {
    let trigger = action_button(
        look,
        "about-reset-defaults".to_owned(),
        "Reset Defaults",
        Some(IconName::Trash),
        false,
        false,
        |s, _| s.arm_reset_all(),
    );
    option_row(
        look,
        RowSpec::new(
            "about-reset-defaults",
            "Reset settings to defaults",
            "Choose which setting groups to restore (theme overrides, shell.toml, keybinds.toml, or layouts.toml). Existing files are backed up first.",
        ),
        trigger,
    )
}

pub(crate) fn reset_confirmation_modal(state: &SettingsState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let surface_bg = if look.transparency.enabled {
        look.transparency.overlay_color(look.bg_overlay)
    } else {
        look.bg_overlay
    };
    let border = kit.alpha(c.bg_accent, 0.55);
    let ink = readable_accent_ink(look, card_surface(look), surface_bg, c.text_accent);
    let checklist = ResetGroup::ALL
        .into_iter()
        .map(|group| reset_group_row(state, look, group));
    let any_selected = state.reset_selection.any_selected();

    let dialog = col()
        .key("about-reset-dialog")
        .role("alertdialog")
        .label("Reset settings to defaults")
        .w_full()
        .max_w(500.0)
        .padding(20.0)
        .gap(14.0)
        .radius(look.round(12.0))
        .fill(surface_bg)
        .border(1.0, border)
        .modal_tx(false, |s: &mut SettingsState, _| s.cancel_reset_all())
        .child(reset_modal_header(look, ink))
        .child(
            text(
                "Select which setting groups to restore. Existing selected config files are copied to a timestamped backup directory before defaults are written.",
            )
            .font(row_desc_font(look))
            .color(c.text_muted)
            .wrap(),
        )
        .child(
            col()
                .key("about-reset-checklist")
                .w_full()
                .gap(6.0)
                .children(checklist),
        )
        .child(
            text("Display calibration (hdr.toml, monitors.toml) is not modified.")
                .font(row_desc_font(look))
                .color(c.text_muted)
                .wrap(),
        )
        .child(reset_modal_actions(look, any_selected));

    el().key("about-reset-modal-overlay")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .padding(24.0)
        .fill(look.fill.panel_scrim)
        .child(kit.elevate(dialog, &kit.elevation.overlay))
}

fn reset_modal_header(look: &KylverLook, ink: rune::Color) -> El {
    row()
        .w_full()
        .gap(12.0)
        .items_center()
        .child(look.icon_el(IconName::Warning, 20.0, ink))
        .child(
            text("Reset settings to defaults")
                .font(row_title_font(look))
                .color(ink)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .wrap(),
        )
}

fn reset_group_row(state: &SettingsState, look: &KylverLook, group: ResetGroup) -> El {
    let c = &look.kit.c;
    let checked = state.reset_selection.is_selected(group);
    let (box_fill, box_border) = if checked {
        (c.bg_accent, c.bg_accent)
    } else {
        (look.fill.muted, control_border(look))
    };
    let checkbox = el()
        .size(18.0, 18.0)
        .center()
        .radius(look.round(5.0))
        .fill(box_fill)
        .border(1.0, box_border)
        .a11y_hidden()
        .children(checked.then(|| look.icon_el(IconName::Check, 12.0, c.text_inverse)));

    row()
        .key(format!("about-reset-group-{}", group.key()))
        .role("checkbox")
        .checked(checked)
        .label(group.label().to_owned())
        .description(group.description().to_owned())
        .w_full()
        .px(12.0)
        .py(9.0)
        .gap(12.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(card_surface(look))
        .border(1.0, panel_border(look))
        .hover(c.hover)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut SettingsState| s.toggle_reset_group(group))
        .child(checkbox)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .a11y_hidden()
                .child(
                    text(group.label().to_owned())
                        .font(row_title_font(look))
                        .color(c.text_base)
                        .wrap(),
                )
                .child(
                    text(group.description().to_owned())
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .wrap(),
                ),
        )
}

fn reset_modal_actions(look: &KylverLook, any_selected: bool) -> El {
    row()
        .w_full()
        .pt(2.0)
        .gap(8.0)
        .items_center()
        .child(el().grow(1.0))
        .child(action_button(
            look,
            "about-reset-cancel".to_owned(),
            "Cancel",
            None,
            false,
            false,
            |s, _| s.cancel_reset_all(),
        ))
        .child(danger_action_button(
            look,
            "about-reset-confirm".to_owned(),
            "Confirm Reset",
            Some(IconName::Trash),
            !any_selected,
            |s, _| s.confirm_reset_all_defaults(),
        ))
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
