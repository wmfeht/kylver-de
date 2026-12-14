//! Page 1: Appearance — Theme Library with swatches & custom theme editing, wallpaper fit &
//! picker, window decoration pack, Interface & Monospace font pickers, base text size, launcher
//! layout shortcuts, corner shape, hover scrollbars, transparency/frosted glass, and effects &
//! motion.

use std::borrow::Cow;
use std::rc::Rc;

use kylver_kit::{IconName, KylverLook, bounded_scroll_with_bar, to_rune_color};
use kylver_services::{EditorTarget, LauncherLayout, PinnedLayout};
use kylver_tokens::{
    MAX_WINDOW_GAP, MotionOverride, SemanticTokens, SpaceOverride, SurfaceEffectsOverride,
    ThemeOverride, TransparencyOverride, WallpaperFit, format_wallpaper_label,
};
use rune::{Align, Color, Cursor, El, ScrollSpec, Tx, col, el, row, text};

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, OwnedSegmentChoice, PickHandler, RowSpec, action_button,
    badge_pill, body_font, card_surface, choice_menu, group_card, icon_button, number_field_el,
    option_row, panel_border, row_desc_font, row_title_font, search_field, section_heading,
    section_heading_font, segmented_toggles, segmented_toggles_owned, settings_bar_look,
    slider_field_el, switch_row,
};
use crate::font_picker::{self, FontSlot};
use crate::host::{BASE_FONT_SIZE_STOPS, ThemeCatalogEntry, format_theme_display_name};
use crate::state::{SettingsState, ThemeFilter};

const UNFOCUSED_SNAPS: &[f64] = &[1.0];
const ZERO_SNAP: &[f64] = &[0.0];

/// Searchable keywords for global settings search across the Appearance page.
pub const SEARCH_KEYWORDS: &str = "appearance theme preset custom library palette colors dark light wallpaper cover contain stretch center picker decoration pack ssd inherit shell surfaces panels popups start menu notifications floating bar decoration shadow glow text interface font monospace mono typeface family typography base size scale layout omacast startmenu pinned tiles list window spacing gaps inner gap outer gap gapless tiling margin padding shape corner roundness base radius panel border menu border scrollbar scrollbars expand width transparency translucent opacity frosted glass blur unfocused effects element glow bar glow spread drop shadow bar shadow offset backdrop dim darken scrim animations motion workspace slide gap reset theme overrides";

/// Returns `true` if `needle` (already lowercased) matches any setting or theme on this page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    state.theme_catalog.iter().any(|entry| {
        entry.slug.to_ascii_lowercase().contains(needle)
            || entry.name.to_ascii_lowercase().contains(needle)
    })
}

/// Applies inner spacing between adjacent tiled windows (`0..=64 px`) to `theme.toml`.
pub fn apply_window_inner_gap(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    let clamped = px.clamp(0.0, f64::from(MAX_WINDOW_GAP)).round() as f32;
    state.patch_space(SpaceOverride {
        inner_gap: Some(clamped),
        ..SpaceOverride::default()
    });
}

/// Applies outer spacing between tiled windows and screen edges (`0..=64 px`) to `theme.toml`.
pub fn apply_window_outer_gap(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    let clamped = px.clamp(0.0, f64::from(MAX_WINDOW_GAP)).round() as f32;
    state.patch_space(SpaceOverride {
        outer_gap: Some(clamped),
        ..SpaceOverride::default()
    });
}

/// Applies corner roundness (`0..=200%`) to `theme.toml`.
pub fn apply_roundness(state: &mut SettingsState, percent: f64, _tx: &mut Tx) {
    let mult = (percent.clamp(0.0, 200.0) / 100.0) as f32;
    state.patch_theme(ThemeOverride {
        roundness: Some(mult),
        ..ThemeOverride::default()
    });
}

/// Applies base corner radius (`0..=16 px`) to `theme.toml`.
pub fn apply_base_radius(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    let clamped = px.clamp(0.0, 16.0) as f32;
    state.patch_theme(ThemeOverride {
        base_radius: Some(clamped),
        ..ThemeOverride::default()
    });
}

