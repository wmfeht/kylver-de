// SPDX-License-Identifier: MIT

//! Kylver-styled Rune Start Menu view built on [`KylverLook`], [`kylver_kit::icons`],
//! [`kylver_kit::scrollbar::bounded_scroll_with_bar`], and `rune_kit::context_menu`.

use kylver_kit::icons::{self, AppIconSpec, IconName};
use kylver_kit::look::{KylverLook, ShellBorderSpec};
use kylver_kit::panel_ui::scale_text_style;
use kylver_kit::scrollbar::ScrollBarLook;
use kylver_services::ThemePaletteSummary;
use kylver_services::launcher::{AppBadge, MenuKind};
use kylver_shell_core::{ComponentHost, ShellAction, SurfaceContext};
use rune::{Color, Cx, El, HelpLook, ScrollSpec, TextStyle, Tx, col, el, row, text};
use rune_kit::{TableStyle, TooltipAppearance, TooltipStyle, root};

use crate::luau_renderer::parse_hex_color;
use crate::start_menu::state::{
    OMACAST_HEIGHT, StartMenuState, ViewMode, effective_panel_width, is_compact_width,
    monogram_for, theme_swatch_key,
};

mod compact;
mod context;
mod empty;
mod footer;
mod header;
mod lists;
mod pin_action;
mod pinned;
mod tree;

use compact::compact_home_body;
use context::attach_context_menu;
#[cfg(test)]
pub(crate) use footer::{FOOTER_LOCK_ICON, FooterButtonStyle, footer_button_style};
use footer::{component_footer_bar, footer_bar};
use header::header_bar;
use lists::Lists;
use pin_action::{PinActionButton, attach_pin_a11y_action, inline_pin_button};
use pinned::pinned_column;
use tree::menu_column;

pub(super) const PANEL_RADIUS_BASE: f32 = 12.0;

/// The component host dispatches shell actions but only previews launcher content.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RenderMode {
    Interactive,
    Component,
}

fn surface_fill(look: &KylverLook, opaque: Color, translucent: Color, opacity: f32) -> Color {
    if !look.transparency.enabled {
        return Color { a: 1.0, ..opaque };
    }
    let alpha = (opacity * look.transparency.overlay_opacity).clamp(0.0, 1.0);
    look.kit.alpha(translucent, alpha)
}

#[must_use]
fn scaled_font(look: &KylverLook, style: TextStyle) -> TextStyle {
    scale_text_style(style, look.font_scale())
}

#[must_use]
pub(crate) fn radius_px(look: &KylverLook, base_at_default_4px: f32) -> f32 {
    let base_scale = if look.base_radius.is_finite() {
        (look.base_radius.max(0.0) / 4.0).clamp(0.0, 4.0)
    } else {
        1.0
    };
    look.round(base_at_default_4px * base_scale)
}

#[must_use]
pub(crate) fn control_surface_fill(look: &KylverLook) -> Color {
    surface_fill(look, look.bg_raised, look.bg_raised, 0.55)
}

#[must_use]
pub(crate) fn muted_pill_fill(look: &KylverLook) -> Color {
    surface_fill(look, look.fill.muted, look.bg_elevated, 0.55)
}

#[must_use]
pub(crate) fn startmenu_help_look(look: &KylverLook) -> HelpLook {
    let kit = &look.kit;
    let fill = look.transparency.panel_fill(look.bg_elevated);
    let border = look.transparency.frosted_border(look.border_base);
    TooltipStyle::from_kit(kit, TooltipAppearance::Compact)
        .fill(fill)
        .ink(look.text_strong)
        .border(1.0, border)
        .radius(radius_px(look, 5.0))
        .font(scaled_font(look, kit.ty.small_medium))
        .help_look()
        .delay(0.4)
        .fade(0.10, 0.08, 0.96)
}

#[must_use]
pub(crate) fn omacast_footer_fill(look: &KylverLook) -> Color {
    surface_fill(look, look.bg_raised, look.bg_raised, 0.32)
}

/// Renders the interactive Kylver Start Menu view for a [`StartMenuState`] Rune runtime.
pub fn view(state: &StartMenuState, cx: &mut Cx<StartMenuState>) -> El {
    state.mark_frame_rendered();
    let look = &state.look;
    let viewport_w = state.viewport_width();
    let compact = is_compact_width(viewport_w);
    cx.help_look(startmenu_help_look(look));
    let body = menu_body(state, look, RenderMode::Interactive, compact);

    let frame = PanelFrame::new(look, viewport_w);
    let panel = frame
        .panel()
        .child(header_bar(state, look, RenderMode::Interactive, compact))
        .child(hairline(look.border_subtle))
        .child(body)
        .child(hairline(look.border_subtle))
        .child(footer_bar(state, look, compact));

    let panel = frame
        .finish(panel, look)
        .on_background_press(|_s: &mut StartMenuState, tx: &mut Tx| {
            tx.live_only();
        })
        .preserve_focus_on_press(true);
    let backdrop =
        scrim(state, look).on_press(|s: &mut StartMenuState, tx: &mut Tx| s.dismiss(Some(tx)));
    let stage = stage(state, backdrop, panel);
    let mut layer = Vec::new();
    let wrapped = attach_context_menu(state, look, stage, &mut layer);
    root(wrapped, layer)
}

