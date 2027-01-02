// SPDX-License-Identifier: MIT

use std::borrow::Cow;
use std::rc::Rc;

use kylver_kit::{IconName, KylverLook, bounded_scroll_with_bar, to_rune_color};
use kylver_services::{EditorTarget, ThemeOwnership};
use kylver_tokens::{
    SemanticTokens, SurfaceEffectsOverride, WallpaperFit, WallpaperMode, format_wallpaper_label,
};
use rune::{Align, Color, Cursor, El, ScrollSpec, Tx, col, el, row, text};

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, PickHandler, RowSpec, action_button, badge_pill,
    body_font, card_surface, choice_menu, group_card, icon_button, option_row, panel_border,
    readable_body_ink, row_desc_font, row_title_font, search_field, section_heading_font,
    segmented_toggles, segmented_toggles_owned, settings_bar_look, switch_row,
};

use crate::host::{ThemeCatalogEntry, format_theme_display_name};
use crate::pages::linked::{self, LinkNav, LinkTarget};
use crate::pages::tone::tone_selector;
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, ParentDependency, SearchResult, on_off};
use crate::state::{SettingRowLink, SettingsPage, SettingsState, ThemeFilter};

const CURRENT_THEME_META: SearchMeta = SearchMeta::new(
    "current-theme",
    "Current theme",
    "Base palette for the shell, window decorations, and desktop portal.",
    "current theme active palette swatch theme.toml edit",
);
const THEME_VARIANT_META: SearchMeta = SearchMeta::new(
    "shell-theme-variant",
    "Shell theme variant",
    "Adjust the shell, Settings, and synced apps for this theme unless an app sets its own override.",
    "shell theme variant default darker lighter contrast tone settings",
);
const WALLPAPER_META: SearchMeta = SearchMeta::new(
    "desktop-wallpaper",
    "Desktop wallpaper",
    "Per-theme backdrop image, multi-monitor mode, and scaling (remembered per theme in wallpapers.toml).",
    "desktop wallpaper background image fit cover contain stretch center mode same per-monitor span output picker clear",
);
const DECORATION_META: SearchMeta = SearchMeta::new(
    "decoration-pack",
    "Window decoration pack",
    "In-compositor Luau SSD pack defining floating titlebar and tab-strip chrome.",
    "window decoration pack ssd chrome titlebar tab strip luau",
);
const SHELL_INHERIT_META: SearchMeta = SearchMeta::new(
    "shell-inherit-decorations",
    "Apply decorations to shell surfaces",
    "Use the Focused border, glow and shadow for bar widgets, panels, menus and notifications.",
    "window decoration pack inherit shell surfaces panels popups modals hud start menu notifications floating bar borders glow shadow focused",
);
const DOCK_STYLE_META: SearchMeta = SearchMeta::new(
    "dock-window-style",
    "Dock window style",
    "Choose which window style supplies the dock’s border, glow and shadow.",
    "focused at rest inactive unfocused shell decorations",
);
const DOCK_STYLES: [&str; 2] = ["Focused", "At rest"];
const DOCK_PREREQUISITE: &str =
    "Turn on “Apply decorations to shell surfaces” to use this style on the dock.";
const BAR_DECORATION_META: SearchMeta = SearchMeta::new(
    "appearance-bar-decoration-effects",
    "Bar shadow and glow",
    "Managed in Bar. Inherit drop shadow and glow effects from the Focused window style on docked and floating status bars.",
    "window styles focused bar apply decoration shadow glow effects top status bar docked floating inherit",
);
const CATALOG_META: SearchMeta = SearchMeta::new(
    "appearance-theme-library",
    "Theme library",
    "Browse preset and custom themes, palettes, dark and light colors.",
    "theme library palette colors dark light preset custom",
);

const THEME_METAS: &[SearchMeta] = &[
    CURRENT_THEME_META,
    THEME_VARIANT_META,
    WALLPAPER_META,
    DECORATION_META,
    SHELL_INHERIT_META,
    DOCK_STYLE_META,
    BAR_DECORATION_META,
];

pub(super) fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    let mut hits = Vec::new();
    if DOCK_STYLE_META.matches(query) {
        hits.push(dock_style_hit(&state.theme_snapshot.tokens));
    }
    if BAR_DECORATION_META.matches(query) {
        let summary = linked::bar_shadow_glow_summary(state);
        hits.push(SearchResult::from_spec(HitSpec {
            id: BAR_DECORATION_META.id.to_owned(),
            page: SettingsPage::Appearance,
            destination: "Appearance \u{00B7} Window decoration pack".into(),
            title: BAR_DECORATION_META.label.to_owned(),
            current_value: summary.short_value(),
            scroll_key: format!("settings-row-{}", BAR_DECORATION_META.id),
            focus_key: "appearance-open-bar-decoration".to_owned(),
        }));
    }
    hits
}

pub(super) fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    THEME_METAS.iter().any(|meta| meta.matches(query)) || catalog_matches(state, query)
}

pub(super) fn catalog_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    CATALOG_META.matches(query)
        || state
            .theme_catalog
            .iter()
            .any(|entry| query.matches_fields(&[&entry.slug, &entry.name]))
}