/// Applies expanded scrollbar hover width (`6..=24 px`) to `shell.toml`.
pub fn apply_scrollbar_hover_width(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    let clamped = (px.round().max(6.0) as u32).clamp(6, 24);
    state.update_shell_config(|cfg| cfg.scrollbars.hover_width = clamped);
}

/// Applies background transparency percentage (`0..=100%` → `surface_opacity = 1.0 - p/100`).
pub fn apply_background_transparency(state: &mut SettingsState, percent: f64, _tx: &mut Tx) {
    let opacity = (1.0 - percent.clamp(0.0, 100.0) / 100.0) as f32;
    state.patch_transparency(TransparencyOverride {
        surface_opacity: Some(opacity),
        ..TransparencyOverride::default()
    });
}

/// Applies raised surface transparency percentage (`0..=100%` → `raised_opacity = 1.0 - p/100`).
pub fn apply_raised_transparency(state: &mut SettingsState, percent: f64, _tx: &mut Tx) {
    let opacity = (1.0 - percent.clamp(0.0, 100.0) / 100.0) as f32;
    state.patch_transparency(TransparencyOverride {
        raised_opacity: Some(opacity),
        ..TransparencyOverride::default()
    });
}

/// Applies frosted-glass backdrop blur radius (`0..=64 px`).
pub fn apply_backdrop_blur(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_transparency(TransparencyOverride {
        backdrop_blur: Some(px.clamp(0.0, 64.0) as f32),
        ..TransparencyOverride::default()
    });
}

/// Applies unfocused window transparency multiplier (`0.00..=2.00×`).
pub fn apply_unfocused_multiplier(state: &mut SettingsState, mult: f64, _tx: &mut Tx) {
    state.patch_transparency(TransparencyOverride {
        unfocused_multiplier: Some(mult.clamp(0.0, 2.0) as f32),
        ..TransparencyOverride::default()
    });
}

/// Applies accent glow blur (`0..=48 px`).
pub fn apply_glow_blur(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_effects(SurfaceEffectsOverride {
        glow_blur: Some(px.clamp(0.0, 48.0) as f32),
        ..SurfaceEffectsOverride::default()
    });
}

/// Applies accent glow spread (`-12..=24 px`).
pub fn apply_glow_spread(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_effects(SurfaceEffectsOverride {
        glow_spread: Some(px.clamp(-12.0, 24.0) as f32),
        ..SurfaceEffectsOverride::default()
    });
}

/// Applies drop shadow blur (`0..=48 px`).
pub fn apply_shadow_blur(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_effects(SurfaceEffectsOverride {
        shadow_blur: Some(px.clamp(0.0, 48.0) as f32),
        ..SurfaceEffectsOverride::default()
    });
}

/// Applies drop shadow spread (`-12..=24 px`).
pub fn apply_shadow_spread(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_effects(SurfaceEffectsOverride {
        shadow_spread: Some(px.clamp(-12.0, 24.0) as f32),
        ..SurfaceEffectsOverride::default()
    });
}

/// Applies drop shadow vertical offset (`-24..=24 px`).
pub fn apply_shadow_offset_y(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_effects(SurfaceEffectsOverride {
        shadow_offset_y: Some(px.clamp(-24.0, 24.0) as f32),
        ..SurfaceEffectsOverride::default()
    });
}

/// Applies launcher menu backdrop dimming (`0..=100%`) to `shell.toml`.
pub fn apply_menu_backdrop_dim(state: &mut SettingsState, percent: f64, _tx: &mut Tx) {
    let dim = (percent.round().clamp(0.0, 100.0)) as u8;
    state.update_shell_config(|cfg| cfg.launcher.backdrop_dim = dim);
}