/// Renders a read/dispatch Start Menu view suitable for [`kylver_shell_core::ShellComponent::view`].
///
/// Mirrors the visual layout of [`view`] (search header, two-column Home with KYLVER menu tree +
/// PINNED quick-launch grid and preview strip, Browse/Search lists, and Kylver footer with power
/// controls) while binding interactive chrome to [`ComponentHost`] and [`ShellAction`].
pub fn component_view(
    state: &StartMenuState,
    ctx: &SurfaceContext,
    cx: &mut Cx<ComponentHost>,
) -> El {
    state.mark_frame_rendered();
    let dynamic_look = crate::look_from_snapshot(&ctx.snapshot);
    let look = if ctx.snapshot.theme.revision > 0 || ctx.snapshot.decoration.revision > 0 {
        &dynamic_look
    } else {
        &state.look
    };
    cx.help_look(startmenu_help_look(look));
    let viewport_w = ctx.logical_size.0;
    let compact = is_compact_width(viewport_w);
    let frame = PanelFrame::new(look, viewport_w);
    let header = header_bar(state, look, RenderMode::Component, compact);
    let body = menu_body(state, look, RenderMode::Component, compact);
    let footer = component_footer_bar(state, look, compact);
    let panel = frame
        .panel()
        .child(header)
        .child(hairline(look.border_subtle))
        .child(body)
        .child(hairline(look.border_subtle))
        .child(footer);
    let panel = frame
        .finish(panel, look)
        .on_background_press(|_host: &mut ComponentHost| {})
        .preserve_focus_on_press(true);
    let backdrop = scrim(state, look).on_press(|host: &mut ComponentHost| {
        host.dispatch(ShellAction::HideLauncher);
    });
    stage(state, backdrop, panel)
}

fn stage(state: &StartMenuState, backdrop: El, panel: El) -> El {
    let top_inset = state.effective_top_inset().max(0.0);
    col()
        .key("startmenu-stage")
        .motion(rune::Spring::NONE)
        .w_full()
        .h_full()
        .pt(top_inset)
        .center()
        .child(backdrop)
        .child(panel)
}

fn scrim(state: &StartMenuState, look: &KylverLook) -> El {
    let backdrop_color = launcher_scrim_color(look, state.config.backdrop_dim);
    el().key("startmenu-scrim")
        .motion(rune::Spring::NONE)
        .label("Dismiss launcher")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(backdrop_color)
}

fn launcher_scrim_color(look: &KylverLook, backdrop_dim: u8) -> Color {
    let alpha = (f32::from(backdrop_dim.min(100)) / 100.0).clamp(0.0, 1.0);
    look.kit.alpha(look.fill.panel_scrim, alpha)
}

struct PanelFrame {
    size: (f32, f32),
    radius: f32,
    fill: Color,
    border: Color,
}

impl PanelFrame {
    fn new(look: &KylverLook, viewport_w: f32) -> Self {
        let kit = &look.kit;
        let panel_w = effective_panel_width(viewport_w);
        let panel_h = OMACAST_HEIGHT;
        let panel_radius = look.panel_corner_radius(radius_px(look, PANEL_RADIUS_BASE));
        let card_fill = look.transparency.panel_fill(look.bg_overlay);
        let border_color = look
            .transparency
            .frosted_border(kit.alpha(look.border_base, look.border_base.a * 0.85));

        Self {
            size: (panel_w, panel_h),
            radius: panel_radius,
            fill: card_fill,
            border: border_color,
        }
    }

    fn panel(&self) -> El {
        col()
            .key("startmenu-panel")
            .motion(rune::Spring::NONE)
            .role("dialog")
            .label("Kylver Start Menu")
            .w(self.size.0)
            // The stage reserves the bar inset; let the body absorb any shortfall.
            .h(self.size.1)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .radius(self.radius)
            .fill(self.fill)
    }