pub(super) fn theme_card_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let mut rows = Vec::new();
    let tokens = &state.theme_snapshot.tokens;

    if CURRENT_THEME_META.matches(query) {
        rows.push(Some(current_theme(state, look)));
    }
    if THEME_VARIANT_META.matches(query) {
        rows.push(Some(theme_variant(state, look)));
    }
    if WALLPAPER_META.matches(query) {
        rows.push(Some(wallpaper(state, look, tokens)));
    }
    if DECORATION_META.matches(query) {
        rows.push(Some(decoration(state, look, menu_layer)));
    }

    if SHELL_INHERIT_META.matches(query) || DOCK_STYLE_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            SHELL_INHERIT_META.row_spec().indented(),
            tokens.effects.shell_inherit_decorations,
            |s, on, _| {
                s.patch_effects(SurfaceEffectsOverride {
                    shell_inherit_decorations: Some(on),
                    ..SurfaceEffectsOverride::default()
                });
            },
        )));
    }

    if DOCK_STYLE_META.matches(query) {
        rows.push(Some(dock_style_row(look, tokens)));
    }

    group_card(look, rows)
}

fn dock_style_hit(tokens: &SemanticTokens) -> SearchResult {
    let enabled = tokens.effects.shell_inherit_decorations;
    let index = usize::from(tokens.effects.dock_use_at_rest);
    SearchResult::from_spec(HitSpec {
        id: DOCK_STYLE_META.id.to_owned(),
        page: SettingsPage::Appearance,
        destination: "Appearance · Window decoration pack".into(),
        title: DOCK_STYLE_META.label.to_owned(),
        current_value: DOCK_STYLES[index].to_owned(),
        scroll_key: format!("settings-row-{}", DOCK_STYLE_META.id),
        focus_key: format!("{}-{index}", DOCK_STYLE_META.id),
    })
    .with_parent(ParentDependency {
        label: SHELL_INHERIT_META.label,
        satisfied: enabled,
        state_label: on_off(enabled).into(),
        reason: DOCK_PREREQUISITE.into(),
        scroll_key: format!("settings-row-{}", SHELL_INHERIT_META.id),
        focus_key: format!("settings-switch-{}", SHELL_INHERIT_META.id),
    })
}

fn dock_style_row(look: &KylverLook, tokens: &SemanticTokens) -> El {
    let selected = usize::from(tokens.effects.dock_use_at_rest);
    let mut spec = DOCK_STYLE_META.row_spec().indented();
    if !tokens.effects.shell_inherit_decorations {
        spec.description = DOCK_PREREQUISITE;
        return option_row(
            look,
            spec,
            badge_pill(look, DOCK_STYLES[selected], BadgeTone::Muted),
        );
    }
    let choices = DOCK_STYLES
        .into_iter()
        .enumerate()
        .map(|(index, label)| {
            let pick: PickHandler = Rc::new(move |s, _| {
                s.patch_effects(SurfaceEffectsOverride {
                    dock_use_at_rest: Some(index == 1),
                    ..SurfaceEffectsOverride::default()
                });
            });
            (label, index == selected, pick)
        })
        .collect();
    let control = segmented_toggles(look, DOCK_STYLE_META.id, choices)
        .role("group")
        .label(DOCK_STYLE_META.label);
    option_row(look, spec, control)
}

pub(super) fn bar_shadow_glow_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    if !BAR_DECORATION_META.matches(query) {
        return None;
    }
    let summary = linked::bar_shadow_glow_summary(state);
    let (scroll_key, focus_key) = if summary.transparent {
        ("settings-row-bar-background", "settings-bar-background-0")
    } else {
        (
            "settings-row-bar-decoration-effects",
            "settings-switch-bar-decoration-effects",
        )
    };
    let spec = RowSpec::new(
        BAR_DECORATION_META.id,
        BAR_DECORATION_META.label,
        &summary.source,
    );
    let row_el = linked::shadow_glow_summary_row(
        look,
        spec,
        &summary,
        LinkNav {
            target: LinkTarget {
                row: SettingRowLink {
                    page: SettingsPage::Bar,
                    scroll_key,
                    focus_key,
                },
                button_key: "appearance-open-bar-decoration",
                button_label: "Open in Bar",
            },
            return_to: SettingRowLink {
                page: SettingsPage::Appearance,
                scroll_key: "settings-row-appearance-bar-decoration-effects",
                focus_key: "appearance-open-bar-decoration",
            },
        },
    );
    group_card(look, vec![Some(row_el)])
}

fn theme_variant(state: &SettingsState, look: &KylverLook) -> El {
    let slug = &state.theme_snapshot.active_preset;
    option_row(
        look,
        THEME_VARIANT_META.row_spec(),
        tone_selector(
            look,
            "appearance-theme-variant",
            state.shell_config.theme_variant(slug),
            SettingsState::set_theme_variant,
        ),
    )
}