/// Applies workspace slide gap (`0..=128 px`) to `theme.toml`.
pub fn apply_workspace_slide_gap(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_motion(MotionOverride {
        workspace_slide_gap: Some(px.clamp(0.0, 128.0) as f32),
        ..MotionOverride::default()
    });
}

/// Builds all visible Appearance page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    let mut out = Vec::new();
    let mut first = true;

    // ── THEME ─────────────────────────────────────────────────────────────────
    let theme_card = theme_card_section(state, look, &matches, menu_layer);
    let theme_catalog_match = matches("theme library palette colors dark light preset custom")
        || (!needle.is_empty()
            && state.theme_catalog.iter().any(|entry| {
                entry.slug.to_ascii_lowercase().contains(&needle)
                    || entry.name.to_ascii_lowercase().contains(&needle)
            }));
    let theme_lib = theme_catalog_match.then(|| theme_library_section(state, look));

    if theme_card.is_some() || theme_lib.is_some() {
        out.push(section_heading(look, "THEME", first));
        first = false;
        if let Some(card) = theme_card {
            out.push(card);
        }
        if let Some(lib) = theme_lib {
            out.push(lib);
        }
    }

    // ── TEXT ──────────────────────────────────────────────────────────────────
    if let Some(card) = text_section(state, look, &matches, menu_layer) {
        out.push(section_heading(look, "TEXT", first));
        first = false;
        out.push(card);
    }

    // ── LAYOUT ────────────────────────────────────────────────────────────────
    if let Some(card) = layout_section(state, look, &matches) {
        out.push(section_heading(look, "LAYOUT", first));
        first = false;
        out.push(card);
    }

    // ── WINDOW SPACING ────────────────────────────────────────────────────────
    if let Some(card) = window_spacing_section(state, look, &matches) {
        out.push(section_heading(look, "WINDOW SPACING", first));
        first = false;
        out.push(card);
    }

    // ── SHAPE ─────────────────────────────────────────────────────────────────
    if let Some(card) = shape_section(state, look, &matches) {
        out.push(section_heading(look, "SHAPE", first));
        first = false;
        out.push(card);
    }

    // ── SCROLLBARS ────────────────────────────────────────────────────────────
    if let Some(card) = scrollbars_section(state, look, &matches) {
        out.push(section_heading(look, "SCROLLBARS", first));
        first = false;
        out.push(card);
    }

    // ── TRANSPARENCY ──────────────────────────────────────────────────────────
    if let Some(card) = transparency_section(state, look, &matches) {
        out.push(section_heading(look, "TRANSPARENCY", first));
        first = false;
        out.push(card);
    }

    // ── EFFECTS & MOTION ──────────────────────────────────────────────────────
    if let Some(card) = effects_motion_section(state, look, &matches) {
        out.push(section_heading(look, "EFFECTS & MOTION", first));
        out.push(card);
    }

    if matches("reset theme overrides defaults preset") {
        out.push(
            row()
                .w_full()
                .pt(look.space.md)
                .justify_end()
                .child(action_button(
                    look,
                    "appearance-reset-theme-overrides".to_owned(),
                    "Reset theme overrides",
                    Some(IconName::Refresh),
                    false,
                    false,
                    |s, tx| s.reset_theme_overrides(tx),
                )),
        );
    }

    out
}

