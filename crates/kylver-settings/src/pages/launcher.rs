//! Page 3: Launcher — StartMenu vs Omacast layout, PinnedLayout, open windows, max recent files,
//! automatic/custom top inset, `pins.toml` management, and provider reload.

use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_services::{LauncherLayout, MAX_RECENT_LIMIT, PinnedLayout};
use rune::{El, Tx, col, row, text};

use crate::controls::{
    BadgeTone, PickHandler, Range, RowSpec, action_button, badge_pill, body_font, group_card,
    icon_button, keyed_number_stepper, option_row, row_desc_font, section_heading,
    segmented_toggles, switch_row,
};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the Launcher page.
pub const SEARCH_KEYWORDS: &str = "launcher startmenu omacast dialog layout pinned tiles list open windows recent files max top inset auto custom pixels pins.toml unpin reload providers apps desktop";

/// Returns `true` if `needle` (already lowercased) matches any setting or pinned item on this page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    state.pinned_items.iter().any(|item| {
        item.id.to_ascii_lowercase().contains(needle)
            || item.label.to_ascii_lowercase().contains(needle)
    })
}

/// Builds all visible Launcher page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    let mut out = Vec::new();
    let mut first = true;

    if let Some(card) = layout_section(state, look, &matches) {
        out.push(section_heading(
            look,
            "LAUNCHER LAYOUT & POSITIONING",
            first,
        ));
        first = false;
        out.push(card);
    }

    if let Some(card) = pinned_items_section(state, look, &needle) {
        out.push(section_heading(look, "PINNED ITEMS (pins.toml)", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = sources_section(look, &matches) {
        out.push(section_heading(look, "MENU SOURCES", first));
        out.push(card);
    }

    out
}

fn layout_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();
    let cfg = &state.shell_config.launcher;

    if matches("launcher style layout startmenu omacast dialog centered top-left") {
        let current = cfg.layout;
        let control = segmented_toggles(
            look,
            "settings-launcher-mode",
            vec![
                (
                    "StartMenu",
                    current == LauncherLayout::StartMenu,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_launcher_layout(LauncherLayout::StartMenu);
                    }) as PickHandler,
                ),
                (
                    "Omacast",
                    current == LauncherLayout::Omacast,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_launcher_layout(LauncherLayout::Omacast);
                    }),
                ),
            ],
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "launcher-layout",
                "Launcher style",
                "Anchor StartMenu below the top-left bar icon or center the wider Omacast command palette.",
            ),
            control,
        )));
    }

    if matches("launcher pinned items display tiles grid list") {
        let current = cfg.pinned_layout;
        let control = segmented_toggles(
            look,
            "settings-launcher-pinned-layout",
            vec![
                (
                    "Tiles",
                    current == PinnedLayout::Tiles,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_pinned_layout(PinnedLayout::Tiles);
                    }) as PickHandler,
                ),
                (
                    "List",
                    current == PinnedLayout::List,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_pinned_layout(PinnedLayout::List);
                    }),
                ),
            ],
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "launcher-pinned-layout",
                "Pinned items display",
                "Render pinned apps and shortcuts as a compact tile grid or single-column vertical list.",
            ),
            control,
        )));
    }

    if matches("launcher show open windows search switch") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "launcher-show-open-windows",
                "Show open windows",
                "Include live compositor windows in launcher search results for fast window switching.",
            ),
            cfg.show_open_windows,
            |s, on, _| {
                s.update_shell_config(|shell| shell.launcher.show_open_windows = on);
            },
        )));
    }

    if matches("launcher max recent files history count") {
        let ctrl = keyed_number_stepper(
            look,
            "launcher-max-recent".to_owned(),
            "Max recent files".to_owned(),
            cfg.max_recent as f64,
            Range::new(0.0, MAX_RECENT_LIMIT as f64, 1.0),
            "",
            false,
            |s, v, _| {
                let count = (v.round().max(0.0) as usize).min(MAX_RECENT_LIMIT);
                s.update_shell_config(|shell| shell.launcher.max_recent = count);
            },
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "launcher-max-recent",
                "Max recent files",
                "Maximum recently used files indexed from recently-used.xbel (0–50).",
            ),
            ctrl,
        )));
    }

    if matches("launcher automatic top inset bar height") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "launcher-top-inset-auto",
                "Automatic top inset from bar",
                "Compute launcher top clearance automatically from the active status bar height.",
            ),
            cfg.top_inset_auto,
            |s, auto, _| {
                s.update_shell_config(|shell| shell.launcher.top_inset_auto = auto);
            },
        )));
    }

    if matches("launcher custom top inset pixels offset margin") {
        let disabled = cfg.top_inset_auto;
        let control = keyed_number_stepper(
            look,
            "launcher-top-inset-px".to_owned(),
            "Custom top inset".to_owned(),
            f64::from(cfg.top_inset_px),
            Range::new(0.0, 120.0, 1.0),
            "px",
            disabled,
            |s, v, _| {
                s.update_shell_config(|shell| {
                    shell.launcher.top_inset_auto = false;
                    shell.launcher.top_inset_px = v.clamp(0.0, 120.0) as f32;
                });
            },
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "launcher-top-inset-custom",
                "Custom top inset",
                "Manual vertical clearance below the top monitor edge when Auto inset is off (0–120 px).",
            )
            .indented()
            .disabled(disabled),
            control,
        )));
    }

    group_card(look, rows)
}