fn current_theme(state: &SettingsState, look: &KylverLook) -> El {
    let tokens = &state.theme_snapshot.tokens;
    let active_slug = state.theme_snapshot.active_preset.clone();
    let entry = state.theme_catalog.iter().find(|e| e.slug == active_slug);
    let display_name = entry
        .map(|e| e.name.clone())
        .unwrap_or_else(|| format_theme_display_name(&active_slug));
    let ownership = entry.map_or(ThemeOwnership::Stock, |e| e.ownership);
    let cloned_from = entry.and_then(|e| e.cloned_from.as_deref());
    let subtitle = current_theme_subtitle(ownership, &display_name, cloned_from);
    let theme_path = entry
        .and_then(|e| e.path.clone())
        .unwrap_or_else(|| state.diagnostics.theme_path.clone());

    row()
        .key("settings-row-current-theme")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(18.0)
        .gap(14.0)
        .flex_wrap()
        .items_center()
        .child(current_theme_identity(
            look,
            tokens,
            (&display_name, ownership, &subtitle),
        ))
        .child(current_theme_actions(
            look,
            &active_slug,
            ownership,
            theme_path,
        ))
}

fn current_theme_subtitle(
    ownership: ThemeOwnership,
    display_name: &str,
    cloned_from: Option<&str>,
) -> String {
    match ownership {
        ThemeOwnership::Stock => {
            "Your first edit saves a complete personal copy. The original stays unchanged."
                .to_owned()
        }
        ThemeOwnership::Modified => {
            format!("You're using your copy of {display_name}. Future edits are saved here.")
        }
        ThemeOwnership::Custom => match cloned_from {
            Some(src) => format!("Your independent copy of {src} includes all bundled wallpapers."),
            None => "Your custom theme configuration.".to_owned(),
        },
    }
}

fn current_theme_identity(
    look: &KylverLook,
    tokens: &SemanticTokens,
    meta: (&str, ThemeOwnership, &str),
) -> El {
    let (display_name, ownership, subtitle) = meta;
    let c = &look.kit.c;
    let name_font = crate::controls::scaled_font(
        look,
        rune::TextStyle {
            size: 16.5,
            weight: 700.0,
            ..body_font(look)
        },
    );
    let title_row = row()
        .gap(10.0)
        .items_center()
        .flex_wrap()
        .child(
            text(display_name.to_owned())
                .font(name_font)
                .color(c.text_strong),
        )
        .child(
            text(ownership.label())
                .font(row_title_font(look))
                .color(c.text_accent),
        );

    row()
        .grow(1.0)
        .min_w(220.0)
        .gap(16.0)
        .items_center()
        .child(tokens_swatch(look, tokens, true))
        .child(
            col().grow(1.0).min_w(0.0).gap(4.0).child(title_row).child(
                text(subtitle.to_owned())
                    .font(row_desc_font(look))
                    .color(c.text_base)
                    .wrap(),
            ),
        )
}

fn current_theme_actions(
    look: &KylverLook,
    active_slug: &str,
    ownership: ThemeOwnership,
    theme_path: std::path::PathBuf,
) -> El {
    let mut actions = row().gap(8.0).items_center().flex_wrap();
    if ownership == ThemeOwnership::Modified {
        let slug_reset = active_slug.to_owned();
        actions = actions.child(action_button(
            look,
            "appearance-reset-to-stock".to_owned(),
            "Reset to stock...",
            None,
            false,
            false,
            move |s, tx| s.open_reset_stock_modal(&slug_reset, tx),
        ));
    }
    let slug_clone = active_slug.to_owned();
    actions
        .child(action_button(
            look,
            "appearance-clone-theme".to_owned(),
            "Clone theme...",
            None,
            false,
            false,
            move |s, tx| s.open_clone_theme_modal(&slug_clone, tx),
        ))
        .child(icon_button(
            look,
            "appearance-edit-theme-toml".to_owned(),
            "Open theme file",
            IconName::ExternalLink,
            false,
            move |s, _| {
                s.open_in_editor(&EditorTarget::File(theme_path.clone()));
            },
        ))
}

fn wallpaper_fit(look: &KylverLook, fit: WallpaperFit) -> El {
    segmented_toggles(
        look,
        "appearance-wallpaper-fit",
        vec![
            (
                "Cover",
                fit == WallpaperFit::Cover,
                Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                    s.set_wallpaper_fit(WallpaperFit::Cover);
                }) as PickHandler,
            ),
            (
                "Contain",
                fit == WallpaperFit::Contain,
                Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                    s.set_wallpaper_fit(WallpaperFit::Contain);
                }),
            ),
            (
                "Stretch",
                fit == WallpaperFit::Stretch,
                Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                    s.set_wallpaper_fit(WallpaperFit::Stretch);
                }),
            ),
            (
                "Center",
                fit == WallpaperFit::Center,
                Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                    s.set_wallpaper_fit(WallpaperFit::Center);
                }),
            ),
        ],
    )
}

