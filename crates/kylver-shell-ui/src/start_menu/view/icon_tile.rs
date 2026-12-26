// SPDX-License-Identifier: MIT

use kylver_kit::icons::{self, AppIconSpec, IconName};
use kylver_kit::look::KylverLook;
use kylver_services::launcher::{AppBadge, AppColorValue, AppIconOverride, MenuKind};
use rune::{Color, El, TextStyle, row, text};

use super::{radius_px, scaled_font};
use crate::start_menu::state::monogram_for;

#[derive(Clone, Copy)]
pub(crate) struct ItemIconQuery<'a> {
    pub(crate) kind: MenuKind,
    pub(crate) icon_id: &'a str,
    pub(crate) item_id: &'a str,
    pub(crate) app_id: &'a str,
    pub(crate) label: &'a str,
    pub(crate) is_container: bool,
    pub(crate) badge: AppBadge,
    pub(crate) icon_override: Option<&'a str>,
    pub(crate) color_override: Option<&'a str>,
}

#[derive(Clone, Copy)]
pub(crate) struct IconTileSpec {
    pub(super) box_size: f32,
    pub(super) glyph_size: f32,
    pub(super) selected: bool,
    pub(super) unboxed: bool,
}

impl IconTileSpec {
    pub(crate) const fn new(box_size: f32, glyph_size: f32, selected: bool) -> Self {
        Self {
            box_size,
            glyph_size,
            selected,
            unboxed: false,
        }
    }

    pub(crate) const fn unboxed(mut self) -> Self {
        self.unboxed = true;
        self
    }
}

#[derive(Clone, Copy)]
struct MenuItemIcon {
    spec: AppIconSpec,
    explicit: bool,
}

pub(crate) fn override_accent_color(_look: &KylverLook, raw: Option<&str>) -> Option<Color> {
    let parsed = raw.and_then(AppColorValue::parse)?;
    let [r, g, b] = parsed.to_rgb();
    Some(kylver_kit::to_rune_color(kylver_tokens::Rgba::from_rgb8(
        r, g, b,
    )))
}

fn tile_radius(look: &KylverLook, box_size: f32) -> f32 {
    let base = if box_size >= 40.0 {
        10.0
    } else if box_size >= 28.0 {
        6.0
    } else {
        4.0
    };
    radius_px(look, base)
}

fn finish_icon_tile(look: &KylverLook, spec: IconTileSpec, fill: Color, child: El) -> El {
    let mut tile = row()
        .w(spec.box_size)
        .h(spec.box_size)
        .center()
        .radius(tile_radius(look, spec.box_size))
        .a11y_hidden()
        .child(child);
    if fill.a > 0.0 {
        tile = tile.fill(fill);
    }
    if spec.selected && !spec.unboxed {
        tile = tile.border(1.0, look.kit.c.border_focus);
    }
    tile
}

fn accent_badge_bg(look: &KylverLook, accent: Option<Color>, selected: bool) -> Color {
    match accent {
        Some(c) => look.kit.alpha(c, if selected { 0.28 } else { 0.18 }),
        None => look.fill.tile,
    }
}

fn icon_fg(look: &KylverLook, accent: Option<Color>, selected: bool) -> Color {
    accent.unwrap_or(if selected {
        look.kit.c.icon_accent
    } else {
        look.kit.c.icon_base
    })
}

fn render_override_icon_tile(
    look: &KylverLook,
    query: ItemIconQuery<'_>,
    spec: IconTileSpec,
    accent: Option<Color>,
) -> Option<El> {
    let kit = &look.kit;
    let parsed = query.icon_override.and_then(AppIconOverride::parse)?;
    match parsed {
        AppIconOverride::Emoji(emoji) => {
            let badge_bg = if spec.unboxed && accent.is_none() {
                Color::TRANSPARENT
            } else {
                accent_badge_bg(look, accent, spec.selected)
            };
            let font = scaled_font(
                look,
                TextStyle {
                    size: spec.glyph_size,
                    ..kit.ty.ui
                },
            );
            Some(finish_icon_tile(
                look,
                spec,
                badge_bg,
                text(emoji).font(font),
            ))
        }
        AppIconOverride::Glyph(ref id) => {
            let icon_name = IconName::from_id(id)?;
            let badge_bg = if spec.unboxed {
                Color::TRANSPARENT
            } else {
                accent_badge_bg(look, accent, spec.selected)
            };
            let fg = icon_fg(look, accent, spec.selected);
            Some(finish_icon_tile(
                look,
                spec,
                badge_bg,
                icons::icon_el(icon_name, spec.glyph_size, fg),
            ))
        }
    }
}

fn render_monogram_tile(
    look: &KylverLook,
    label: &str,
    spec: IconTileSpec,
    accent: Option<Color>,
) -> El {
    let kit = &look.kit;
    let bg = if spec.unboxed {
        Color::TRANSPARENT
    } else {
        match accent {
            Some(c) => kit.alpha(c, if spec.selected { 0.28 } else { 0.18 }),
            None => kit.alpha(look.accent, if spec.selected { 0.24 } else { 0.14 }),
        }
    };
    let fg = accent.unwrap_or(if spec.selected {
        look.text_accent
    } else {
        look.text_strong
    });
    let font = scaled_font(
        look,
        TextStyle {
            size: (spec.glyph_size * 0.65).max(10.0),
            weight: 700.0,
            ..kit.ty.small_medium
        },
    );
    finish_icon_tile(
        look,
        spec,
        bg,
        text(monogram_for(label)).font(font).color(fg),
    )
}

fn resolve_menu_item_icon(query: ItemIconQuery<'_>) -> MenuItemIcon {
    if query.kind != MenuKind::App
        && let Some(explicit) = IconName::from_id(query.icon_id)
    {
        return MenuItemIcon {
            spec: AppIconSpec::new(explicit),
            explicit: true,
        };
    }
    let spec = icons::resolve_app_icon(
        query.item_id,
        query.app_id,
        query.label,
        query.is_container,
        query.badge == AppBadge::Tui,
        query.badge == AppBadge::WebApp,
    );
    MenuItemIcon {
        spec,
        explicit: false,
    }
}

pub(crate) fn render_resolved_app_icon(
    look: &KylverLook,
    query: ItemIconQuery<'_>,
    spec: IconTileSpec,
) -> El {
    let accent = override_accent_color(look, query.color_override);
    if let Some(tile) = render_override_icon_tile(look, query, spec, accent) {
        return tile;
    }
    let icon = resolve_menu_item_icon(query);
    if icon.spec.branded_tile && accent.is_none() {
        let fg = look.transparency.opaque(look.bg_base);
        let child = icons::render_icon(icon.spec.art, spec.glyph_size, fg);
        return finish_icon_tile(look, spec, look.kit.c.text_base, child);
    }
    if icon.spec.name == IconName::AppWindow && !icon.explicit {
        return render_monogram_tile(look, query.label, spec, accent);
    }
    let bg = if spec.unboxed {
        Color::TRANSPARENT
    } else {
        accent_badge_bg(look, accent, spec.selected)
    };
    let fg = icon_fg(look, accent, spec.selected);
    let child = icons::render_icon(icon.spec.art, spec.glyph_size, fg);
    finish_icon_tile(look, spec, bg, child)
}

pub(super) fn app_icon_tile(look: &KylverLook, query: ItemIconQuery<'_>, selected: bool) -> El {
    render_resolved_app_icon(look, query, IconTileSpec::new(26.0, 15.0, selected))
}