fn pinned_items_section(state: &SettingsState, look: &KylverLook, needle: &str) -> Option<El> {
    let generic_match =
        needle.is_empty() || "pinned items pins.toml unpin shortcuts apps".contains(needle);
    let matching: Vec<_> = state
        .pinned_items
        .iter()
        .filter(|item| {
            generic_match
                || item.id.to_ascii_lowercase().contains(needle)
                || item.label.to_ascii_lowercase().contains(needle)
        })
        .collect();

    if !generic_match && matching.is_empty() {
        return None;
    }

    let c = &look.kit.c;
    let mut rows: Vec<Option<El>> = Vec::new();

    if matching.is_empty() {
        rows.push(Some(
            row().w_full().px(18.0).py(14.0).child(
                text("No pinned items yet. Right-click any app in Start Menu to pin it.")
                    .font(row_desc_font(look))
                    .color(c.text_muted),
            ),
        ));
    } else {
        for (idx, item) in matching.iter().enumerate() {
            let id = item.id.clone();
            let label = item.label.clone();
            let id_unpin = id.clone();
            let shortcut_badge = (idx < 10).then(|| {
                let digit = if idx == 9 {
                    "Alt+0".to_owned()
                } else {
                    format!("Alt+{}", idx + 1)
                };
                badge_pill(look, digit, BadgeTone::Muted)
            });

            let mut item_row = row()
                .key(format!("launcher-pin-{idx}-{id}"))
                .w_full()
                .px(18.0)
                .py(11.0)
                .gap(10.0)
                .items_center()
                .child(look.icon_el(IconName::Pin, 14.0, c.icon_accent))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(text(label.clone()).font(body_font(look)).color(c.text_base))
                        .child(text(id).font(row_desc_font(look)).color(c.text_muted)),
                );
            if let Some(badge) = shortcut_badge {
                item_row = item_row.child(badge);
            }
            item_row = item_row.child(icon_button(
                look,
                format!("launcher-unpin-{idx}"),
                format!("Unpin {label}"),
                IconName::Close,
                false,
                move |s, _| s.unpin_launcher_item(&id_unpin),
            ));
            rows.push(Some(item_row));
        }
    }

    group_card(look, rows)
}

fn sources_section(look: &KylverLook, matches: &impl Fn(&str) -> bool) -> Option<El> {
    if !matches("reload providers desktop apps pins recent xbel refresh") {
        return None;
    }
    let btn = action_button(
        look,
        "launcher-reload-providers".to_owned(),
        "Reload providers",
        Some(IconName::Refresh),
        true,
        false,
        |s, _| s.reload_launcher(),
    );
    group_card(
        look,
        vec![Some(option_row(
            look,
            RowSpec::new(
                "launcher-reload",
                "Reload launcher providers",
                "Re-scan .desktop applications, pins.toml, and recently-used.xbel immediately.",
            ),
            btn,
        ))],
    )
}