fn theme_card_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let mut rows = Vec::new();
    let tokens = &state.theme_snapshot.tokens;

    if matches("current theme active palette swatch theme.toml edit") {
        let display_name = format_theme_display_name(&state.theme_snapshot.active_preset);
        let theme_path = state.diagnostics.theme_path.clone();
        let preview = row()
            .gap(look.space.md)
            .items_center()
            .child(tokens_swatch(look, tokens, false))
            .child(
                text(display_name)
                    .font(body_font(look))
                    .color(look.kit.c.text_base),
            )
            .child(icon_button(
                look,
                "appearance-edit-theme-toml".to_owned(),
                "Edit theme.toml",
                IconName::ExternalLink,
                false,
                move |s, _| {
                    s.open_in_editor(&EditorTarget::File(theme_path.clone()));
                },
            ));
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "current-theme",
                "Current theme",
                "Active Kylver palette mirrored live to compositor SSD, shell chrome, and desktop portal.",
            ),
            preview,
        )));
    }

    if matches("desktop wallpaper background image fit cover contain stretch center picker clear") {
        let wp_label = tokens
            .wallpaper
            .as_deref()
            .map(|p| format_wallpaper_label(std::path::Path::new(p)))
            .unwrap_or_else(|| "Solid theme backdrop".to_owned());
        let has_wp = tokens.wallpaper.is_some();
        let fit = tokens.wallpaper_fit;

        let fit_strip = segmented_toggles(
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
        );

        let controls = col()
            .gap(8.0)
            .items_end()
            .child(
                row()
                    .gap(8.0)
                    .items_center()
                    .child(badge_pill(look, wp_label, BadgeTone::Muted))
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
                        "Clear",
                        Some(IconName::Trash),
                        false,
                        !has_wp,
                        |s, _| s.clear_wallpaper(),
                    )),
            )
            .child(fit_strip);

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "desktop-wallpaper",
                "Desktop wallpaper",
                "Per-theme backdrop image and scaling mode (remembered per theme in wallpapers.toml).",
            ),
            controls,
        )));
    }

    if matches("window decoration pack ssd chrome border titlebar luau") {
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
            ));

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "decoration-pack",
                "Window decoration pack",
                "In-compositor Luau SSD pack drawing window titlebars, frames, and active highlights.",
            ),
            control,
        )));
    }

    if matches(
        "window decoration pack inherit shell surfaces panels popups modals hud start menu notifications floating bar borders glow shadow",
    ) {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "shell-inherit-decorations",
                "Apply decorations to shell surfaces",
                "Inherit borders, glow, and drop shadow from the active window decoration pack on Start Menu, plugin popups, modals, HUDs, notifications, and floating bars.",
            )
            .indented(),
            tokens.effects.shell_inherit_decorations,
            |s, on, _| {
                s.patch_effects(SurfaceEffectsOverride {
                    shell_inherit_decorations: Some(on),
                    ..SurfaceEffectsOverride::default()
                });
            },
        )));
    }

    if matches(
        "window decoration pack bar drop shadow glow effects top status bar docked floating inherit",
    ) {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "appearance-bar-decoration-effects",
                "Apply decoration shadow & glow to bar",
                "Inherit drop shadow and glow effects from the active window decoration pack on docked and floating status bars.",
            )
            .indented(),
            tokens.effects.bar_decoration_effects,
            |s, on, _| {
                s.patch_effects(SurfaceEffectsOverride {
                    bar_decoration_effects: Some(on),
                    ..SurfaceEffectsOverride::default()
                });
            },
        )));
    }

    group_card(look, rows)
}