fn wallpaper_mode_toggle(look: &KylverLook, mode: WallpaperMode) -> El {
    segmented_toggles(
        look,
        "appearance-wallpaper-mode",
        vec![
            (
                "Same",
                mode == WallpaperMode::Same,
                Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                    s.set_wallpaper_mode(WallpaperMode::Same);
                }) as PickHandler,
            ),
            (
                "Per Monitor",
                mode == WallpaperMode::PerMonitor,
                Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                    s.set_wallpaper_mode(WallpaperMode::PerMonitor);
                }),
            ),
            (
                "Span",
                mode == WallpaperMode::Span,
                Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                    s.set_wallpaper_mode(WallpaperMode::Span);
                }),
            ),
        ],
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WallpaperEditTarget {
    SharedDefault,
    Span,
    MonitorDefault,
    MonitorOverride,
    MonitorInheriting,
}

fn wallpaper_fit_label(fit: WallpaperFit) -> &'static str {
    match fit {
        WallpaperFit::Cover => "Cover",
        WallpaperFit::Contain => "Contain",
        WallpaperFit::Stretch => "Stretch",
        WallpaperFit::Center => "Center",
    }
}

fn output_has_wallpaper_override(state: &SettingsState, target: &str) -> bool {
    if let Some(source) = state
        .displays
        .outputs
        .iter()
        .find(|o| o.name == target)
        .and_then(|o| o.wallpaper_source.as_deref())
    {
        return source == "override";
    }
    let sel = kylver_tokens::MonitorSelector::by_connector(target);
    state
        .theme_snapshot
        .wallpaper_config
        .outputs
        .iter()
        .any(|e| {
            !e.path.trim().is_empty()
                && (e.monitor == sel || e.monitor.id.as_deref() == Some(target))
        })
}

fn wallpaper_edit_target(state: &SettingsState) -> WallpaperEditTarget {
    match state.theme_snapshot.wallpaper_config.mode {
        WallpaperMode::Same => WallpaperEditTarget::SharedDefault,
        WallpaperMode::Span => WallpaperEditTarget::Span,
        WallpaperMode::PerMonitor => match state.wallpaper_ui.target_output.as_deref() {
            None => WallpaperEditTarget::MonitorDefault,
            Some(target) if output_has_wallpaper_override(state, target) => {
                WallpaperEditTarget::MonitorOverride
            }
            Some(_) => WallpaperEditTarget::MonitorInheriting,
        },
    }
}

fn wallpaper_target_selector(state: &SettingsState, look: &KylverLook) -> Option<El> {
    if state.theme_snapshot.wallpaper_config.mode != WallpaperMode::PerMonitor {
        return None;
    }
    let outputs: Vec<String> = state
        .displays
        .outputs
        .iter()
        .filter(|o| o.enabled && o.mirror_of.is_none())
        .map(|o| o.name.clone())
        .collect();
    if outputs.is_empty() {
        return None;
    }
    let active_target = state.wallpaper_ui.target_output.as_deref();
    let mut buttons: Vec<(String, bool, PickHandler)> = Vec::with_capacity(1 + outputs.len());
    buttons.push((
        "Default".to_owned(),
        active_target.is_none(),
        Rc::new(|s: &mut SettingsState, _: &mut Tx| {
            s.set_wallpaper_target_output(None);
        }) as PickHandler,
    ));
    for name in outputs {
        let selected = active_target == Some(name.as_str());
        let target = name.clone();
        buttons.push((
            name,
            selected,
            Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                s.set_wallpaper_target_output(Some(target.clone()));
            }),
        ));
    }
    Some(segmented_toggles_owned(
        look,
        "appearance-wallpaper-target",
        buttons,
    ))
}

pub(crate) fn active_wallpaper_fit(state: &SettingsState, tokens: &SemanticTokens) -> WallpaperFit {
    let wp_cfg = &state.theme_snapshot.wallpaper_config;
    match wp_cfg.mode {
        WallpaperMode::Span => wp_cfg.span_image().map_or(tokens.wallpaper_fit, |(_, f)| f),
        WallpaperMode::PerMonitor => {
            if let Some(target) = state.wallpaper_ui.target_output.as_deref() {
                if let Some(fit) = state
                    .displays
                    .outputs
                    .iter()
                    .find(|o| o.name == target)
                    .and_then(|o| o.wallpaper_fit)
                {
                    return fit;
                }
                let sel = kylver_tokens::MonitorSelector::by_connector(target);
                if let Some(entry) = wp_cfg
                    .outputs
                    .iter()
                    .find(|e| e.monitor == sel || e.monitor.id.as_deref() == Some(target))
                {
                    return entry.fit;
                }
            }
            wp_cfg
                .default_image()
                .map_or(tokens.wallpaper_fit, |(_, f)| f)
        }
        WallpaperMode::Same => wp_cfg
            .default_image()
            .map_or(tokens.wallpaper_fit, |(_, f)| f),
    }
}