    fn finish(self, mut panel: El, look: &KylverLook) -> El {
        if look.effects.panel_border {
            if let Some(dec) = look.active_panel_decoration() {
                if let Some(border) = dec.border {
                    panel = panel.child(decorated_panel_border(self.radius, border));
                }
            } else {
                let width = look
                    .effects
                    .panel_border_width
                    .filter(|w| w.is_finite() && *w > 0.0)
                    .unwrap_or(1.0);
                let color = look.effects.panel_border_color.unwrap_or(self.border);
                panel = panel.child(solid_panel_border(self.radius, width, color));
            }
        }

        // Compositor-side frosted glass is signaled via `StartMenuState::glass_spec`
        // (`PanelGlassSpec`); avoid Rune's in-surface `El::backdrop_blur`, which would run a
        // full-screen multi-pass GPU blur solely over the flat `startmenu-scrim` quad.
        look.apply_panel_effects(panel)
    }
}

fn solid_panel_border(radius: f32, width: f32, color: Color) -> El {
    el().key("startmenu-panel-border")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .radius(radius)
        .border(width, color)
        .inert()
        .a11y_hidden()
}

fn decorated_panel_border(radius: f32, border: ShellBorderSpec) -> El {
    border.apply_to(
        el().key("startmenu-panel-border")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .radius(radius)
            .inert()
            .a11y_hidden(),
    )
}

fn hairline(color: Color) -> El {
    el().w_full().h(1.0).fill(color)
}

fn v_hairline(color: Color) -> El {
    el().w(1.0).h_full().fill(color)
}

fn startmenu_bar_look(look: &KylverLook) -> ScrollBarLook {
    ScrollBarLook::from_look(look).with_insets(2.0, 4.0)
}

// Only the content scrolls, even in the component preview without interactive scrollbars.
fn content_viewport(key: &'static str, content: El) -> El {
    col()
        .key(key)
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(content)
}

fn menu_body(state: &StartMenuState, look: &KylverLook, mode: RenderMode, compact: bool) -> El {
    let lists = Lists { state, look, mode };
    if state.is_searching() {
        return lists.search();
    }
    match &state.mode {
        ViewMode::Browse { breadcrumbs, .. } => lists.browse(breadcrumbs),
        ViewMode::Home if compact => compact_home_body(state, look, mode),
        ViewMode::Home => home_body(state, look, mode),
    }
}

fn home_body(state: &StartMenuState, look: &KylverLook, mode: RenderMode) -> El {
    row()
        .key("startmenu-home-body")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .child(menu_column(state, look, mode, false))
        .child(v_hairline(look.border_subtle))
        .child(pinned_column(state, look, mode, false))
}

// Keep both column headers aligned to the same baseline height.
fn column_header(look: &KylverLook) -> El {
    row()
        .w_full()
        .h((48.0 * look.font_scale().max(1.0)).round())
        .pt(4.0)
        .items_center()
}

fn theme_palette_swatch_el(
    preset: &str,
    palette: &ThemePaletteSummary,
    active_theme: bool,
    look: &KylverLook,
) -> El {
    let kit = &look.kit;
    let bg = parse_hex_color(&palette.background).unwrap_or(look.bg_base);
    let surface = parse_hex_color(&palette.lighter_background).unwrap_or(look.bg_raised);
    let fg = parse_hex_color(&palette.foreground).unwrap_or(look.text_strong);
    let accent = parse_hex_color(&palette.accent).unwrap_or(look.accent);
    let red = parse_hex_color(&palette.red).unwrap_or(look.text_danger);
    let yellow = parse_hex_color(&palette.yellow).unwrap_or(look.text_warning);
    let green = parse_hex_color(&palette.green).unwrap_or(look.text_success);

    let pill_border = if active_theme {
        kit.c.border_focus
    } else {
        look.border_base
    };
    let dot_radius = radius_px(look, 999.0).min(4.0);
    let base_key = theme_swatch_key(preset);
    let subtle_ring = kit.alpha(fg, 0.28);

    let dots: Vec<El> = [
        ("surface", surface, true),
        ("fg", fg, false),
        ("accent", accent, false),
        ("red", red, false),
        ("yellow", yellow, false),
        ("green", green, false),
    ]
    .into_iter()
    .map(|(slot, color, bordered)| {
        let mut dot = el()
            .key(format!("{base_key}-{slot}"))
            .size(8.0, 8.0)
            .radius(dot_radius)
            .fill(color);
        if bordered {
            dot = dot.border(1.0, subtle_ring);
        }
        dot
    })
    .collect();

    row()
        .key(base_key)
        .h(20.0)
        .px(5.0)
        .gap(3.0)
        .items_center()
        .radius(radius_px(look, 5.0))
        .fill(bg)
        .border(if active_theme { 1.5 } else { 1.0 }, pill_border)
        .a11y_hidden()
        .children(dots)
}

