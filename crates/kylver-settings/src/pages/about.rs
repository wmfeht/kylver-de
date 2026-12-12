//! Page 8: About & Diagnostics — identity card, live extension & runtime diagnostics,
//! configuration paths with 1-click editor handoff, open shortcuts reference, and maintenance
//! controls (`Reload All` and two-step `Reset Defaults`).

use std::path::PathBuf;

use kylver_kit::{IconName, KylverLook};
use kylver_services::EditorTarget;
use rune::{El, col, el, row, text};

use crate::controls::{
    BadgeTone, RowSpec, action_button, badge_pill, control_border, danger_action_button,
    group_card, icon_button, middle_truncate, mono_font, option_row, page_title_font,
    row_desc_font, section_heading,
};
use crate::host::ExtensionHealth;
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the About & Diagnostics page.
pub const SEARCH_KEYWORDS: &str = "about diagnostics version kylver smithay vulkan wgpu rune memfd luau extensions active disabled errors paths theme.toml themes shell.toml keybinds.toml layouts.toml pins.toml workflows layouts decorations shortcut kylverctl reload all reset defaults maintenance";

/// Returns `true` if `needle` (already lowercased) matches any entry on this page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    let version = env!("CARGO_PKG_VERSION");
    if version.contains(needle) {
        return true;
    }
    let d = &state.diagnostics;
    [
        &d.theme_path,
        &d.themes_dir,
        &d.shell_config_path,
        &d.keybinds_path,
        &d.layouts_config_path,
        &d.pins_path,
        &d.workflows_dir,
        &d.layouts_dir,
        &d.decorations_dir,
        &d.extensions_dir,
    ]
    .iter()
    .any(|p| p.to_string_lossy().to_ascii_lowercase().contains(needle))
}

/// Builds all visible About & Diagnostics page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    let mut out = Vec::new();
    let mut first = true;

    if let Some(card) = identity_card(look, &matches) {
        out.push(card);
        first = false;
    }

    if let Some(card) = diagnostics_section(state, look, &matches) {
        out.push(section_heading(look, "EXTENSION DIAGNOSTICS", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = config_paths_section(state, look, &needle, &matches) {
        out.push(section_heading(look, "CONFIGURATION PATHS", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = maintenance_section(state, look, &matches) {
        out.push(section_heading(look, "MAINTENANCE", first));
        out.push(card);
    }

    out
}

fn identity_card(look: &KylverLook, matches: &impl Fn(&str) -> bool) -> Option<El> {
    let version = env!("CARGO_PKG_VERSION");
    let keywords = format!(
        "about kylver desktop settings version {version} smithay vulkan wgpu rune memfd bridge luau vm"
    );
    if !matches(&keywords) {
        return None;
    }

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
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();

    if matches("extension diagnostics installed luau active disabled errors health") {
        let mut active = 0usize;
        let mut disabled = 0usize;
        let mut errors = 0usize;
        for ext in &state.extensions {
            match &ext.health {
                ExtensionHealth::Active => active += 1,
                ExtensionHealth::Disabled => disabled += 1,
                ExtensionHealth::Error(_) => errors += 1,
            }
        }

        let error_tone = if errors > 0 {
            BadgeTone::Danger
        } else {
            BadgeTone::Muted
        };

        let pills = row()
            .gap(8.0)
            .items_center()
            .child(badge_pill(
                look,
                format!("{active} active"),
                BadgeTone::Accent,
            ))
            .child(badge_pill(
                look,
                format!("{disabled} disabled"),
                BadgeTone::Muted,
            ))
            .child(badge_pill(look, format!("{errors} errors"), error_tone));

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "about-extension-health",
                "Installed Luau extensions",
                "Live health summary across all discovered bundled and user shell extensions.",
            ),
            pills,
        )));
    }

    if matches(
        "runtime diagnostics compositor ipc notification daemon dbus status active offline standby dnd",
    ) {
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

        let pills = row()
            .gap(8.0)
            .items_center()
            .child(badge_pill(look, comp_label, comp_tone))
            .child(badge_pill(look, notif_label, notif_tone));

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "about-runtime-services",
                "Desktop services",
                "Connection state for the kylver compositor IPC and org.freedesktop.Notifications daemon.",
            ),
            pills,
        )));
    }

    group_card(look, rows)
}