pub(crate) fn active_wallpaper_path<'a>(
    state: &'a SettingsState,
    tokens: &'a SemanticTokens,
) -> Option<&'a str> {
    let wp_cfg = &state.theme_snapshot.wallpaper_config;
    match wp_cfg.mode {
        WallpaperMode::Span => wp_cfg
            .span_image()
            .map(|(p, _)| p)
            .or(tokens.wallpaper.as_deref()),
        WallpaperMode::PerMonitor => state
            .wallpaper_ui
            .target_output
            .as_deref()
            .and_then(|target| {
                let sel = kylver_tokens::MonitorSelector::by_connector(target);
                state
                    .displays
                    .outputs
                    .iter()
                    .find(|o| o.name == target)
                    .and_then(|o| o.wallpaper.as_deref())
                    .or_else(|| {
                        wp_cfg
                            .outputs
                            .iter()
                            .find(|e| e.monitor == sel || e.monitor.id.as_deref() == Some(target))
                            .map(|e| e.path.as_str())
                    })
            })
            .or(tokens.wallpaper.as_deref()),
        WallpaperMode::Same => tokens.wallpaper.as_deref(),
    }
}

#[cfg(test)]
fn active_wallpaper_label(state: &SettingsState, tokens: &SemanticTokens) -> String {
    active_wallpaper_path(state, tokens)
        .map(|p| format_wallpaper_label(std::path::Path::new(p)))
        .unwrap_or_else(|| "Solid theme backdrop".to_owned())
}

fn wallpaper_status_badge(look: &KylverLook, target: WallpaperEditTarget) -> Option<El> {
    match target {
        WallpaperEditTarget::MonitorDefault => {
            Some(badge_pill(look, "Shared default", BadgeTone::Muted))
        }
        WallpaperEditTarget::MonitorOverride => {
            Some(badge_pill(look, "Custom override", BadgeTone::Accent))
        }
        WallpaperEditTarget::MonitorInheriting => {
            Some(badge_pill(look, "Uses default", BadgeTone::Muted))
        }
        WallpaperEditTarget::SharedDefault | WallpaperEditTarget::Span => None,
    }
}

fn wallpaper_clear_spec(
    state: &SettingsState,
    tokens: &SemanticTokens,
    target: WallpaperEditTarget,
) -> (&'static str, bool) {
    let wp_cfg = &state.theme_snapshot.wallpaper_config;
    match target {
        WallpaperEditTarget::MonitorInheriting => ("Use default", true),
        WallpaperEditTarget::MonitorOverride => ("Use default", false),
        WallpaperEditTarget::MonitorDefault => (
            "Clear",
            tokens.wallpaper.is_none() && wp_cfg.default_image().is_none(),
        ),
        WallpaperEditTarget::SharedDefault | WallpaperEditTarget::Span => (
            "Clear",
            tokens.wallpaper.is_none() && wp_cfg.span.is_none() && wp_cfg.outputs.is_empty(),
        ),
    }
}