fn theme_library_section(state: &SettingsState, look: &KylverLook) -> El {
    let active_slug = state.theme_snapshot.active_preset.as_str();
    let query = state.theme_query.text.trim().to_ascii_lowercase();
    let filter = state.theme_filter;

    let toolbar = row()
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
        ));

    let divider = look
        .kit
        .alpha(look.kit.c.std_border, look.kit.c.std_border.a * 0.45);
    let matching: Vec<&ThemeCatalogEntry> = state
        .theme_catalog
        .iter()
        .filter(|entry| theme_matches(entry, filter, &query))
        .collect();

    let list_body = if matching.is_empty() {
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
    };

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
    let kind_text = if entry.is_light { "LIGHT" } else { "DARK" };
    let fill = if selected {
        kit.alpha(c.bg_accent, 0.10)
    } else {
        Color::TRANSPARENT
    };

    let mut right = row().gap(10.0).items_center();
    if entry.is_custom {
        right = right.child(badge_pill(look, "Custom", BadgeTone::Accent));
        if let Some(custom_path) = entry.path.clone() {
            right = right.child(icon_button(
                look,
                format!("settings-theme-edit-{}", entry.slug),
                format!("Edit {}", entry.name),
                IconName::ExternalLink,
                false,
                move |s, _| {
                    s.open_theme_in_editor(&custom_path);
                },
            ));
        }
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

    row()
        .key(format!("settings-theme-card-{}", entry.slug))
        .role("button")
        .label(entry.name.clone())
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
        .on_press_tx(move |s: &mut SettingsState, tx: &mut Tx| {
            s.set_theme_preset(&slug, tx);
        })
        .child(tokens_swatch(look, &entry.tokens, selected))
        .child(
            text(entry.name.clone())
                .font(row_title_font(look))
                .color(c.text_base)
                .grow(1.0)
                .a11y_hidden(),
        )
        .child(right)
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

fn text_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let mut rows = Vec::new();

    if matches("text interface sans font typeface family typography") {
        let picker = font_picker::build(state, look, FontSlot::Sans, menu_layer);
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "interface-font",
                "Interface font",
                "Proportional UI typeface for bar chrome, launcher menus, notifications, and settings.",
            ),
            picker,
        )));
    }

    if matches("text monospace mono font code typeface family typography") {
        let picker = font_picker::build(state, look, FontSlot::Mono, menu_layer);
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "mono-font",
                "Monospace font",
                "Fixed-width typeface for keycaps, numeric badges, and configuration paths.",
            ),
            picker,
        )));
    }

    if matches("text base size scale font typography pixels") {
        let current = state.theme_snapshot.tokens.typography.base_size;
        let choices: Vec<OwnedSegmentChoice> = BASE_FONT_SIZE_STOPS
            .iter()
            .map(|&stop| {
                let active = (current - stop).abs() < 0.5;
                (
                    format!("{}", stop as u32),
                    active,
                    Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                        s.set_base_font_size(stop);
                    }) as PickHandler,
                )
            })
            .collect();
        let strip = segmented_toggles_owned(look, "appearance-base-font-size", choices);
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "base-font-size",
                "Base text size",
                "Global UI typography base size in pixels (scales all headings, rows, and controls).",
            ),
            strip,
        )));
    }

    group_card(look, rows)
}

fn layout_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();

    if matches("layout omacast dialog startmenu launcher") {
        let is_omacast = state.shell_config.launcher.layout == LauncherLayout::Omacast;
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "appearance-omacast",
                "Omacast dialog",
                "Center the launcher as a wider command-palette dialog instead of a top-left Start Menu.",
            ),
            is_omacast,
            |s, on, _| {
                s.set_launcher_layout(if on {
                    LauncherLayout::Omacast
                } else {
                    LauncherLayout::StartMenu
                });
            },
        )));
    }

    if matches("layout pinned items tiles list grid") {
        let current = state.shell_config.launcher.pinned_layout;
        let strip = segmented_toggles(
            look,
            "appearance-pinned-layout",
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
                "appearance-pinned-items",
                "Pinned items",
                "Display launcher pinned shortcuts as a compact tile grid or single-column list.",
            ),
            strip,
        )));
    }

    group_card(look, rows)
}

fn window_spacing_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();

    if matches("window spacing gaps inner gap gapless tiling padding pixels layout") {
        let slider = slider_field_el(
            state,
            look,
            "appearance-window-inner-gap",
            "Inner gap",
            |s| &s.window_inner_gap,
            |s| &mut s.window_inner_gap,
            &[],
            false,
            apply_window_inner_gap,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "window-inner-gap",
                "Inner gap",
                "Spacing between adjacent tiled windows in pixels (0–64 px; 0 px for gapless tiling).",
            ),
            slider,
        )));
    }

    if matches("window spacing gaps outer gap gapless tiling margin edges pixels layout") {
        let slider = slider_field_el(
            state,
            look,
            "appearance-window-outer-gap",
            "Outer gap",
            |s| &s.window_outer_gap,
            |s| &mut s.window_outer_gap,
            &[],
            false,
            apply_window_outer_gap,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "window-outer-gap",
                "Outer gap",
                "Spacing between tiled windows and screen edges in pixels (0–64 px; 0 px for edge-to-edge tiling).",
            ),
            slider,
        )));
    }

    group_card(look, rows)
}