struct ItemIconQuery<'a> {
    kind: MenuKind,
    icon_id: &'a str,
    item_id: &'a str,
    app_id: &'a str,
    label: &'a str,
    is_container: bool,
    badge: AppBadge,
}

#[derive(Clone, Copy)]
struct MenuItemIcon {
    spec: AppIconSpec,
    explicit: bool,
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

fn monogram_tile(look: &KylverLook, label: &str, selected: bool) -> El {
    let kit = &look.kit;
    let mut tile = row()
        .w(26.0)
        .h(26.0)
        .center()
        .radius(radius_px(look, 4.0))
        .fill(kit.alpha(look.accent, if selected { 0.24 } else { 0.14 }))
        .a11y_hidden()
        .child(
            text(monogram_for(label))
                .font(scaled_font(
                    look,
                    TextStyle {
                        size: 10.5,
                        weight: 700.0,
                        ..kit.ty.small_medium
                    },
                ))
                .color(if selected {
                    look.text_accent
                } else {
                    look.text_strong
                }),
        );
    if selected {
        tile = tile.border(1.0, kit.c.border_focus);
    }
    tile
}

fn app_icon_tile(look: &KylverLook, icon: MenuItemIcon, label: &str, selected: bool) -> El {
    let kit = &look.kit;
    if icon.spec.branded_tile {
        return row()
            .w(26.0)
            .h(26.0)
            .center()
            .radius(radius_px(look, 4.0))
            .fill(kit.c.text_base)
            .a11y_hidden()
            .child(icons::render_icon(
                icon.spec.art,
                16.0,
                look.transparency.opaque(look.bg_base),
            ));
    }

    if icon.spec.name == IconName::AppWindow && !icon.explicit {
        return monogram_tile(look, label, selected);
    }

    let icon_color = if selected {
        kit.c.icon_accent
    } else {
        kit.c.icon_base
    };
    let mut tile = row()
        .w(26.0)
        .h(26.0)
        .center()
        .radius(radius_px(look, 4.0))
        .fill(look.fill.tile)
        .a11y_hidden()
        .child(icons::render_icon(icon.spec.art, 15.0, icon_color));
    if selected {
        tile = tile.border(1.0, kit.c.border_focus);
    }
    tile
}

fn pill_container(look: &KylverLook, accent: bool) -> El {
    let kit = &look.kit;
    let (fill, border) = if accent {
        (kit.alpha(look.accent, 0.16), kit.alpha(look.accent, 0.36))
    } else {
        (muted_pill_fill(look), look.border_subtle)
    };
    row()
        .min_h((18.0 * look.font_scale().max(1.0)).round())
        .px(6.0)
        .center()
        .radius(radius_px(look, 3.0))
        .fill(fill)
        .border(1.0, border)
}

fn pill_text(label: &str, look: &KylverLook, accent: bool) -> El {
    let kit = &look.kit;
    let fg = if accent {
        look.text_accent
    } else {
        look.text_muted
    };
    text(label.to_owned())
        .font(scaled_font(
            look,
            TextStyle {
                size: 9.5,
                weight: 600.0,
                ..kit.ty.small_medium
            },
        ))
        .color(fg)
}

fn badge_pill(label: &str, look: &KylverLook, accent: bool) -> El {
    pill_container(look, accent)
        .a11y_hidden()
        .child(pill_text(label, look, accent))
}

fn count_status_pill(label: &str, look: &KylverLook) -> El {
    pill_container(look, false)
        .key("startmenu-result-count")
        .role("status")
        .live_region(rune::LiveRegion::Polite)
        .label(label.to_owned())
        .child(pill_text(label, look, false).a11y_hidden())
}

fn apply_row_selection(mut row_el: El, selected: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    if selected {
        let selected_fill = TableStyle::from_kit(kit).selected;
        row_el = row_el
            .fill(selected_fill)
            .outline(1.0, -1.0, kit.c.border_focus);
    }
    row_el.a11y_selected(selected)
}

const fn short_badge_label(badge: AppBadge) -> Option<&'static str> {
    match badge {
        AppBadge::None => None,
        AppBadge::Tui => Some("TUI"),
        AppBadge::WebApp => Some("WEB"),
    }
}

fn recent_file_icon(name: &str, is_dir: bool) -> IconName {
    if is_dir {
        return IconName::Folder;
    }
    let lower = name.to_ascii_lowercase();

    match lower.rsplit_once('.').map(|(_, extension)| extension) {
        Some("rs" | "ts" | "js" | "py" | "toml" | "json" | "yaml" | "yml" | "luau") => {
            IconName::FileCode
        }
        Some("md" | "txt" | "log") => IconName::FileText,
        Some("png" | "jpg" | "jpeg" | "webp" | "svg") => IconName::Image,
        _ => IconName::File,
    }
}