fn wallpaper_fit_controls(
    look: &KylverLook,
    target: WallpaperEditTarget,
    fit: WallpaperFit,
    has_image: bool,
) -> El {
    if target != WallpaperEditTarget::MonitorInheriting {
        return wallpaper_fit(look, fit);
    }
    let summary = if has_image {
        format!("{} fit from default", wallpaper_fit_label(fit))
    } else {
        "Set a wallpaper to customize this display".to_owned()
    };
    row()
        .gap(8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center()
        .child(
            text(summary)
                .font(row_desc_font(look))
                .color(look.kit.c.text_muted),
        )
        .child(action_button(
            look,
            "appearance-wallpaper-customize".to_owned(),
            "Customize this display",
            None,
            false,
            !has_image,
            |s, _| s.customize_wallpaper_output(),
        ))
}

fn wallpaper(state: &SettingsState, look: &KylverLook, tokens: &SemanticTokens) -> El {
    let wp_cfg = &state.theme_snapshot.wallpaper_config;
    let wp_path = active_wallpaper_path(state, tokens);
    let wp_label = wp_path
        .map(|p| format_wallpaper_label(std::path::Path::new(p)))
        .unwrap_or_else(|| "Solid theme backdrop".to_owned());
    let wp_is_hdr = wp_path.is_some_and(|p| state.is_cached_wallpaper_hdr(p));
    let target = wallpaper_edit_target(state);
    let active_fit = active_wallpaper_fit(state, tokens);
    let (clear_label, clear_disabled) = wallpaper_clear_spec(state, tokens, target);
    let mode_strip = wallpaper_mode_toggle(look, wp_cfg.mode);
    let fit_controls = wallpaper_fit_controls(look, target, active_fit, wp_path.is_some());
    let mut header_row = row()
        .gap(8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center()
        .child(badge_pill(look, wp_label, BadgeTone::Muted));
    if wp_is_hdr {
        header_row = header_row.child(badge_pill(look, "HDR", BadgeTone::Accent));
    }
    if let Some(status_badge) = wallpaper_status_badge(look, target) {
        header_row = header_row.child(status_badge);
    }
    header_row = header_row
        .child(action_button(
            look,
            "appearance-wallpaper-picker".to_owned(),
            "Open Picker",
            Some(IconName::Image),
            false,
            false,
            |s, _| s.open_wallpaper_picker(),
        ))
        .child(action_button(
            look,
            "appearance-wallpaper-clear".to_owned(),
            clear_label,
            Some(IconName::Trash),
            false,
            clear_disabled,
            |s, _| s.clear_wallpaper(),
        ));
    let mut controls = col()
        .gap(8.0)
        .min_w(0.0)
        .max_w_full()
        .items_end()
        .child(header_row)
        .child(mode_strip);
    if let Some(target_strip) = wallpaper_target_selector(state, look) {
        controls = controls.child(target_strip);
    }
    controls = controls.child(fit_controls);

    option_row(look, WALLPAPER_META.row_spec(), controls)
}

fn decoration(state: &SettingsState, look: &KylverLook, menu_layer: &mut Vec<El>) -> El {
    let tokens = &state.theme_snapshot.tokens;
    let active_id = tokens.decoration.as_str();
    let active_pack = state.decorations.iter().find(|d| d.id == active_id);
    let current_label = active_pack
        .map(|d| d.name.clone())
        .unwrap_or_else(|| format_theme_display_name(active_id));

    let options: Vec<ChoiceOption> = state
        .decorations
        .iter()
        .map(|pack| {
            let id = pack.id.clone();
            ChoiceOption::new(
                format!("{} ({})", pack.name, pack.id),
                pack.id == active_id,
                move |s, _| s.set_decoration(&id),
            )
        })
        .collect();

    let picker = choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Borrowed("appearance-decoration-pack"),
            title: Cow::Borrowed("Window decoration pack"),
            current: current_label,
            disabled: options.is_empty(),
            options,
        },
        menu_layer,
    );

    let edit_target = active_pack.map(|p| p.editor_target.clone());
    let control = row()
        .gap(8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center()
        .child(picker)
        .child(icon_button(
            look,
            "appearance-edit-decoration".to_owned(),
            "Edit decoration.luau",
            IconName::Code,
            edit_target.is_none(),
            move |s, _| {
                if let Some(target) = &edit_target {
                    s.open_in_editor(target);
                }
            },
        ))
        .child(manage_decorations_link(look));

    option_row(look, DECORATION_META.row_spec(), control)
}

fn manage_decorations_link(look: &KylverLook) -> El {
    action_button(
        look,
        "appearance-open-extensions".to_owned(),
        "Manage in Extensions",
        Some(IconName::ArrowRight),
        false,
        false,
        |s, tx| {
            s.open_setting_row(
                SettingRowLink {
                    page: SettingsPage::Extensions,
                    scroll_key: "settings-row-extensions-window-decorations",
                    focus_key: "extensions-edit-active-decoration",
                },
                tx,
            );
        },
    )
}

pub(super) fn theme_library_section(state: &SettingsState, look: &KylverLook) -> El {
    let toolbar = library_toolbar(state, look);
    let list_body = library_list(state, look);
    let radius = look.round(10.0);
    let viewport = col()
        .key("settings-theme-catalog-scroll")
        .w_full()
        .max_h(296.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_scroll_offset(state.theme_bar.watch())
        .child(list_body);
    let scroller = bounded_scroll_with_bar::<SettingsState>(
        viewport,
        &state.theme_bar,
        "settings-theme-catalog-scrollbar",
        "settings-theme-catalog-scroll",
        settings_bar_look(look, 3.0, 6.0),
    )
    .radius(radius)
    .clip_soft(radius)
    .fill(card_surface(look))
    .border(1.0, panel_border(look));

    col()
        .w_full()
        .pt(20.0)
        .gap(10.0)
        .child(toolbar)
        .child(scroller)
}

fn library_toolbar(state: &SettingsState, look: &KylverLook) -> El {
    let filter = state.theme_filter;

    row()
        .w_full()
        .gap(look.space.md)
        .items_center()
        .child(
            text("THEME LIBRARY")
                .font(section_heading_font(look))
                .color(look.kit.c.text_muted)
                .grow(1.0),
        )
        .child(search_field(
            state,
            look,
            "settings-theme-search",
            "Search themes",
            |s| &s.theme_query,
            |s| &mut s.theme_query,
            Some(190.0),
        ))
        .child(segmented_toggles(
            look,
            "settings-theme-filter",
            vec![
                (
                    "All",
                    filter == ThemeFilter::All,
                    Rc::new(|s: &mut SettingsState, _| s.theme_filter = ThemeFilter::All),
                ),
                (
                    "Light",
                    filter == ThemeFilter::Light,
                    Rc::new(|s: &mut SettingsState, _| s.theme_filter = ThemeFilter::Light),
                ),
                (
                    "Dark",
                    filter == ThemeFilter::Dark,
                    Rc::new(|s: &mut SettingsState, _| s.theme_filter = ThemeFilter::Dark),
                ),
            ],
        ))
}

fn library_list(state: &SettingsState, look: &KylverLook) -> El {
    let active_slug = state.theme_snapshot.active_preset.as_str();
    let query = state.theme_query.text.trim().to_ascii_lowercase();
    let filter = state.theme_filter;

    let divider = look
        .kit
        .alpha(look.kit.c.std_border, look.kit.c.std_border.a * 0.45);
    let matching: Vec<&ThemeCatalogEntry> = state
        .theme_catalog
        .iter()
        .filter(|entry| theme_matches(entry, filter, &query))
        .collect();

    if matching.is_empty() {
        col()
            .key("settings-theme-catalog-empty")
            .w_full()
            .px(look.space.lg)
            .py(look.space.xl)
            .items_center()
            .child(
                text("No matching themes")
                    .font(body_font(look))
                    .color(look.kit.c.text_muted)
                    .align(Align::Center),
            )
    } else {
        let mut inner = col().w_full().min_w(0.0).pb(look.space.xs);
        for (idx, entry) in matching.into_iter().enumerate() {
            let selected = entry.slug == active_slug;
            let card = theme_card(look, entry, selected);
            if idx == 0 {
                inner = inner.child(card);
            } else {
                inner = inner.child(
                    col()
                        .w_full()
                        .min_w(0.0)
                        .border_sides([1.0, 0.0, 0.0, 0.0], divider)
                        .child(card),
                );
            }
        }
        inner
    }
}

fn theme_matches(entry: &ThemeCatalogEntry, filter: ThemeFilter, query: &str) -> bool {
    let mode_ok = match filter {
        ThemeFilter::All => true,
        ThemeFilter::Light => entry.is_light,
        ThemeFilter::Dark => !entry.is_light,
    };
    let name_ok = query.is_empty()
        || entry.name.to_ascii_lowercase().contains(query)
        || entry.slug.to_ascii_lowercase().contains(query);
    mode_ok && name_ok
}

fn theme_card(look: &KylverLook, entry: &ThemeCatalogEntry, selected: bool) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let slug = entry.slug.clone();
    let fill = if selected {
        kit.alpha(c.bg_accent, 0.10)
    } else {
        Color::TRANSPARENT
    };

    let tone_label = if entry.is_light { "Light" } else { "Dark" };
    row()
        .key(format!("settings-theme-card-{}", entry.slug))
        .role("button")
        .label(format!(
            "{}, {}, {tone_label}",
            entry.name,
            entry.ownership.label()
        ))
        .checked(selected)
        .w_full()
        .px(18.0)
        .py(13.0)
        .gap(16.0)
        .items_center()
        .fill(fill)
        .hover(kit.alpha(c.bg_accent, 0.10))
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .focus_ring(2.0, -2.0, c.border_focus)
        .focusable(true)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            s.set_theme_preset(&slug, tx);
        })
        .child(tokens_swatch(look, &entry.tokens, selected))
        .child(theme_card_title_group(look, entry, selected))
        .child(theme_card_trailing(look, entry, selected))
}