fn shape_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();

    if matches("shape corner roundness percent radius square") {
        let field = number_field_el(
            state,
            look,
            "appearance-roundness",
            "Corner roundness",
            |s| &s.roundness_field,
            |s| &mut s.roundness_field,
            true,
            false,
            apply_roundness,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "corner-roundness",
                "Corner roundness",
                "Parametric corner multiplier (0% produces crisp square corners across windows and chrome).",
            ),
            field,
        )));
    }

    if matches("shape base corner radius pixels") {
        let field = number_field_el(
            state,
            look,
            "appearance-base-radius",
            "Base corner radius",
            |s| &s.base_radius_field,
            |s| &mut s.base_radius_field,
            true,
            false,
            apply_base_radius,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "base-radius",
                "Base corner radius",
                "Base corner radius in pixels before parametric roundness scaling (0–16 px).",
            ),
            field,
        )));
    }

    if matches("shape panel menu border outline hairline") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "panel-border",
                "Panel & menu border",
                "Draw a subtle 1px structural border around floating shell panels, popovers, and menus.",
            ),
            state.theme_snapshot.tokens.effects.panel_border,
            |s, on, _| {
                s.patch_effects(SurfaceEffectsOverride {
                    panel_border: Some(on),
                    ..SurfaceEffectsOverride::default()
                });
            },
        )));
    }

    group_card(look, rows)
}

fn scrollbars_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();
    let expand = state.shell_config.scrollbars.expand_on_hover;

    if matches("scrollbars expand hover overlay") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "scrollbars-expand",
                "Expand scrollbars on hover",
                "Smoothly widen thin 4px overlay scrollbars when hovering or dragging the thumb.",
            ),
            expand,
            |s, on, _| {
                s.update_shell_config(|cfg| cfg.scrollbars.expand_on_hover = on);
            },
        )));
    }

    if matches("scrollbars expanded width hover pixels") {
        let slider = slider_field_el(
            state,
            look,
            "appearance-scrollbar-width",
            "Expanded scrollbar width",
            |s| &s.scrollbar_hover_width,
            |s| &mut s.scrollbar_hover_width,
            &[],
            !expand,
            apply_scrollbar_hover_width,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "scrollbars-width",
                "Expanded scrollbar width",
                "Target width in pixels when pointer hovers over a scrollable viewport (6–24 px).",
            )
            .indented()
            .disabled(!expand),
            slider,
        )));
    }

    group_card(look, rows)
}