fn config_paths_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let diag = &state.diagnostics;
    let c = &look.kit.c;

    let entries: [(&str, &str, &str, PathBuf, bool); 10] = [
        (
            "about-path-theme",
            "theme.toml",
            "Active theme preset and sparse visual token overrides.",
            diag.theme_path.clone(),
            false,
        ),
        (
            "about-path-themes-dir",
            "themes/",
            "Custom user theme files loaded into the Theme Library.",
            diag.themes_dir.clone(),
            true,
        ),
        (
            "about-path-shell",
            "shell.toml",
            "Bar, launcher, notifications, idle, editor, and extension settings.",
            diag.shell_config_path.clone(),
            false,
        ),
        (
            "about-path-keybinds",
            "keybinds.toml",
            "Declarative keybind chord overrides and window resize step.",
            diag.keybinds_path.clone(),
            false,
        ),
        (
            "about-path-layouts-config",
            "layouts.toml",
            "Persisted per-workspace window layout selections.",
            diag.layouts_config_path.clone(),
            false,
        ),
        (
            "about-path-pins",
            "pins.toml",
            "Pinned applications and shortcuts shown in the Launcher.",
            diag.pins_path.clone(),
            false,
        ),
        (
            "about-path-workflows",
            "workflows/",
            "User overrides for programmatic Luau keybind and session workflows.",
            diag.workflows_dir.clone(),
            true,
        ),
        (
            "about-path-layouts",
            "layouts/",
            "Custom or overridden Luau window tiling layout plugins.",
            diag.layouts_dir.clone(),
            true,
        ),
        (
            "about-path-decorations",
            "decorations/",
            "Custom or overridden Luau server-side window decoration packs.",
            diag.decorations_dir.clone(),
            true,
        ),
        (
            "about-path-extensions",
            "extensions/",
            "User-installed and overridden Luau shell extensions.",
            diag.extensions_dir.clone(),
            true,
        ),
    ];

    let mut rows = Vec::new();
    for (key, label, desc, path, is_dir) in entries {
        let path_str = path.display().to_string();
        let row_matches = matches("configuration paths config files directories open editor")
            || label.to_ascii_lowercase().contains(needle)
            || desc.to_ascii_lowercase().contains(needle)
            || path_str.to_ascii_lowercase().contains(needle);
        if !row_matches {
            continue;
        }

        let target = if is_dir {
            EditorTarget::Directory(path)
        } else {
            EditorTarget::File(path)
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
                text(middle_truncate(&path_str, 40))
                    .font(mono_font(look))
                    .color(c.text_muted),
            )
            .child(open_btn);

        rows.push(Some(option_row(
            look,
            RowSpec::new(key, label, desc),
            controls,
        )));
    }

    if matches("shortcuts open settings ctrl comma mod comma kylverctl cli") {
        let pills = row()
            .gap(6.0)
            .items_center()
            .child(keycap_pill(look, "Ctrl ,"))
            .child(keycap_pill(look, "Mod ,"));

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "about-open-shortcuts",
                "Open Settings shortcut",
                "Press Ctrl+, in the Start Menu, Mod+, anywhere on the desktop, or run `kylverctl settings [page]`.",
            ),
            pills,
        )));
    }

    group_card(look, rows)
}

fn maintenance_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();

    if matches("maintenance reload all theme shell keybinds extensions decorations workflows") {
        let reload_btn = action_button(
            look,
            "about-reload-all".to_owned(),
            "Reload All",
            Some(IconName::Refresh),
            true,
            false,
            |s, _| s.reload_all(),
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "about-reload-all",
                "Reload desktop configuration",
                "Reload theme.toml, shell.toml, keybinds.toml, decorations, workflows, and Luau extensions.",
            ),
            reload_btn,
        )));
    }

    if matches("maintenance reset defaults factory restore confirm cancel") {
        let controls = if state.confirm_reset_all {
            row()
                .gap(8.0)
                .items_center()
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
                    false,
                    |s, _| s.confirm_reset_all_defaults(),
                ))
        } else {
            action_button(
                look,
                "about-reset-defaults".to_owned(),
                "Reset Defaults",
                Some(IconName::Trash),
                false,
                false,
                |s, _| s.arm_reset_all(),
            )
        };

        let desc = if state.confirm_reset_all {
            "Confirm resetting theme overrides, shell.toml, and keybinds.toml back to defaults."
        } else {
            "Restore theme overrides, shell.toml, and keybinds.toml to factory defaults (requires confirmation)."
        };

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "about-reset-defaults",
                "Reset all settings to defaults",
                desc,
            ),
            controls,
        )));
    }

    group_card(look, rows)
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