fn theme_card_title_group(look: &KylverLook, entry: &ThemeCatalogEntry, selected: bool) -> El {
    let c = &look.kit.c;
    let ownership_label = match entry.ownership {
        ThemeOwnership::Stock if selected => Some("Stock"),
        ThemeOwnership::Modified => Some("Modified"),
        ThemeOwnership::Custom => Some("Custom"),
        ThemeOwnership::Stock => None,
    };
    let mut title_group = row().grow(1.0).min_w(0.0).gap(10.0).items_center().child(
        text(entry.name.clone())
            .font(row_title_font(look))
            .color(if selected { c.text_strong } else { c.text_base })
            .a11y_hidden(),
    );
    if let Some(tag) = ownership_label {
        let preferred = if selected { c.text_base } else { c.text_muted };
        let tag_ink = readable_body_ink(look, c.bg_base, card_surface(look), preferred);
        title_group = title_group.child(
            text(tag)
                .font(row_desc_font(look))
                .color(tag_ink)
                .a11y_hidden(),
        );
    }
    title_group
}

fn theme_card_trailing(look: &KylverLook, entry: &ThemeCatalogEntry, selected: bool) -> El {
    let c = &look.kit.c;
    let kind_text = if entry.is_light { "LIGHT" } else { "DARK" };
    let mut right = row().gap(10.0).items_center();
    if entry.ownership != ThemeOwnership::Stock
        && let Some(custom_path) = entry.path.clone()
    {
        right = right.child(icon_button(
            look,
            format!("settings-theme-edit-{}", entry.slug),
            format!("Edit {}", entry.name),
            IconName::ExternalLink,
            false,
            move |s, _| s.open_theme_in_editor(&custom_path),
        ));
    }
    right = right.child(
        text(kind_text)
            .font(row_desc_font(look))
            .color(c.text_muted)
            .a11y_hidden(),
    );
    if selected {
        right = right.child(look.icon_el(IconName::Check, 14.0, c.icon_accent));
    }
    right
}