fn transparency_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();
    let t = &state.theme_snapshot.tokens.transparency;
    let enabled = t.surface_opacity < 0.999 || t.raised_opacity < 0.999 || t.frosted_glass;

    if matches("transparency effects opacity translucent glass") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "transparency-enabled",
                "Transparency effects",
                "Enable translucent surfaces and compositor backdrop blur across panels and dialogs.",
            ),
            enabled,
            |s, on, _| s.set_transparency_enabled(on),
        )));
    }

    if matches("transparency background opacity surface percent") {
        let slider = slider_field_el(
            state,
            look,
            "appearance-bg-transparency",
            "Background transparency",
            |s| &s.bg_transparency,
            |s| &mut s.bg_transparency,
            &[],
            !enabled,
            apply_background_transparency,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "bg-transparency",
                "Background transparency",
                "Transparency percentage for primary window and panel surfaces (0% = fully opaque).",
            )
            .indented()
            .disabled(!enabled),
            slider,
        )));
    }

    if matches("transparency raised surface opacity percent") {
        let slider = slider_field_el(
            state,
            look,
            "appearance-raised-transparency",
            "Raised surface transparency",
            |s| &s.raised_transparency,
            |s| &mut s.raised_transparency,
            &[],
            !enabled,
            apply_raised_transparency,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "raised-transparency",
                "Raised surface transparency",
                "Transparency percentage for navigation rails, grouped cards, and elevated chrome.",
            )
            .indented()
            .disabled(!enabled),
            slider,
        )));
    }

    if matches("transparency frosted glass blur rim") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "frosted-glass",
                "Frosted glass",
                "Apply compositor Kawase backdrop blur and subtle rim highlight behind translucent chrome.",
            )
            .indented()
            .disabled(!enabled),
            t.frosted_glass,
            |s, on, _| {
                s.patch_transparency(TransparencyOverride {
                    frosted_glass: Some(on),
                    ..TransparencyOverride::default()
                });
            },
        )));
    }

    if matches("transparency backdrop blur radius pixels") {
        let blur_disabled = !enabled || !t.frosted_glass;
        let slider = slider_field_el(
            state,
            look,
            "appearance-backdrop-blur",
            "Backdrop blur",
            |s| &s.backdrop_blur,
            |s| &mut s.backdrop_blur,
            &[],
            blur_disabled,
            apply_backdrop_blur,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "backdrop-blur",
                "Backdrop blur",
                "Frosted glass blur radius in logical pixels (0–64 px).",
            )
            .indented()
            .disabled(blur_disabled),
            slider,
        )));
    }

    if matches("transparency unfocused window multiplier dim") {
        let slider = slider_field_el(
            state,
            look,
            "appearance-unfocused-mult",
            "Unfocused window multiplier",
            |s| &s.unfocused_multiplier,
            |s| &mut s.unfocused_multiplier,
            UNFOCUSED_SNAPS,
            !enabled,
            apply_unfocused_multiplier,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "unfocused-multiplier",
                "Unfocused window multiplier",
                "Scale surface transparency while a window is inactive (1.00× = unchanged).",
            )
            .indented()
            .disabled(!enabled),
            slider,
        )));
    }

    group_card(look, rows)
}