fn tokens_swatch(look: &KylverLook, tokens: &SemanticTokens, selected: bool) -> El {
    let kit = &look.kit;
    let (width, border) = if selected {
        (2.0, kit.c.border_focus)
    } else {
        (1.0, kit.alpha(kit.c.std_border, kit.c.std_border.a * 0.6))
    };
    let pill_r = look.round(999.0).min(5.0);
    let pills = [
        (to_rune_color(tokens.surface.accent), 14.0),
        (to_rune_color(tokens.text.danger), 14.0),
        (to_rune_color(tokens.text.warning), 14.0),
        (to_rune_color(tokens.text.muted), 6.0),
    ]
    .into_iter()
    .map(|(color, w)| el().size(w, 10.0).radius(pill_r).fill(color));

    row()
        .size(82.0, 30.0)
        .px(9.0)
        .gap(4.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(to_rune_color(tokens.surface.base))
        .border(width, border)
        .a11y_hidden()
        .children(pills)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_protocol::ipc::OutputSummary;
    use kylver_tokens::{MonitorSelector, OutputWallpaperEntry};

    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::state::SettingsPage;

    #[test]
    fn per_monitor_wallpaper_prefers_compositor_resolved_output_over_shadowed_entry() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Appearance);
        state.theme_snapshot.wallpaper_config.mode = WallpaperMode::PerMonitor;
        state.theme_snapshot.wallpaper_config.outputs = vec![OutputWallpaperEntry {
            monitor: MonitorSelector::by_connector("DP-1"),
            path: "/wp/shadowed-connector.png".to_owned(),
            fit: WallpaperFit::Stretch,
        }];
        state.wallpaper_ui.target_output = Some("DP-1".to_owned());
        state.displays.outputs = vec![OutputSummary {
            name: "DP-1".to_owned(),
            enabled: true,
            wallpaper: Some("/wp/resolved-edid.png".to_owned()),
            wallpaper_fit: Some(WallpaperFit::Contain),
            ..OutputSummary::default()
        }];

        let tokens = &state.theme_snapshot.tokens;
        assert_eq!(active_wallpaper_fit(&state, tokens), WallpaperFit::Contain);
        assert_eq!(active_wallpaper_label(&state, tokens), "Resolved Edid");

        state.displays.outputs[0].wallpaper = None;
        state.displays.outputs[0].wallpaper_fit = None;
        assert_eq!(active_wallpaper_fit(&state, tokens), WallpaperFit::Stretch);
        assert_eq!(active_wallpaper_label(&state, tokens), "Shadowed Connector");
    }

    #[test]
    fn wallpaper_edit_target_tracks_source_and_fallback_entries() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Appearance);

        state.theme_snapshot.wallpaper_config.mode = WallpaperMode::Same;
        assert_eq!(
            wallpaper_edit_target(&state),
            WallpaperEditTarget::SharedDefault
        );

        state.theme_snapshot.wallpaper_config.mode = WallpaperMode::Span;
        assert_eq!(wallpaper_edit_target(&state), WallpaperEditTarget::Span);

        state.theme_snapshot.wallpaper_config.mode = WallpaperMode::PerMonitor;
        state.wallpaper_ui.target_output = None;
        assert_eq!(
            wallpaper_edit_target(&state),
            WallpaperEditTarget::MonitorDefault
        );

        state.theme_snapshot.wallpaper_config.outputs = vec![OutputWallpaperEntry {
            monitor: MonitorSelector::by_connector("DP-1"),
            path: "/wp/dp1.png".to_owned(),
            fit: WallpaperFit::Stretch,
        }];
        state.displays.outputs = vec![
            OutputSummary {
                name: "DP-1".to_owned(),
                enabled: true,
                wallpaper_source: Some("fallback".to_owned()),
                ..OutputSummary::default()
            },
            OutputSummary {
                name: "DP-2".to_owned(),
                enabled: true,
                wallpaper_source: None,
                ..OutputSummary::default()
            },
        ];

        state.wallpaper_ui.target_output = Some("DP-1".to_owned());
        assert_eq!(
            wallpaper_edit_target(&state),
            WallpaperEditTarget::MonitorInheriting
        );

        state.displays.outputs[0].wallpaper_source = Some("override".to_owned());
        assert_eq!(
            wallpaper_edit_target(&state),
            WallpaperEditTarget::MonitorOverride
        );

        state.displays.outputs[0].wallpaper_source = None;
        assert_eq!(
            wallpaper_edit_target(&state),
            WallpaperEditTarget::MonitorOverride
        );

        state.wallpaper_ui.target_output = Some("DP-2".to_owned());
        assert_eq!(
            wallpaper_edit_target(&state),
            WallpaperEditTarget::MonitorInheriting
        );
    }

    #[test]
    fn wallpaper_hdr_cache_updates_only_on_refresh_and_tracks_hdr_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let exr_path = dir.path().join("glow.exr");
        std::fs::write(&exr_path, [0x76, 0x2f, 0x31, 0x01, 2, 0, 0, 0]).expect("write exr");
        let exr_str = exr_path.to_string_lossy().into_owned();

        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Appearance);
        assert!(!state.is_cached_wallpaper_hdr(&exr_str));

        state.theme_snapshot.tokens.wallpaper = Some(exr_str.clone());
        assert!(
            !state.is_cached_wallpaper_hdr(&exr_str),
            "render path must read cached state without probing disk"
        );
        state.refresh_wallpaper_hdr_cache();
        assert!(state.is_cached_wallpaper_hdr(&exr_str));

        state.theme_snapshot.tokens.wallpaper = Some("/missing/sdr.png".to_owned());
        state.refresh_wallpaper_hdr_cache();
        assert!(!state.is_cached_wallpaper_hdr(&exr_str));
        assert!(!state.is_cached_wallpaper_hdr("/missing/sdr.png"));
    }
}