fn effects_motion_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();
    let fx = &look.effects;
    let motion = &state.theme_snapshot.tokens.motion;

    if matches("effects element glow accent aura") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "element-glow",
                "Element glow",
                "Emit a subtle accent-tinted ambient glow behind floating panels and popovers.",
            ),
            fx.glow_on,
            |s, on, _| {
                s.patch_effects(SurfaceEffectsOverride {
                    glow_enabled: Some(on),
                    ..SurfaceEffectsOverride::default()
                });
            },
        )));
    }

    if matches("effects glow apply bar") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-glow",
                "Apply glow to bar",
                "Extend accent glow to the docked or floating status bar.",
            )
            .indented()
            .disabled(!fx.glow_on),
            fx.bar_glow,
            |s, on, _| {
                s.patch_effects(SurfaceEffectsOverride {
                    bar_glow: Some(on),
                    ..SurfaceEffectsOverride::default()
                });
            },
        )));
    }

    if matches("effects glow blur radius pixels") {
        let slider = slider_field_el(
            state,
            look,
            "appearance-glow-blur",
            "Glow blur",
            |s| &s.glow_blur,
            |s| &mut s.glow_blur,
            &[],
            !fx.glow_on,
            apply_glow_blur,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "glow-blur",
                "Glow blur",
                "Blur radius of the ambient accent glow (0–48 px).",
            )
            .indented()
            .disabled(!fx.glow_on),
            slider,
        )));
    }

    if matches("effects glow spread pixels") {
        let slider = slider_field_el(
            state,
            look,
            "appearance-glow-spread",
            "Glow spread",
            |s| &s.glow_spread,
            |s| &mut s.glow_spread,
            ZERO_SNAP,
            !fx.glow_on,
            apply_glow_spread,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "glow-spread",
                "Glow spread",
                "Outward or inward glow expansion (-12 to 24 px).",
            )
            .indented()
            .disabled(!fx.glow_on),
            slider,
        )));
    }

    if matches("effects drop shadow elevation") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "drop-shadow",
                "Drop shadow",
                "Cast soft elevation shadows beneath floating menus, modals, and notification cards.",
            ),
            fx.shadow_on,
            |s, on, _| {
                s.patch_effects(SurfaceEffectsOverride {
                    shadow_enabled: Some(on),
                    ..SurfaceEffectsOverride::default()
                });
            },
        )));
    }

    if matches("effects drop shadow apply bar") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-shadow",
                "Apply shadow to bar",
                "Cast a soft drop shadow beneath the status bar.",
            )
            .indented()
            .disabled(!fx.shadow_on),
            fx.bar_shadow,
            |s, on, _| {
                s.patch_effects(SurfaceEffectsOverride {
                    bar_shadow: Some(on),
                    ..SurfaceEffectsOverride::default()
                });
            },
        )));
    }

    if matches("effects drop shadow blur pixels") {
        let slider = slider_field_el(
            state,
            look,
            "appearance-shadow-blur",
            "Shadow blur",
            |s| &s.shadow_blur,
            |s| &mut s.shadow_blur,
            &[],
            !fx.shadow_on,
            apply_shadow_blur,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "shadow-blur",
                "Shadow blur",
                "Softness radius of drop shadows (0–48 px).",
            )
            .indented()
            .disabled(!fx.shadow_on),
            slider,
        )));
    }

    if matches("effects drop shadow spread pixels") {
        let slider = slider_field_el(
            state,
            look,
            "appearance-shadow-spread",
            "Shadow spread",
            |s| &s.shadow_spread,
            |s| &mut s.shadow_spread,
            ZERO_SNAP,
            !fx.shadow_on,
            apply_shadow_spread,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "shadow-spread",
                "Shadow spread",
                "Shadow expansion or contraction (-12 to 24 px).",
            )
            .indented()
            .disabled(!fx.shadow_on),
            slider,
        )));
    }

    if matches("effects drop shadow offset y vertical pixels") {
        let slider = slider_field_el(
            state,
            look,
            "appearance-shadow-offset-y",
            "Shadow offset Y",
            |s| &s.shadow_offset_y,
            |s| &mut s.shadow_offset_y,
            ZERO_SNAP,
            !fx.shadow_on,
            apply_shadow_offset_y,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "shadow-offset-y",
                "Shadow offset Y",
                "Vertical displacement of elevation shadows (-24 to 24 px).",
            )
            .indented()
            .disabled(!fx.shadow_on),
            slider,
        )));
    }

    if matches("effects menu backdrop dimming scrim darken launcher") {
        let slider = slider_field_el(
            state,
            look,
            "appearance-menu-backdrop-dim",
            "Menu backdrop dimming",
            |s| &s.menu_backdrop_dim,
            |s| &mut s.menu_backdrop_dim,
            &[],
            false,
            apply_menu_backdrop_dim,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "menu-backdrop-dim",
                "Menu backdrop dimming",
                "Dimming scrim intensity behind the launcher overlay (0–100%).",
            ),
            slider,
        )));
    }

    if matches("motion animations springs reduce motion transitions") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "animations",
                "Animations",
                "Enable spring-driven window poses, workspace slides, and UI control transitions.",
            ),
            motion.animations_enabled,
            |s, on, _| {
                s.patch_motion(MotionOverride {
                    animations_enabled: Some(on),
                    ..MotionOverride::default()
                });
            },
        )));
    }

    if matches("motion workspace slide gap pixels transition") {
        let slider = slider_field_el(
            state,
            look,
            "appearance-workspace-slide-gap",
            "Workspace slide gap",
            |s| &s.workspace_slide_gap,
            |s| &mut s.workspace_slide_gap,
            &[],
            !motion.animations_enabled,
            apply_workspace_slide_gap,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "workspace-slide-gap",
                "Workspace slide gap",
                "Visual gap between adjacent workspaces during vertical slide transitions (0–128 px).",
            )
            .indented()
            .disabled(!motion.animations_enabled),
            slider,
        )));
    }

    group_card(look, rows)
}
