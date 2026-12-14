//! Kylver-styled Rune Start Menu view built on [`KylverLook`], [`kylver_kit::icons`],
//! [`kylver_kit::scrollbar::bounded_scroll_with_bar`], and `rune_kit::context_menu`.

use kylver_kit::icons::{self, AppIconSpec, IconName};
use kylver_kit::look::{BASE_RADIUS, KylverLook, ShellBorderSpec};
use kylver_kit::panel_ui::scale_text_style;
use kylver_kit::scrollbar::{ScrollBarLook, bounded_scroll_with_bar};
use kylver_services::launcher::{
    AppBadge, DisplayRow, LauncherActionKind, MenuKind, PowerActionKind,
};
use kylver_services::{LauncherLayout, PinnedLayout, ThemePaletteSummary};
use kylver_shell_core::{ComponentHost, ShellAction, SurfaceContext};
use rune::{
    Color, Cursor, Cx, El, Family, KeyEvent, PointerEvent, PointerPress, ScrollSpec, TextStyle, Tx,
    col, el, row, spacer, text, text_input,
};
use rune_kit::{Kit, MenuItem as KitMenuItem, Radius, TableStyle, context_menu, root};

use crate::luau_renderer::parse_hex_color;
use crate::readable_accent_ink;
use crate::start_menu::state::{
    ContextMenuOrigin, FOOTER_POWER_ACTIONS, HomeFocus, LIST_VIEWPORT_KEY, MENU_VIEWPORT_KEY,
    PINNED_VIEWPORT_KEY, PinnedTile, QUERY_FIELD_KEY, SETTINGS_BUTTON_KEY, SearchRow,
    SearchSection, StartMenuState, TreeRow, TreeRowKind, ViewMode, monogram_for, panel_size,
    pinned_tile_key, row_element_key, session_power_action_for, theme_swatch_key, tree_row_key,
};

const MENU_COL_WIDTH: f32 = 347.0;
const OMACAST_MENU_COL_WIDTH: f32 = 391.0;
const FOOTER_HEIGHT: f32 = 54.0;
const OMACAST_FOOTER_HEIGHT: f32 = 46.0;
const PANEL_RADIUS_BASE: f32 = 12.0;
const PIN_TILE_WIDTH: f32 = 120.0;
const PIN_TILE_HEIGHT: f32 = 118.0;
const PIN_TILE_GAP: f32 = 10.0;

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
    if !look.transparency.enabled {
        return Color {
            a: 1.0,
            ..look.bg_raised
        };
    }
    let alpha = (0.55 * look.transparency.overlay_opacity).clamp(0.0, 1.0);
    look.kit.alpha(look.bg_raised, alpha)
}

#[must_use]
pub(crate) fn muted_pill_fill(look: &KylverLook) -> Color {
    if !look.transparency.enabled {
        return Color {
            a: 1.0,
            ..look.fill.muted
        };
    }
    let alpha = (0.55 * look.transparency.overlay_opacity).clamp(0.0, 1.0);
    look.kit.alpha(look.bg_elevated, alpha)
}

#[must_use]
pub(crate) fn omacast_footer_fill(look: &KylverLook) -> Color {
    if !look.transparency.enabled {
        return Color {
            a: 1.0,
            ..look.bg_raised
        };
    }
    let alpha = (0.32 * look.transparency.overlay_opacity).clamp(0.0, 1.0);
    look.kit.alpha(look.bg_raised, alpha)
}

#[must_use]
fn context_menu_kit(look: &KylverLook) -> Kit {
    let mut kit = look.kit.clone();
    let scale = look.font_scale();
    kit.ty.ui = scale_text_style(kit.ty.ui, scale);
    kit.ty.ui_medium = scale_text_style(kit.ty.ui_medium, scale);
    kit.ty.ui_compact = scale_text_style(kit.ty.ui_compact, scale);
    kit.ty.small = scale_text_style(kit.ty.small, scale);
    kit.ty.small_medium = scale_text_style(kit.ty.small_medium, scale);
    kit.ty.mono = scale_text_style(kit.ty.mono, scale);
    kit.radius = Radius {
        xs: radius_px(look, BASE_RADIUS.xs),
        sm: radius_px(look, BASE_RADIUS.sm),
        md: radius_px(look, BASE_RADIUS.md),
        lg: radius_px(look, BASE_RADIUS.lg),
        xl: radius_px(look, BASE_RADIUS.xl),
    };
    if look.transparency.enabled {
        let cap = look.transparency.overlay_opacity.clamp(0.0, 1.0);
        for slot in [
            &mut kit.c.page,
            &mut kit.c.bg_base,
            &mut kit.c.bg_deep,
            &mut kit.c.surface_raised,
            &mut kit.c.surface_raised_base,
            &mut kit.c.surface_weak,
            &mut kit.c.layer_01,
            &mut kit.c.layer_02,
        ] {
            slot.a = slot.a.min(cap);
        }
    } else {
        for slot in [
            &mut kit.c.page,
            &mut kit.c.bg_base,
            &mut kit.c.bg_deep,
            &mut kit.c.surface_raised,
            &mut kit.c.surface_raised_base,
            &mut kit.c.surface_weak,
            &mut kit.c.layer_01,
            &mut kit.c.layer_02,
        ] {
            slot.a = 1.0;
        }
    }
    kit
}

/// Renders the interactive Kylver Start Menu view for a [`StartMenuState`] Rune runtime.
pub fn view(state: &StartMenuState, _cx: &mut Cx<StartMenuState>) -> El {
    let look = &state.look;
    let kit = &look.kit;

    let body = if state.is_searching() {
        search_body(state, look)
    } else {
        match &state.mode {
            ViewMode::Home => home_body(state, look),
            ViewMode::Browse { breadcrumbs, .. } => browse_body(state, breadcrumbs, look),
        }
    };

    let (panel_w, panel_h) = panel_size(state.config.layout);
    let panel_radius = look.panel_corner_radius(radius_px(look, PANEL_RADIUS_BASE));
    let card_fill = look.transparency.panel_fill(look.bg_overlay);
    let border_color = look
        .transparency
        .frosted_border(kit.alpha(look.border_base, look.border_base.a * 0.85));

    let mut panel = col()
        .key("startmenu-panel")
        .role("dialog")
        .label("Kylver Start Menu")
        .w(panel_w)
        .h(panel_h)
        .radius(panel_radius)
        .fill(card_fill)
        .child(header_bar(state, look))
        .child(hairline(look.border_subtle))
        .child(body)
        .child(hairline(look.border_subtle))
        .child(footer_bar(state, look));

    if look.effects.panel_border {
        if let Some(dec) = look.active_panel_decoration() {
            if let Some(border) = dec.border {
                panel = panel.child(decorated_panel_border(panel_radius, border));
            }
        } else {
            let width = look
                .effects
                .panel_border_width
                .filter(|w| w.is_finite() && *w > 0.0)
                .unwrap_or(1.0);
            let color = look.effects.panel_border_color.unwrap_or(border_color);
            panel = panel.child(solid_panel_border(panel_radius, width, color));
        }
    }

    // Compositor-side frosted glass is signaled via `StartMenuState::glass_spec`
    // (`PanelGlassSpec`); avoid Rune's in-surface `El::backdrop_blur`, which would run a
    // full-screen multi-pass GPU blur solely over the flat `startmenu-scrim` quad.
    panel = look.apply_panel_effects(panel);
    panel = panel
        .on_background_press_tx(|_s: &mut StartMenuState, tx: &mut Tx| {
            tx.live_only();
        })
        .preserve_focus_on_press(true);

    let backdrop_color = launcher_scrim_color(look, state.config.backdrop_dim);
    let backdrop = el()
        .key("startmenu-scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(backdrop_color)
        .on_press_tx(|s: &mut StartMenuState, tx: &mut Tx| s.dismiss(Some(tx)));

    let top_inset = state.effective_top_inset().max(0.0);
    let stage = col()
        .key("startmenu-stage")
        .w_full()
        .h_full()
        .pt(top_inset)
        .center()
        .child(backdrop)
        .child(panel);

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
    _cx: &mut Cx<ComponentHost>,
) -> El {
    let dynamic_look = crate::look_from_snapshot(&ctx.snapshot);
    let look = if ctx.snapshot.theme.revision > 0 || ctx.snapshot.decoration.revision > 0 {
        &dynamic_look
    } else {
        &state.look
    };
    let kit = &look.kit;
    let (panel_w, panel_h) = panel_size(state.config.layout);
    let panel_radius = look.panel_corner_radius(radius_px(look, PANEL_RADIUS_BASE));
    let card_fill = look.transparency.panel_fill(look.bg_overlay);
    let border_color = look
        .transparency
        .frosted_border(kit.alpha(look.border_base, look.border_base.a * 0.85));

    let header = component_header_bar(state, look);
    let body = if state.is_searching() {
        component_search_body(state, look)
    } else {
        match &state.mode {
            ViewMode::Home => component_home_body(state, look),
            ViewMode::Browse { breadcrumbs, .. } => component_browse_body(state, breadcrumbs, look),
        }
    };
    let footer = component_footer_bar(state, look);

    let mut panel = col()
        .key("startmenu-panel")
        .role("dialog")
        .label("Kylver Start Menu")
        .w(panel_w)
        .h(panel_h)
        .radius(panel_radius)
        .fill(card_fill)
        .child(header)
        .child(hairline(look.border_subtle))
        .child(body)
        .child(hairline(look.border_subtle))
        .child(footer);

    if look.effects.panel_border {
        if let Some(dec) = look.active_panel_decoration() {
            if let Some(border) = dec.border {
                panel = panel.child(decorated_panel_border(panel_radius, border));
            }
        } else {
            let width = look
                .effects
                .panel_border_width
                .filter(|w| w.is_finite() && *w > 0.0)
                .unwrap_or(1.0);
            let color = look.effects.panel_border_color.unwrap_or(border_color);
            panel = panel.child(solid_panel_border(panel_radius, width, color));
        }
    }

    // Compositor-side frosted glass is signaled via `StartMenuState::glass_spec`
    // (`PanelGlassSpec`); avoid Rune's in-surface `El::backdrop_blur`, which would run a
    // full-screen multi-pass GPU blur solely over the flat `startmenu-scrim` quad.
    panel = look.apply_panel_effects(panel);
    panel = panel
        .on_background_press(|_host: &mut ComponentHost| {})
        .preserve_focus_on_press(true);

    let backdrop_color = launcher_scrim_color(look, state.config.backdrop_dim);
    let backdrop = el()
        .key("startmenu-scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(backdrop_color)
        .on_press(|host: &mut ComponentHost| {
            host.dispatch(ShellAction::HideLauncher);
        });

    let top_inset = state.effective_top_inset().max(0.0);
    col()
        .key("startmenu-stage")
        .w_full()
        .h_full()
        .pt(top_inset)
        .center()
        .child(backdrop)
        .child(panel)
}

fn launcher_scrim_color(look: &KylverLook, backdrop_dim: u8) -> Color {
    let alpha = (f32::from(backdrop_dim.min(100)) / 100.0).clamp(0.0, 1.0);
    look.kit.alpha(look.fill.panel_scrim, alpha)
}

fn component_header_bar(state: &StartMenuState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let is_omacast = state.config.layout == LauncherLayout::Omacast;
    let command_mode = state.is_command_mode();

    let placeholder = match &state.mode {
        ViewMode::Home => "Search apps, windows, files, math, or > command...".to_owned(),
        ViewMode::Browse { .. } => format!("Search {}...", state.header_title()),
    };

    let search_icon = look.icon_el(
        if command_mode {
            IconName::Terminal
        } else {
            IconName::Search
        },
        if is_omacast { 17.0 } else { 15.0 },
        kit.c.icon_accent,
    );

    let input_font = scaled_font(
        look,
        if is_omacast {
            TextStyle {
                size: 15.0,
                ..kit.ty.ui
            }
            .lh(22.0)
        } else {
            kit.ty.ui
        },
    );

    let query_display = if state.query.text.is_empty() {
        text(placeholder)
            .font(input_font)
            .color(kit.c.text_weak)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .truncate()
    } else {
        text(state.query.text.clone())
            .font(input_font)
            .color(kit.c.text_strong)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .truncate()
    };

    let right_adornment = if command_mode {
        command_mode_pill(look)
    } else {
        row()
            .px(7.0)
            .py(3.0)
            .items_center()
            .radius(radius_px(look, 4.0))
            .fill(control_surface_fill(look))
            .border(1.0, kit.c.border_muted)
            .child(
                text("Super Space")
                    .font(scaled_font(look, kit.ty.small))
                    .color(kit.c.text_weak),
            )
    };

    if is_omacast {
        return row()
            .key("startmenu-header")
            .w_full()
            .min_h((56.0 * look.font_scale().max(1.0)).round())
            .px(20.0)
            .gap(12.0)
            .items_center()
            .child(search_icon)
            .child(query_display)
            .child(right_adornment);
    }

    let search_box = row()
        .key("startmenu-search-box")
        .w_full()
        .min_h((42.0 * look.font_scale().max(1.0)).round())
        .px(12.0)
        .gap(10.0)
        .items_center()
        .radius(radius_px(look, 6.0))
        .fill(control_surface_fill(look))
        .border(1.0, kit.c.border_base)
        .child(search_icon)
        .child(query_display)
        .child(right_adornment);

    row()
        .key("startmenu-header")
        .w_full()
        .px(16.0)
        .py(14.0)
        .child(search_box)
}

fn component_home_body(state: &StartMenuState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let col_width = match state.config.layout {
        LauncherLayout::StartMenu => MENU_COL_WIDTH,
        LauncherLayout::Omacast => OMACAST_MENU_COL_WIDTH,
    };

    let all_apps_btn = row()
        .key("startmenu-all-apps-btn")
        .role("button")
        .label("All apps")
        .px(10.0)
        .py(4.0)
        .gap(4.0)
        .items_center()
        .radius(radius_px(look, 4.0))
        .fill(control_surface_fill(look))
        .border(1.0, kit.c.border_base)
        .child(
            text("All apps")
                .font(scaled_font(look, kit.ty.small_medium))
                .color(kit.c.text_base),
        )
        .child(look.icon_el(IconName::ChevronRight, 12.0, kit.c.icon_muted));

    let menu_header = row()
        .w_full()
        .px(16.0)
        .pt(14.0)
        .pb(10.0)
        .items_center()
        .child(
            text("KYLVER")
                .font(scaled_font(look, look.ty.heading))
                .color(kit.c.text_weak),
        )
        .child(spacer())
        .child(all_apps_btn);

    let mut menu_list = col()
        .key("startmenu-menu-rows")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(8.0)
        .pb(12.0)
        .gap(2.0);

    if state.tree_rows.is_empty() {
        menu_list = menu_list.child(
            row().px(10.0).py(12.0).child(
                text("No menu items available")
                    .font(scaled_font(look, kit.ty.small))
                    .color(kit.c.text_weak),
            ),
        );
    } else {
        for (idx, item) in state.tree_rows.iter().enumerate() {
            let selected = state.home_focus == HomeFocus::Menu && idx == state.tree_selected;
            menu_list =
                menu_list.child(tree_row_visual(item, selected, state.recent_expanded, look));
        }
    }

    let menu_col = col()
        .key("startmenu-menu-col")
        .w(col_width)
        .h_full()
        .child(menu_header)
        .child(menu_list);

    let pin_count = state.pinned_tiles.len();
    let header_meta = if pin_count == 0 {
        "Optional".to_owned()
    } else {
        format!("{pin_count} · Alt 1-9")
    };

    let pin_header = row()
        .w_full()
        .px(16.0)
        .pt(14.0)
        .pb(10.0)
        .items_center()
        .child(
            text("PINNED")
                .font(scaled_font(look, look.ty.heading))
                .color(kit.c.text_weak),
        )
        .child(spacer())
        .child(
            text(header_meta)
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak),
        );

    let pin_body = if state.pinned_tiles.is_empty() {
        col()
            .key("startmenu-pinned-empty")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .px(24.0)
            .gap(8.0)
            .center()
            .child(
                row()
                    .w(40.0)
                    .h(40.0)
                    .center()
                    .radius(radius_px(look, 6.0))
                    .fill(look.fill.tile)
                    .child(look.icon_el(IconName::Pin, 18.0, kit.c.icon_muted)),
            )
            .child(
                text("No pinned shortcuts yet")
                    .font(scaled_font(look, kit.ty.ui_medium))
                    .color(kit.c.text_muted),
            )
            .child(
                text("Right-click any app or menu item to pin it here. Slots 1–9 map to Alt+1–9.")
                    .font(scaled_font(look, kit.ty.small))
                    .color(kit.c.text_weak),
            )
    } else {
        let mut grid_col = col()
            .key("startmenu-pinned-rows")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .px(16.0)
            .pb(8.0)
            .gap(PIN_TILE_GAP);

        let cols = state.pinned_cols();
        for (row_idx, chunk) in state.pinned_tiles.chunks(cols).enumerate() {
            let mut tile_row = row()
                .key(format!("startmenu-pinned-row-{row_idx}"))
                .w_full()
                .gap(PIN_TILE_GAP);

            for (col_idx, tile) in chunk.iter().enumerate() {
                let idx = row_idx * cols + col_idx;
                let selected =
                    state.home_focus == HomeFocus::Pinned && idx == state.pinned_selected;
                tile_row = tile_row.child(pinned_tile_visual(tile, selected, look));
            }
            grid_col = grid_col.child(tile_row);
        }
        grid_col
    };

    let pinned_col = col()
        .key("startmenu-pinned-col")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .child(pin_header)
        .child(pin_body)
        .child(pinned_preview_strip(state, look));

    row()
        .key("startmenu-home-body")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(menu_col)
        .child(v_hairline(look.border_subtle))
        .child(pinned_col)
}

fn component_browse_body(state: &StartMenuState, breadcrumbs: &[String], look: &KylverLook) -> El {
    let kit = &look.kit;
    let mut trail = row().gap(4.0).items_center().child(
        row()
            .key("startmenu-crumb-home")
            .px(6.0)
            .py(2.0)
            .radius(radius_px(look, 4.0))
            .child(
                text("HOME")
                    .font(scaled_font(look, look.ty.heading))
                    .color(kit.c.text_weak),
            ),
    );

    let last_idx = breadcrumbs.len().saturating_sub(1);
    for (idx, crumb) in breadcrumbs.iter().enumerate() {
        let is_last = idx == last_idx;
        trail = trail
            .child(look.icon_el(IconName::ChevronRight, 11.0, kit.c.icon_muted))
            .child(
                row()
                    .key(format!("startmenu-crumb-{idx}"))
                    .px(6.0)
                    .py(2.0)
                    .radius(radius_px(look, 4.0))
                    .child(
                        text(crumb.to_uppercase())
                            .font(scaled_font(look, look.ty.heading))
                            .color(if is_last {
                                kit.c.text_base
                            } else {
                                kit.c.text_weak
                            }),
                    ),
            );
    }

    let route_header = row()
        .key("startmenu-browse-header")
        .w_full()
        .px(12.0)
        .pt(10.0)
        .pb(6.0)
        .items_center()
        .child(trail)
        .child(spacer())
        .child(
            text(format!("{} items", state.browse_rows.len()))
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak),
        );

    let mut list_col = col()
        .key("startmenu-browse-rows")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(12.0)
        .pb(12.0)
        .gap(2.0);

    for (idx, item) in state.browse_rows.iter().take(12).enumerate() {
        let active = idx == state.browse_selected;
        let (is_active_theme, theme_preview) = row_theme_preview(state, &item.action_kind);
        list_col = list_col.child(display_list_row_visual(
            item,
            idx,
            active,
            is_active_theme,
            theme_preview,
            look,
        ));
    }

    col()
        .key("startmenu-browse-body")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(route_header)
        .child(list_col)
}

fn component_search_body(state: &StartMenuState, look: &KylverLook) -> El {
    if state.search_rows.is_empty() {
        return search_empty_state(state.is_command_mode(), look);
    }

    let mut list_col = col()
        .key("startmenu-search-rows")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(12.0)
        .py(8.0)
        .gap(2.0);

    let mut last_section: Option<SearchSection> = None;
    for (idx, SearchRow { section, row }) in state.search_rows.iter().take(12).enumerate() {
        if last_section != Some(*section) {
            list_col = list_col.child(section_label(section.title(), look));
            last_section = Some(*section);
        }
        let active = idx == state.search_selected;
        let (is_active_theme, theme_preview) = row_theme_preview(state, &row.action_kind);
        list_col = list_col.child(display_list_row_visual(
            row,
            idx,
            active,
            is_active_theme,
            theme_preview,
            look,
        ));
    }

    list_col
}

fn component_footer_bar(state: &StartMenuState, look: &KylverLook) -> El {
    let action_size = footer_action_size(state.config.layout);

    let settings_btn = footer_action_button(
        SETTINGS_BUTTON_KEY,
        "Settings (Ctrl+,)",
        FOOTER_SETTINGS_ICON,
        action_size,
        false,
        look,
    )
    .on_press(|host: &mut ComponentHost| {
        host.dispatch(ShellAction::OpenSettings(None));
        host.dispatch(ShellAction::HideLauncher);
    });

    let mut actions_row = row()
        .gap(4.0)
        .items_center()
        .child(settings_btn)
        .child(el().w(1.0).h(16.0).mx(4.0).fill(look.border_subtle));

    for (idx, action) in FOOTER_POWER_ACTIONS.iter().enumerate() {
        let session_action = session_power_action_for(action.kind);
        let default_skip =
            matches!(action.kind, PowerActionKind::Lock) || !state.config.confirm_power_actions;
        let btn = footer_action_button(
            format!("startmenu-power-{idx}"),
            action.label,
            footer_power_icon(action.kind),
            action_size,
            action.danger,
            look,
        )
        .on_press_tx(move |host: &mut ComponentHost, tx: &mut Tx| {
            host.dispatch(ShellAction::HideLauncher);
            host.dispatch(ShellAction::RequestSessionAction {
                action: session_action,
                skip_confirm: default_skip || tx.mods().shift,
            });
        });
        actions_row = actions_row.child(btn);
    }

    footer_bar_shell(state, look, actions_row)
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

fn attach_context_menu(
    state: &StartMenuState,
    look: &KylverLook,
    trigger: El,
    layer: &mut Vec<El>,
) -> El {
    let kit = context_menu_kit(look);
    let active_ctx = state
        .context_menu
        .as_ref()
        .filter(|ctx| state.is_context_menu_valid(ctx));
    let point = active_ctx.map(|m| m.point);
    let mut menu = context_menu("startmenu-ctx", trigger, point)
        .label("Item actions")
        .standard()
        .min_width(184.0)
        .modal_secondary_repost(true)
        .on_close_tx(|s: &mut StartMenuState, tx: &mut Tx| {
            s.close_context_menu();
            tx.focus(QUERY_FIELD_KEY, true);
        });

    if let Some(ctx) = active_ctx {
        let item_id = ctx.item_id.clone();
        let label = ctx.label.clone();
        let is_pinned = state.launcher.pins.is_pinned(&item_id);
        let open_label = if ctx.is_container { "Open" } else { "Launch" };

        match ctx.origin {
            ContextMenuOrigin::MenuItem => {
                if is_pinned {
                    let unpin_id = item_id.clone();
                    let unpin_label = label.clone();
                    menu = menu.item(
                        KitMenuItem::new("Unpin from Start")
                            .key("ctx-unpin")
                            .icon(icons::icon(IconName::PinOff))
                            .danger(true)
                            .on_select_tx(move |s: &mut StartMenuState, tx: &mut Tx| {
                                s.close_context_menu();
                                if s.unpin_item(&unpin_id) {
                                    s.status_hint = Some(format!("Unpinned {unpin_label}"));
                                }
                                tx.focus(QUERY_FIELD_KEY, true);
                            }),
                    );
                } else {
                    let pin_id = item_id.clone();
                    let pin_label = label.clone();
                    menu = menu.item(
                        KitMenuItem::new("Pin to Start")
                            .key("ctx-pin")
                            .icon(icons::icon(IconName::Pin))
                            .on_select_tx(move |s: &mut StartMenuState, tx: &mut Tx| {
                                s.close_context_menu();
                                if s.pin_item(&pin_id) {
                                    s.status_hint = Some(format!("Pinned {pin_label}"));
                                }
                                tx.focus(QUERY_FIELD_KEY, true);
                            }),
                    );
                }

                let launch_id = item_id;
                menu = menu.separator().item(
                    KitMenuItem::new(open_label)
                        .key("ctx-launch")
                        .icon(icons::icon(IconName::ChevronRight))
                        .on_select_tx(move |s: &mut StartMenuState, tx: &mut Tx| {
                            let skip_confirm = tx.mods().shift;
                            s.close_context_menu();
                            s.activate_item_by_id_with_confirm(&launch_id, skip_confirm, Some(tx));
                        }),
                );
            }
            ContextMenuOrigin::PinnedTile { .. } => {
                let launch_id = item_id.clone();
                menu = menu
                    .item(
                        KitMenuItem::new(open_label)
                            .key("ctx-launch")
                            .icon(icons::icon(IconName::ChevronRight))
                            .on_select_tx(move |s: &mut StartMenuState, tx: &mut Tx| {
                                let skip_confirm = tx.mods().shift;
                                s.close_context_menu();
                                s.activate_item_by_id_with_confirm(
                                    &launch_id,
                                    skip_confirm,
                                    Some(tx),
                                );
                            }),
                    )
                    .separator()
                    .item(
                        KitMenuItem::new("Unpin from Start")
                            .key("ctx-unpin")
                            .icon(icons::icon(IconName::PinOff))
                            .danger(true)
                            .on_select_tx(move |s: &mut StartMenuState, tx: &mut Tx| {
                                s.close_context_menu();
                                if s.unpin_item(&item_id) {
                                    s.status_hint = Some(format!("Unpinned {label}"));
                                }
                                tx.focus(QUERY_FIELD_KEY, true);
                            }),
                    );
            }
        }
    }

    menu.build(&kit, layer)
}

fn command_mode_pill(look: &KylverLook) -> El {
    let kit = &look.kit;
    row()
        .key("startmenu-command-mode-pill")
        .px(8.0)
        .py(3.0)
        .gap(4.0)
        .items_center()
        .radius(radius_px(look, 4.0))
        .fill(kit.alpha(look.accent, 0.16))
        .border(1.0, kit.alpha(look.border_accent, 0.45))
        .child(look.icon_el(IconName::Terminal, 11.0, kit.c.icon_accent))
        .child(
            text("Run Command")
                .font(scaled_font(look, kit.ty.small_medium))
                .color(kit.c.text_accent),
        )
}

fn header_bar(state: &StartMenuState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let is_omacast = state.config.layout == LauncherLayout::Omacast;
    let command_mode = state.is_command_mode();

    let placeholder = match &state.mode {
        ViewMode::Home => "Search apps, windows, files, math, or > command...".to_owned(),
        ViewMode::Browse { .. } => format!("Search {}...", state.header_title()),
    };

    let search_icon = look.icon_el(
        if command_mode {
            IconName::Terminal
        } else {
            IconName::Search
        },
        if is_omacast { 17.0 } else { 15.0 },
        kit.c.icon_accent,
    );

    let input_font = scaled_font(
        look,
        if is_omacast {
            TextStyle {
                size: 15.0,
                ..kit.ty.ui
            }
            .lh(22.0)
        } else {
            kit.ty.ui
        },
    );

    let field = text_input(&state.query, input_font)
        .single_line()
        .key(QUERY_FIELD_KEY)
        .label("Search launcher")
        .placeholder(placeholder, kit.c.text_weak)
        .color(kit.c.text_strong)
        .caret(kit.c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(|s: &mut StartMenuState| &mut s.query)
        .on_input_change(|s: &mut StartMenuState, _tx: &mut Tx| s.on_query_changed())
        .on_input_key(|s: &mut StartMenuState, ev: &KeyEvent, tx: &mut Tx| s.handle_key(ev, tx));

    let right_adornment = if !state.query.text.is_empty() {
        let clear_btn = row()
            .key("startmenu-clear-btn")
            .role("button")
            .label("Clear search")
            .px(6.0)
            .py(3.0)
            .items_center()
            .radius(radius_px(look, 3.0))
            .hover(kit.c.hover)
            .cursor(Cursor::Pointer)
            .on_press_tx(|s: &mut StartMenuState, tx: &mut Tx| s.clear_query(Some(tx)))
            .child(look.icon_el(IconName::Close, 13.0, kit.c.icon_muted));
        if command_mode {
            row()
                .gap(6.0)
                .items_center()
                .child(command_mode_pill(look))
                .child(clear_btn)
        } else {
            clear_btn
        }
    } else if !matches!(state.mode, ViewMode::Home) {
        row()
            .key("startmenu-home-btn")
            .role("button")
            .label("Back to Home")
            .px(8.0)
            .py(3.0)
            .gap(4.0)
            .items_center()
            .radius(radius_px(look, 3.0))
            .fill(muted_pill_fill(look))
            .border(1.0, kit.c.border_muted)
            .hover(kit.c.hover)
            .cursor(Cursor::Pointer)
            .on_press_tx(|s: &mut StartMenuState, tx: &mut Tx| s.return_home(Some(tx)))
            .child(look.icon_el(IconName::ChevronLeft, 12.0, kit.c.text_muted))
            .child(
                text("Home")
                    .font(scaled_font(look, kit.ty.small_medium))
                    .color(kit.c.text_muted),
            )
    } else {
        row()
            .px(7.0)
            .py(3.0)
            .items_center()
            .radius(radius_px(look, 4.0))
            .fill(control_surface_fill(look))
            .border(1.0, kit.c.border_muted)
            .child(
                text("Super Space")
                    .font(scaled_font(look, kit.ty.small))
                    .color(kit.c.text_weak),
            )
    };

    if is_omacast {
        return row()
            .key("startmenu-header")
            .w_full()
            .min_h((56.0 * look.font_scale().max(1.0)).round())
            .px(20.0)
            .gap(12.0)
            .items_center()
            .child(search_icon)
            .child(field)
            .child(right_adornment);
    }

    let search_box = row()
        .key("startmenu-search-box")
        .w_full()
        .min_h((42.0 * look.font_scale().max(1.0)).round())
        .px(12.0)
        .gap(10.0)
        .items_center()
        .radius(radius_px(look, 6.0))
        .fill(control_surface_fill(look))
        .border(1.0, kit.c.border_base)
        .child(search_icon)
        .child(field)
        .child(right_adornment);

    row()
        .key("startmenu-header")
        .w_full()
        .px(16.0)
        .py(14.0)
        .child(search_box)
}

fn home_body(state: &StartMenuState, look: &KylverLook) -> El {
    row()
        .key("startmenu-home-body")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(menu_column(state, look))
        .child(v_hairline(look.border_subtle))
        .child(pinned_column(state, look))
}

fn menu_column(state: &StartMenuState, look: &KylverLook) -> El {
    let kit = &look.kit;

    let col_header = if state.is_in_subfolder() {
        let title = state.menu_folder_title();
        let back_btn = row()
            .key("startmenu-menu-back")
            .role("button")
            .label(format!("Back from {title}"))
            .px(6.0)
            .py(3.0)
            .gap(4.0)
            .items_center()
            .radius(radius_px(look, 4.0))
            .hover(kit.c.hover)
            .cursor(Cursor::Pointer)
            .shrink()
            .min_w(0.0)
            .on_press_tx(|s: &mut StartMenuState, tx: &mut Tx| {
                s.leave_menu_folder(Some(tx));
            })
            .child(look.icon_el(IconName::ChevronLeft, 13.0, kit.c.icon_accent))
            .child(
                text(title.to_uppercase())
                    .font(scaled_font(look, look.ty.heading))
                    .color(kit.c.text_base)
                    .truncate()
                    .min_w(0.0),
            );

        let count = state.tree_rows.len();
        let count_label = if count == 1 {
            "1 item".to_owned()
        } else {
            format!("{count} items")
        };

        row()
            .w_full()
            .pl(10.0)
            .pr(16.0)
            .pt(12.0)
            .pb(9.0)
            .gap(8.0)
            .items_center()
            .child(back_btn)
            .child(spacer())
            .child(
                text(count_label)
                    .font(scaled_font(look, kit.ty.small))
                    .color(kit.c.text_weak),
            )
    } else {
        let all_apps_btn = row()
            .key("startmenu-all-apps-btn")
            .role("button")
            .label("All apps")
            .px(10.0)
            .py(4.0)
            .gap(4.0)
            .items_center()
            .radius(radius_px(look, 4.0))
            .fill(control_surface_fill(look))
            .border(1.0, kit.c.border_base)
            .hover(kit.c.hover)
            .cursor(Cursor::Pointer)
            .on_press_tx(|s: &mut StartMenuState, tx: &mut Tx| s.open_all_apps(Some(tx)))
            .child(
                text("All apps")
                    .font(scaled_font(look, kit.ty.small_medium))
                    .color(kit.c.text_base),
            )
            .child(look.icon_el(IconName::ChevronRight, 12.0, kit.c.icon_muted));

        row()
            .w_full()
            .px(16.0)
            .pt(14.0)
            .pb(10.0)
            .items_center()
            .child(
                text("KYLVER")
                    .font(scaled_font(look, look.ty.heading))
                    .color(kit.c.text_weak),
            )
            .child(spacer())
            .child(all_apps_btn)
    };

    let mut list_col = col()
        .key("startmenu-menu-rows")
        .w_full()
        .px(8.0)
        .pb(12.0)
        .gap(2.0);

    if state.tree_rows.is_empty() {
        list_col = list_col.child(
            row().px(10.0).py(12.0).child(
                text("No menu items available")
                    .font(scaled_font(look, kit.ty.small))
                    .color(kit.c.text_weak),
            ),
        );
    } else {
        for (idx, item) in state.tree_rows.iter().enumerate() {
            let selected = state.home_focus == HomeFocus::Menu && idx == state.tree_selected;
            list_col = list_col.child(tree_row(item, idx, selected, state.recent_expanded, look));
        }
    }

    let viewport = col()
        .key(MENU_VIEWPORT_KEY)
        .role("listbox")
        .label("Kylver menu")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_scroll_offset(state.menu_bar.watch())
        .preserve_focus_on_press(true)
        .child(list_col);

    let scrolled = bounded_scroll_with_bar::<StartMenuState>(
        viewport,
        &state.menu_bar,
        "startmenu-menu-scrollbar",
        MENU_VIEWPORT_KEY,
        startmenu_bar_look(look),
    )
    .grow(1.0);

    let col_width = match state.config.layout {
        LauncherLayout::StartMenu => MENU_COL_WIDTH,
        LauncherLayout::Omacast => OMACAST_MENU_COL_WIDTH,
    };

    col()
        .key("startmenu-menu-col")
        .w(col_width)
        .h_full()
        .child(col_header)
        .child(scrolled)
}

fn tree_row_visual(item: &TreeRow, selected: bool, recent_expanded: bool, look: &KylverLook) -> El {
    let kit = &look.kit;

    let base_row_height = match &item.row_kind {
        TreeRowKind::RecentFile(_) => 42.0,
        TreeRowKind::Menu | TreeRowKind::RecentFolder => 38.0,
    };
    let row_height = (base_row_height * look.font_scale().max(1.0)).round();

    let mut row_el = row()
        .key(tree_row_key(&item.item_id))
        .role("option")
        .label(item.label.clone())
        .w_full()
        .min_h(row_height)
        .px(10.0)
        .gap(10.0)
        .items_center()
        .radius(radius_px(look, 4.0));

    match &item.row_kind {
        TreeRowKind::RecentFolder => {
            let chevron = if recent_expanded {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            };
            let chevron_color = if selected || recent_expanded {
                kit.c.icon_accent
            } else {
                kit.c.icon_muted
            };
            row_el = row_el
                .child(
                    row()
                        .w(26.0)
                        .h(26.0)
                        .center()
                        .a11y_hidden()
                        .child(look.icon_el(IconName::Clock, 16.0, kit.c.icon_accent)),
                )
                .child(
                    text(item.label.clone())
                        .font(scaled_font(
                            look,
                            TextStyle {
                                weight: kit.ty.ui_medium.weight,
                                ..kit.ty.ui_compact
                            },
                        ))
                        .color(kit.c.text_base)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    text(item.child_count.to_string())
                        .font(scaled_font(look, kit.ty.small))
                        .color(kit.c.text_weak),
                )
                .child(look.icon_el(chevron, 12.0, chevron_color));
        }
        TreeRowKind::RecentFile(file) => {
            let icon_name = recent_file_icon(&file.name, file.is_dir);
            let file_tile = row()
                .w(24.0)
                .h(24.0)
                .center()
                .radius(radius_px(look, 4.0))
                .fill(look.fill.tile)
                .a11y_hidden()
                .child(look.icon_el(icon_name, 14.0, kit.c.icon_muted));

            let meta_col = col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(file.name.clone())
                        .font(scaled_font(
                            look,
                            TextStyle {
                                weight: if selected {
                                    kit.ty.ui_medium.weight
                                } else {
                                    kit.ty.ui.weight
                                },
                                ..kit.ty.ui_compact
                            },
                        ))
                        .color(kit.c.text_base)
                        .truncate(),
                )
                .child(
                    text(file.subtitle())
                        .font(scaled_font(look, kit.ty.small))
                        .color(kit.c.text_weak)
                        .truncate_middle(),
                );

            row_el = row_el.pl(24.0).child(file_tile).child(meta_col);
        }
        TreeRowKind::Menu => {
            let icon_spec = icons::resolve_app_icon(
                &item.item_id,
                &item.app_id,
                &item.label,
                item.is_folder,
                item.badge == AppBadge::Tui,
                item.badge == AppBadge::WebApp,
            );

            if item.is_folder {
                let folder_icon = if item.parent_id == "root" {
                    icons::render_icon(icon_spec.art, 16.0, kit.c.icon_accent)
                } else {
                    look.icon_el(IconName::Folder, 15.0, kit.c.icon_accent)
                };
                let chevron_color = if selected {
                    kit.c.icon_accent
                } else {
                    kit.c.icon_muted
                };

                row_el = row_el
                    .child(
                        row()
                            .w(26.0)
                            .h(26.0)
                            .center()
                            .a11y_hidden()
                            .child(folder_icon),
                    )
                    .child(
                        text(item.label.clone())
                            .font(scaled_font(
                                look,
                                TextStyle {
                                    weight: kit.ty.ui_medium.weight,
                                    ..kit.ty.ui_compact
                                },
                            ))
                            .color(kit.c.text_base)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    );
                if item.pinned {
                    row_el = row_el.child(badge_pill("PIN", look, true));
                }
                row_el = row_el
                    .child(
                        text(item.child_count.to_string())
                            .font(scaled_font(look, kit.ty.small))
                            .color(kit.c.text_weak),
                    )
                    .child(look.icon_el(IconName::ChevronRight, 12.0, chevron_color));
            } else {
                let icon_tile =
                    app_icon_tile(look, icon_spec, &item.label, selected || item.active_theme);

                row_el = row_el.child(icon_tile).child(
                    text(item.label.clone())
                        .font(scaled_font(
                            look,
                            TextStyle {
                                weight: if selected {
                                    kit.ty.ui_medium.weight
                                } else {
                                    kit.ty.ui.weight
                                },
                                ..kit.ty.ui_compact
                            },
                        ))
                        .color(kit.c.text_base)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                );

                if let (LauncherActionKind::SwitchTheme { preset }, Some(palette)) =
                    (&item.action_kind, item.theme_palette.as_ref())
                {
                    row_el = row_el.child(theme_palette_swatch_el(
                        preset,
                        palette,
                        item.active_theme,
                        look,
                    ));
                }

                if item.active_theme {
                    row_el = row_el.child(look.icon_el(IconName::Check, 13.0, kit.c.icon_accent));
                }
                if item.pinned {
                    row_el = row_el.child(badge_pill("PIN", look, true));
                }
                if let Some(badge) = short_badge_label(item.badge) {
                    row_el = row_el.child(badge_pill(badge, look, false));
                }
            }
        }
    }

    apply_row_selection(row_el, selected, look)
}

fn tree_row(
    item: &TreeRow,
    idx: usize,
    selected: bool,
    recent_expanded: bool,
    look: &KylverLook,
) -> El {
    let kit = &look.kit;
    let mut row_el = tree_row_visual(item, selected, recent_expanded, look);

    row_el = row_el
        .cursor(Cursor::Pointer)
        .press_fill(kit.c.pressed)
        .on_pointer_move_local(
            move |s: &mut StartMenuState, ev: PointerEvent, tx: &mut Tx| {
                if !s.hover_tree_row(idx, ev.window()) {
                    tx.live_only();
                }
            },
        )
        .on_press_tx(move |s: &mut StartMenuState, tx: &mut Tx| {
            let skip_confirm = tx.mods().shift;
            s.home_focus = HomeFocus::Menu;
            s.tree_selected = idx;
            s.activate_tree_row_with_confirm(idx, skip_confirm, Some(tx));
        });

    if matches!(item.row_kind, TreeRowKind::Menu) {
        let ctx_id = item.item_id.clone();
        let ctx_label = item.label.clone();
        let is_container = item.is_folder;
        row_el = row_el.on_secondary_press(
            move |s: &mut StartMenuState, point: PointerPress, _tx: &mut Tx| {
                s.home_focus = HomeFocus::Menu;
                s.tree_selected = idx;
                s.open_context_menu(
                    ctx_id.clone(),
                    ctx_label.clone(),
                    is_container,
                    ContextMenuOrigin::MenuItem,
                    point,
                );
            },
        );
    }

    row_el
}

fn pinned_column(state: &StartMenuState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let pin_count = state.pinned_tiles.len();

    let header_meta = if pin_count == 0 {
        "Optional".to_owned()
    } else {
        format!("{pin_count} · Alt 1-9")
    };

    let col_header = row()
        .w_full()
        .px(16.0)
        .pt(14.0)
        .pb(10.0)
        .items_center()
        .child(
            text("PINNED")
                .font(scaled_font(look, look.ty.heading))
                .color(kit.c.text_weak),
        )
        .child(spacer())
        .child(
            text(header_meta)
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak),
        );

    let body_area = if state.pinned_tiles.is_empty() {
        col()
            .key("startmenu-pinned-empty")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .px(24.0)
            .gap(8.0)
            .center()
            .child(
                row()
                    .w(40.0)
                    .h(40.0)
                    .center()
                    .radius(radius_px(look, 6.0))
                    .fill(look.fill.tile)
                    .child(look.icon_el(IconName::Pin, 18.0, kit.c.icon_muted)),
            )
            .child(
                text("No pinned shortcuts yet")
                    .font(scaled_font(look, kit.ty.ui_medium))
                    .color(kit.c.text_muted),
            )
            .child(
                text("Right-click any app or menu item to pin it here. Slots 1–9 map to Alt+1–9.")
                    .font(scaled_font(look, kit.ty.small))
                    .color(kit.c.text_weak),
            )
    } else if state.config.pinned_layout == PinnedLayout::List {
        let mut list_col = col()
            .key("startmenu-pinned-list")
            .w_full()
            .px(12.0)
            .pb(8.0)
            .gap(3.0);

        for (idx, tile) in state.pinned_tiles.iter().enumerate() {
            let selected = state.home_focus == HomeFocus::Pinned && idx == state.pinned_selected;
            list_col = list_col.child(pinned_list_row(tile, idx, selected, look));
        }

        let viewport = col()
            .key(PINNED_VIEWPORT_KEY)
            .role("listbox")
            .label("Pinned applications and shortcuts")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .on_scroll_offset(state.pinned_bar.watch())
            .preserve_focus_on_press(true)
            .child(list_col);

        bounded_scroll_with_bar::<StartMenuState>(
            viewport,
            &state.pinned_bar,
            "startmenu-pinned-scrollbar",
            PINNED_VIEWPORT_KEY,
            startmenu_bar_look(look),
        )
        .grow(1.0)
    } else {
        let mut grid_col = col()
            .key("startmenu-pinned-rows")
            .w_full()
            .px(16.0)
            .pb(8.0)
            .gap(PIN_TILE_GAP);

        let cols = state.pinned_cols();
        for (row_idx, chunk) in state.pinned_tiles.chunks(cols).enumerate() {
            let mut tile_row = row()
                .key(format!("startmenu-pinned-row-{row_idx}"))
                .w_full()
                .gap(PIN_TILE_GAP);

            for (col_idx, tile) in chunk.iter().enumerate() {
                let idx = row_idx * cols + col_idx;
                let selected =
                    state.home_focus == HomeFocus::Pinned && idx == state.pinned_selected;
                tile_row = tile_row.child(pinned_tile(tile, idx, selected, look));
            }
            grid_col = grid_col.child(tile_row);
        }

        let viewport = col()
            .key(PINNED_VIEWPORT_KEY)
            .role("grid")
            .label("Pinned applications and shortcuts")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .on_scroll_offset(state.pinned_bar.watch())
            .preserve_focus_on_press(true)
            .child(grid_col);

        bounded_scroll_with_bar::<StartMenuState>(
            viewport,
            &state.pinned_bar,
            "startmenu-pinned-scrollbar",
            PINNED_VIEWPORT_KEY,
            startmenu_bar_look(look),
        )
        .grow(1.0)
    };

    col()
        .key("startmenu-pinned-col")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .child(col_header)
        .child(body_area)
        .child(pinned_preview_strip(state, look))
}

fn pinned_list_row(tile: &PinnedTile, idx: usize, selected: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    let is_container = matches!(tile.kind, MenuKind::Menu | MenuKind::Link);
    let icon_spec = icons::resolve_app_icon(
        &tile.item_id,
        &tile.app_id,
        &tile.label,
        is_container,
        tile.badge == AppBadge::Tui,
        tile.badge == AppBadge::WebApp,
    );

    let tooltip = match tile.shortcut {
        Some(key) => format!("{} (Alt+{key})", tile.label),
        None => tile.label.clone(),
    };

    let icon_tile = app_icon_tile(look, icon_spec, &tile.label, selected);
    let mut text_col = col().grow(1.0).shrink().min_w(0.0).gap(1.0).child(
        text(tile.label.clone())
            .font(scaled_font(
                look,
                TextStyle {
                    weight: if selected {
                        kit.ty.ui_medium.weight
                    } else {
                        kit.ty.ui.weight
                    },
                    ..kit.ty.ui_compact
                },
            ))
            .color(if selected {
                kit.c.text_strong
            } else {
                kit.c.text_base
            })
            .truncate(),
    );
    if !tile.detail.is_empty() {
        text_col = text_col.child(
            text(tile.detail.clone())
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak)
                .truncate(),
        );
    }

    let mut row_el = row()
        .key(pinned_tile_key(&tile.item_id))
        .role("option")
        .label(tooltip.clone())
        .help(tooltip)
        .w_full()
        .min_h((40.0 * look.font_scale().max(1.0)).round())
        .px(10.0)
        .py(6.0)
        .gap(10.0)
        .items_center()
        .radius(radius_px(look, 6.0))
        .child(icon_tile)
        .child(text_col);

    if let Some(digit) = tile.shortcut {
        row_el = row_el.child(
            row()
                .px(6.0)
                .py(2.0)
                .radius(radius_px(look, 4.0))
                .fill(if selected {
                    kit.alpha(look.accent, 0.20)
                } else {
                    muted_pill_fill(look)
                })
                .child(
                    text(format!("Alt+{digit}"))
                        .font(scaled_font(look, kit.ty.small))
                        .color(if selected {
                            kit.c.text_accent
                        } else {
                            kit.c.text_weak
                        }),
                ),
        );
    }

    row_el = apply_row_selection(row_el, selected, look);

    let ctx_id = tile.item_id.clone();
    let ctx_label = tile.label.clone();

    row_el
        .cursor(Cursor::Pointer)
        .press_fill(kit.c.pressed)
        .on_pointer_move_local(
            move |s: &mut StartMenuState, ev: PointerEvent, tx: &mut Tx| {
                if !s.hover_pinned_tile(idx, ev.window()) {
                    tx.live_only();
                }
            },
        )
        .on_press_tx(move |s: &mut StartMenuState, tx: &mut Tx| {
            let skip_confirm = tx.mods().shift;
            s.home_focus = HomeFocus::Pinned;
            s.pinned_selected = idx;
            s.activate_pinned_tile_with_confirm(idx, skip_confirm, Some(tx));
        })
        .on_secondary_press(
            move |s: &mut StartMenuState, point: PointerPress, _tx: &mut Tx| {
                s.home_focus = HomeFocus::Pinned;
                s.pinned_selected = idx;
                s.open_context_menu(
                    ctx_id.clone(),
                    ctx_label.clone(),
                    is_container,
                    ContextMenuOrigin::PinnedTile { index: idx },
                    point,
                );
            },
        )
}

fn pinned_tile_visual(tile: &PinnedTile, selected: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    let is_container = matches!(tile.kind, MenuKind::Menu | MenuKind::Link);
    let icon_spec = icons::resolve_app_icon(
        &tile.item_id,
        &tile.app_id,
        &tile.label,
        is_container,
        tile.badge == AppBadge::Tui,
        tile.badge == AppBadge::WebApp,
    );

    let tooltip = match tile.shortcut {
        Some(key) => format!("{} (Alt+{key})", tile.label),
        None => tile.label.clone(),
    };

    let (tile_fill, title_color, icon_color, shortcut_color) = if selected {
        (
            TableStyle::from_kit(kit).selected,
            kit.c.text_strong,
            kit.c.icon_accent,
            kit.c.text_accent,
        )
    } else {
        (
            look.fill.tile,
            kit.c.text_base,
            kit.c.icon_base,
            kit.c.text_weak,
        )
    };

    let label_slot_h = (16.0 * look.font_scale().max(1.0)).ceil();
    let top_label = row().w_full().min_h(label_slot_h).center().child(
        text(tile.label.clone())
            .font(scaled_font(
                look,
                TextStyle {
                    size: 11.5,
                    weight: if selected {
                        kit.ty.ui_medium.weight
                    } else {
                        kit.ty.small_medium.weight
                    },
                    ..kit.ty.small_medium
                },
            ))
            .color(title_color)
            .truncate()
            .min_w(0.0),
    );

    let center_icon = if icon_spec.branded_tile {
        row()
            .w(38.0)
            .h(38.0)
            .center()
            .radius(radius_px(look, 6.0))
            .fill(kit.c.text_base)
            .a11y_hidden()
            .child(icons::render_icon(
                icon_spec.art,
                22.0,
                look.transparency.opaque(look.bg_base),
            ))
    } else if icon_spec.name == IconName::AppWindow {
        // Monogram badge for apps without a dedicated Lucide icon.
        row()
            .w(38.0)
            .h(38.0)
            .center()
            .radius(radius_px(look, 6.0))
            .fill(kit.alpha(look.accent, if selected { 0.24 } else { 0.14 }))
            .border(
                1.0,
                kit.alpha(look.accent, if selected { 0.55 } else { 0.28 }),
            )
            .a11y_hidden()
            .child(
                text(monogram_for(&tile.label))
                    .font(scaled_font(
                        look,
                        TextStyle {
                            size: 13.0,
                            weight: 700.0,
                            ..kit.ty.ui
                        },
                    ))
                    .color(if selected {
                        look.text_accent
                    } else {
                        look.text_strong
                    }),
            )
    } else {
        icons::render_icon(icon_spec.art, 26.0, icon_color)
    };

    let icon_slot = row()
        .w_full()
        .grow(1.0)
        .center()
        .a11y_hidden()
        .child(center_icon);

    let bottom_hint = if let Some(digit) = tile.shortcut {
        row()
            .w_full()
            .min_h(label_slot_h)
            .center()
            .a11y_hidden()
            .child(
                text(format!("Alt+{digit}"))
                    .font(scaled_font(
                        look,
                        TextStyle {
                            size: 10.5,
                            weight: 600.0,
                            ..kit.ty.small
                        },
                    ))
                    .color(shortcut_color),
            )
    } else {
        row().w_full().min_h(label_slot_h).a11y_hidden()
    };

    let mut cell = col()
        .key(pinned_tile_key(&tile.item_id))
        .role("gridcell")
        .label(tooltip.clone())
        .help(tooltip)
        .w(PIN_TILE_WIDTH)
        .h(PIN_TILE_HEIGHT)
        .px(10.0)
        .py(9.0)
        .gap(4.0)
        .items_center()
        .radius(radius_px(look, 6.0))
        .fill(tile_fill)
        .child(top_label)
        .child(icon_slot)
        .child(bottom_hint);

    if selected {
        cell = cell.outline(1.0, -1.0, kit.c.border_focus);
    } else {
        cell = cell.border(1.0, kit.c.border_muted);
    }

    cell
}

fn pinned_tile(tile: &PinnedTile, idx: usize, selected: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    let is_container = matches!(tile.kind, MenuKind::Menu | MenuKind::Link);
    let cell = pinned_tile_visual(tile, selected, look);
    let ctx_id = tile.item_id.clone();
    let ctx_label = tile.label.clone();

    cell.cursor(Cursor::Pointer)
        .press_fill(kit.c.pressed)
        .press_scale(0.97)
        .on_pointer_move_local(
            move |s: &mut StartMenuState, ev: PointerEvent, tx: &mut Tx| {
                if !s.hover_pinned_tile(idx, ev.window()) {
                    tx.live_only();
                }
            },
        )
        .on_press_tx(move |s: &mut StartMenuState, tx: &mut Tx| {
            let skip_confirm = tx.mods().shift;
            s.home_focus = HomeFocus::Pinned;
            s.pinned_selected = idx;
            s.activate_pinned_tile_with_confirm(idx, skip_confirm, Some(tx));
        })
        .on_secondary_press(
            move |s: &mut StartMenuState, point: PointerPress, _tx: &mut Tx| {
                s.home_focus = HomeFocus::Pinned;
                s.pinned_selected = idx;
                s.open_context_menu(
                    ctx_id.clone(),
                    ctx_label.clone(),
                    is_container,
                    ContextMenuOrigin::PinnedTile { index: idx },
                    point,
                );
            },
        )
}

fn pinned_preview_strip(state: &StartMenuState, look: &KylverLook) -> El {
    let kit = &look.kit;

    let mut strip = row()
        .key("startmenu-pinned-preview")
        .w_full()
        .h(32.0)
        .px(16.0)
        .pb(6.0)
        .gap(6.0)
        .items_center();

    if let Some(tile) = state.previewed_pin() {
        strip = strip.child(
            text(tile.label.clone())
                .font(scaled_font(look, kit.ty.small_medium))
                .color(kit.c.text_base)
                .truncate(),
        );
        if !tile.detail.is_empty() {
            strip = strip.child(
                text(format!("· {}", tile.detail))
                    .font(scaled_font(look, kit.ty.small))
                    .color(kit.c.text_weak)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );
        } else {
            strip = strip.child(spacer());
        }
        if let Some(digit) = tile.shortcut {
            strip = strip.child(
                text(format!("Alt+{digit}"))
                    .font(scaled_font(look, kit.ty.small_medium))
                    .color(kit.c.text_accent),
            );
        }
    } else if !state.pinned_tiles.is_empty() {
        strip = strip.child(
            text("Right-click tiles to unpin · Tab switches columns")
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak),
        );
    }

    strip
}

fn browse_body(state: &StartMenuState, breadcrumbs: &[String], look: &KylverLook) -> El {
    let kit = &look.kit;

    let mut trail = row().gap(4.0).items_center().child(
        row()
            .key("startmenu-crumb-home")
            .role("button")
            .label("Home")
            .px(6.0)
            .py(2.0)
            .radius(radius_px(look, 4.0))
            .hover(kit.c.hover)
            .cursor(Cursor::Pointer)
            .on_press_tx(|s: &mut StartMenuState, tx: &mut Tx| s.return_home(Some(tx)))
            .child(
                text("HOME")
                    .font(scaled_font(look, look.ty.heading))
                    .color(kit.c.text_weak),
            ),
    );

    let last_idx = breadcrumbs.len().saturating_sub(1);
    for (idx, crumb) in breadcrumbs.iter().enumerate() {
        let is_last = idx == last_idx;
        trail = trail.child(look.icon_el(IconName::ChevronRight, 11.0, kit.c.icon_muted));
        let mut crumb_el = row()
            .key(format!("startmenu-crumb-{idx}"))
            .px(6.0)
            .py(2.0)
            .radius(radius_px(look, 4.0))
            .child(
                text(crumb.to_uppercase())
                    .font(scaled_font(look, look.ty.heading))
                    .color(if is_last {
                        kit.c.text_base
                    } else {
                        kit.c.text_weak
                    }),
            );
        if !is_last {
            crumb_el = crumb_el
                .role("button")
                .label(crumb.clone())
                .hover(kit.c.hover)
                .cursor(Cursor::Pointer)
                .on_press_tx(move |s: &mut StartMenuState, tx: &mut Tx| {
                    s.jump_to_breadcrumb(idx, Some(tx));
                });
        }
        trail = trail.child(crumb_el);
    }

    let route_header = row()
        .key("startmenu-browse-header")
        .w_full()
        .px(12.0)
        .pt(10.0)
        .pb(6.0)
        .items_center()
        .child(trail)
        .child(spacer())
        .child(
            text(format!("{} items", state.browse_rows.len()))
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak),
        );

    if state.browse_rows.is_empty() {
        return col().w_full().grow(1.0).child(route_header).child(
            col().w_full().grow(1.0).center().child(
                text("No items in this view")
                    .font(scaled_font(look, kit.ty.ui))
                    .color(kit.c.text_weak),
            ),
        );
    }

    let mut list_col = col()
        .key("startmenu-browse-rows")
        .w_full()
        .px(12.0)
        .pb(12.0)
        .gap(2.0);

    for (idx, item) in state.browse_rows.iter().enumerate() {
        let active = idx == state.browse_selected;
        let (is_active_theme, theme_preview) = row_theme_preview(state, &item.action_kind);
        list_col = list_col.child(display_list_row(
            item,
            idx,
            active,
            is_active_theme,
            theme_preview,
            look,
            ListRowTarget::Browse,
        ));
    }

    col()
        .key("startmenu-browse-body")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(route_header)
        .child(scroll_viewport(
            state,
            look,
            LIST_VIEWPORT_KEY,
            "Browse items",
            list_col,
        ))
}

fn search_empty_state(command_mode: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    let (icon, message) = if command_mode {
        (
            IconName::Terminal,
            "Type a command to run · Tab completes $PATH · Shift+Enter runs in terminal",
        )
    } else {
        (
            IconName::Search,
            "No matching apps, open windows, files, or actions",
        )
    };
    col()
        .key("startmenu-search-empty")
        .w_full()
        .grow(1.0)
        .center()
        .gap(6.0)
        .child(look.icon_el(icon, 22.0, kit.c.icon_muted))
        .child(
            text(message)
                .font(scaled_font(look, kit.ty.ui))
                .color(kit.c.text_weak),
        )
}

fn search_body(state: &StartMenuState, look: &KylverLook) -> El {
    if state.search_rows.is_empty() {
        return search_empty_state(state.is_command_mode(), look);
    }

    let mut list_col = col()
        .key("startmenu-search-rows")
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(2.0);

    let mut last_section: Option<SearchSection> = None;
    for (idx, SearchRow { section, row }) in state.search_rows.iter().enumerate() {
        if last_section != Some(*section) {
            list_col = list_col.child(section_label(section.title(), look));
            last_section = Some(*section);
        }
        let active = idx == state.search_selected;
        let (is_active_theme, theme_preview) = row_theme_preview(state, &row.action_kind);
        list_col = list_col.child(display_list_row(
            row,
            idx,
            active,
            is_active_theme,
            theme_preview,
            look,
            ListRowTarget::Search,
        ));
    }

    scroll_viewport(state, look, LIST_VIEWPORT_KEY, "Search results", list_col)
}

fn scroll_viewport(
    state: &StartMenuState,
    look: &KylverLook,
    key: &'static str,
    label: &'static str,
    content: El,
) -> El {
    let viewport = col()
        .key(key)
        .role("listbox")
        .label(label)
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_scroll_offset(state.list_bar.watch())
        .preserve_focus_on_press(true)
        .child(content);

    bounded_scroll_with_bar::<StartMenuState>(
        viewport,
        &state.list_bar,
        "startmenu-list-scrollbar",
        key,
        startmenu_bar_look(look),
    )
    .grow(1.0)
}

fn section_label(label: &str, look: &KylverLook) -> El {
    row().w_full().px(10.0).pt(8.0).pb(4.0).child(
        text(label.to_owned())
            .font(scaled_font(look, look.ty.heading))
            .color(look.kit.c.text_weak),
    )
}

#[derive(Clone, Copy)]
enum ListRowTarget {
    Search,
    Browse,
}

fn calculator_result_card_visual(
    item: &DisplayRow,
    idx: usize,
    active: bool,
    look: &KylverLook,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;

    let card_fill = if active {
        kit.alpha(c.bg_accent, 0.12)
    } else {
        control_surface_fill(look)
    };
    let card_border = if active {
        look.border_accent
    } else {
        c.border_muted
    };
    let tile_ink = readable_accent_ink(look, card_fill, c.bg_accent, c.bg_accent, c.bg_accent);

    let icon_tile = row()
        .w(40.0)
        .h(40.0)
        .center()
        .radius(radius_px(look, 8.0))
        .fill(c.bg_accent)
        .a11y_hidden()
        .child(look.icon_el(IconName::Calculator, 20.0, tile_ink));

    let mut center_col = col().grow(1.0).shrink().min_w(0.0).gap(2.0).child(
        text(item.label.clone())
            .font(scaled_font(
                look,
                TextStyle {
                    size: 20.0,
                    weight: 700.0,
                    ..kit.ty.ui
                }
                .lh(26.0),
            ))
            .color(c.text_strong)
            .truncate(),
    );

    if !item.detail.is_empty() {
        center_col = center_col.child(
            text(item.detail.clone())
                .font(scaled_font(look, kit.ty.small))
                .color(c.text_muted)
                .truncate(),
        );
    }

    if !item.path.is_empty() {
        center_col = center_col.child(
            text(item.path.clone())
                .font(scaled_font(
                    look,
                    TextStyle {
                        size: 11.0,
                        ..kit.ty.small
                    }
                    .family(Family::Mono),
                ))
                .color(c.text_weak)
                .truncate(),
        );
    }

    let copy_pill = row()
        .key(format!("startmenu-calc-copy-pill-{idx}"))
        .px(8.0)
        .py(4.0)
        .gap(5.0)
        .items_center()
        .radius(radius_px(look, 4.0))
        .fill(if active {
            kit.alpha(c.bg_accent, 0.16)
        } else {
            muted_pill_fill(look)
        })
        .border(
            1.0,
            if active {
                kit.alpha(look.border_accent, 0.45)
            } else {
                c.border_muted
            },
        )
        .a11y_hidden()
        .child(look.icon_el(
            IconName::Copy,
            12.0,
            if active { c.icon_accent } else { c.icon_muted },
        ))
        .child(
            text("Enter to copy")
                .font(scaled_font(look, kit.ty.small))
                .color(if active { c.text_accent } else { c.text_weak }),
        );

    let a11y_label = if item.detail.is_empty() {
        item.label.clone()
    } else {
        format!("{} {}", item.detail, item.label)
    };

    row()
        .key(row_element_key(idx))
        .role("option")
        .label(a11y_label)
        .w_full()
        .min_h(72.0)
        .px(16.0)
        .py(12.0)
        .gap(14.0)
        .items_center()
        .radius(radius_px(look, 8.0))
        .fill(card_fill)
        .border(1.0, card_border)
        .child(icon_tile)
        .child(center_col)
        .child(copy_pill)
}

fn row_theme_preview<'a>(
    state: &'a StartMenuState,
    action_kind: &'a LauncherActionKind,
) -> (bool, Option<(&'a str, &'a ThemePaletteSummary)>) {
    match action_kind {
        LauncherActionKind::SwitchTheme { preset } => (
            state.is_active_theme(preset),
            state
                .theme_palette_for(preset)
                .map(|palette| (preset.as_str(), palette)),
        ),
        _ => (false, None),
    }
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

fn display_list_row_visual(
    item: &DisplayRow,
    idx: usize,
    active: bool,
    active_theme: bool,
    theme_preview: Option<(&str, &ThemePaletteSummary)>,
    look: &KylverLook,
) -> El {
    if item.kind == MenuKind::Calculator {
        return calculator_result_card_visual(item, idx, active, look);
    }

    let kit = &look.kit;
    let has_detail = !item.detail.is_empty();
    let base_height = if has_detail { 46.0 } else { 38.0 };
    let height = (base_height * look.font_scale().max(1.0)).round();
    let is_container = matches!(item.kind, MenuKind::Menu | MenuKind::Link);

    let tile = if item.kind == MenuKind::Command {
        let mut cmd_tile = row()
            .w(26.0)
            .h(26.0)
            .center()
            .radius(radius_px(look, 4.0))
            .fill(look.fill.tile)
            .a11y_hidden()
            .child(look.icon_el(
                IconName::Terminal,
                15.0,
                if active {
                    kit.c.icon_accent
                } else {
                    kit.c.icon_base
                },
            ));
        if active {
            cmd_tile = cmd_tile.border(1.0, kit.c.border_focus);
        }
        cmd_tile
    } else if item.kind == MenuKind::RecentFile {
        let icon_name = recent_file_icon(&item.label, item.icon == "folder");
        row()
            .w(26.0)
            .h(26.0)
            .center()
            .radius(radius_px(look, 4.0))
            .fill(look.fill.tile)
            .a11y_hidden()
            .child(look.icon_el(
                icon_name,
                15.0,
                if active {
                    kit.c.icon_accent
                } else {
                    kit.c.icon_base
                },
            ))
    } else {
        let icon_spec = icons::resolve_app_icon(
            &item.item_id,
            &item.app_id,
            &item.label,
            is_container,
            item.badge == AppBadge::Tui,
            item.badge == AppBadge::WebApp,
        );
        app_icon_tile(look, icon_spec, &item.label, active || active_theme)
    };

    let mut text_col = col().grow(1.0).shrink().min_w(0.0).gap(1.0).child(
        text(item.label.clone())
            .font(scaled_font(
                look,
                TextStyle {
                    weight: if active {
                        kit.ty.ui_medium.weight
                    } else {
                        kit.ty.ui.weight
                    },
                    ..kit.ty.ui_compact
                },
            ))
            .color(kit.c.text_base)
            .truncate(),
    );

    if has_detail {
        text_col = text_col.child(
            text(item.detail.clone())
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak)
                .truncate(),
        );
    }

    let mut row_el = row()
        .key(row_element_key(idx))
        .role("option")
        .label(item.label.clone())
        .w_full()
        .min_h(height)
        .px(10.0)
        .gap(10.0)
        .items_center()
        .radius(radius_px(look, 4.0))
        .child(tile)
        .child(text_col);

    if let Some((preset, palette)) = theme_preview {
        row_el = row_el.child(theme_palette_swatch_el(preset, palette, active_theme, look));
    }

    if active_theme {
        row_el = row_el.child(look.icon_el(IconName::Check, 13.0, kit.c.icon_accent));
    }

    if item.pinned {
        row_el = row_el.child(badge_pill("PIN", look, true));
    }

    if item.kind == MenuKind::Window {
        row_el = row_el.child(badge_pill("WIN", look, true));
    } else if item.kind == MenuKind::Command {
        if matches!(
            item.action_kind,
            LauncherActionKind::RunCommand { terminal: true, .. }
        ) {
            row_el = row_el.child(badge_pill("TUI", look, true));
        } else if item.item_id == "cmd.run" {
            row_el = row_el.child(badge_pill("RUN", look, true));
        } else if item.item_id.starts_with("cmd.path.") {
            row_el = row_el.child(badge_pill("TAB", look, false));
        }
    } else if let Some(badge_text) = short_badge_label(item.badge) {
        row_el = row_el.child(badge_pill(badge_text, look, false));
    }

    if is_container {
        row_el = row_el.child(look.icon_el(
            IconName::ChevronRight,
            13.0,
            if active {
                kit.c.icon_accent
            } else {
                kit.c.icon_muted
            },
        ));
    }

    apply_row_selection(row_el, active, look)
}

fn display_list_row(
    item: &DisplayRow,
    idx: usize,
    active: bool,
    active_theme: bool,
    theme_preview: Option<(&str, &ThemePaletteSummary)>,
    look: &KylverLook,
    target: ListRowTarget,
) -> El {
    let kit = &look.kit;
    let is_container = matches!(item.kind, MenuKind::Menu | MenuKind::Link);
    let pinnable = !matches!(
        item.kind,
        MenuKind::Window | MenuKind::RecentFile | MenuKind::Calculator | MenuKind::Command
    );

    let mut row_el = display_list_row_visual(item, idx, active, active_theme, theme_preview, look);

    row_el = row_el
        .cursor(Cursor::Pointer)
        .press_fill(kit.c.pressed)
        .on_pointer_move_local(
            move |s: &mut StartMenuState, ev: PointerEvent, tx: &mut Tx| {
                let changed = match target {
                    ListRowTarget::Search => s.hover_search_row(idx, ev.window()),
                    ListRowTarget::Browse => s.hover_browse_row(idx, ev.window()),
                };
                if !changed {
                    tx.live_only();
                }
            },
        )
        .on_press_tx(move |s: &mut StartMenuState, tx: &mut Tx| {
            let skip_confirm = tx.mods().shift;
            match target {
                ListRowTarget::Search => {
                    s.search_selected = idx;
                    s.activate_search_index_with_confirm(idx, skip_confirm, Some(tx));
                }
                ListRowTarget::Browse => {
                    s.browse_selected = idx;
                    s.activate_browse_index_with_confirm(idx, skip_confirm, Some(tx));
                }
            }
        });

    if pinnable {
        let ctx_id = item.item_id.clone();
        let ctx_label = item.label.clone();
        row_el = row_el.on_secondary_press(
            move |s: &mut StartMenuState, point: PointerPress, _tx: &mut Tx| {
                match target {
                    ListRowTarget::Search => s.search_selected = idx,
                    ListRowTarget::Browse => s.browse_selected = idx,
                }
                s.open_context_menu(
                    ctx_id.clone(),
                    ctx_label.clone(),
                    is_container,
                    ContextMenuOrigin::MenuItem,
                    point,
                );
            },
        );
    }

    row_el
}

fn footer_left_block(state: &StartMenuState, look: &KylverLook) -> El {
    let kit = &look.kit;

    let brand_badge = row()
        .w(28.0)
        .h(28.0)
        .center()
        .radius(radius_px(look, 5.0))
        .fill(kit.c.bg_accent)
        .a11y_hidden()
        .child(look.icon_el(IconName::KylverLogo, 15.0, kit.c.text_inverse));

    let count = state.current_item_count();
    let count_text = if state.is_searching() {
        if count == 1 {
            "1 match".to_owned()
        } else {
            format!("{count} matches")
        }
    } else if count == 1 {
        "1 item".to_owned()
    } else {
        format!("{count} items")
    };

    let legend = state.status_hint.clone().unwrap_or_else(|| {
        if state.is_command_mode() {
            "↵ Run · Shift+↵ Terminal · Tab Complete · Esc Clear".to_owned()
        } else if state
            .selected_search_row()
            .is_some_and(|entry| entry.row.kind == MenuKind::Calculator)
        {
            "↵ Copy & Close · Ctrl+C Copy · Esc Clear".to_owned()
        } else {
            "↑↓ Navigate · ↵ Open · Alt+1–9 Pins · Esc Close".to_owned()
        }
    });

    row()
        .gap(10.0)
        .items_center()
        .shrink()
        .min_w(0.0)
        .child(brand_badge)
        .child(
            col()
                .gap(1.0)
                .shrink()
                .min_w(0.0)
                .child(
                    row()
                        .gap(6.0)
                        .items_center()
                        .child(
                            text("Kylver")
                                .font(scaled_font(look, kit.ty.small_medium))
                                .color(kit.c.text_strong),
                        )
                        .child(badge_pill(&count_text, look, false)),
                )
                .child(
                    text(legend)
                        .font(scaled_font(look, kit.ty.small))
                        .color(kit.c.text_weak)
                        .truncate(),
                ),
        )
}

pub(crate) const FOOTER_SETTINGS_ICON: IconName = IconName::Settings;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FooterButtonStyle {
    pub(crate) hover_fill: Color,
    pub(crate) hover_border: Color,
    pub(crate) press_fill: Color,
    pub(crate) press_border: Color,
    pub(crate) rest_icon: Color,
    pub(crate) hover_icon: Color,
}

pub(crate) fn footer_button_style(look: &KylverLook, danger: bool) -> FooterButtonStyle {
    let kit = &look.kit;
    if danger {
        FooterButtonStyle {
            hover_fill: kit.alpha(kit.c.danger.fg, if kit.dark { 0.24 } else { 0.20 }),
            hover_border: look.border_danger,
            press_fill: kit.alpha(kit.c.danger.fg, if kit.dark { 0.32 } else { 0.28 }),
            press_border: look.border_danger,
            rest_icon: kit.c.danger.icon,
            hover_icon: kit.c.danger.fg,
        }
    } else {
        FooterButtonStyle {
            hover_fill: TableStyle::from_kit(kit).selected,
            hover_border: kit.c.border_focus,
            press_fill: kit.c.pressed,
            press_border: kit.c.border_focus,
            rest_icon: kit.c.icon_muted,
            hover_icon: kit.c.icon_accent,
        }
    }
}

pub(crate) const fn footer_power_icon(kind: PowerActionKind) -> IconName {
    match kind {
        PowerActionKind::Lock => IconName::Lock,
        PowerActionKind::Suspend => IconName::Moon,
        PowerActionKind::Logout => IconName::LogOut,
        PowerActionKind::Reboot => IconName::Refresh,
        PowerActionKind::Shutdown => IconName::Power,
    }
}

const fn footer_action_size(layout: LauncherLayout) -> f32 {
    match layout {
        LauncherLayout::Omacast => 28.0,
        LauncherLayout::StartMenu => 30.0,
    }
}

fn footer_action_button(
    key: impl Into<String>,
    label: impl Into<String>,
    icon: IconName,
    action_size: f32,
    danger: bool,
    look: &KylverLook,
) -> El {
    let style = footer_button_style(look, danger);
    let label = label.into();
    row()
        .key(key.into())
        .role("button")
        .label(label.clone())
        .help(label)
        .w(action_size)
        .h(action_size)
        .center()
        .radius(radius_px(look, 4.0))
        .fill(Color::TRANSPARENT)
        .border(1.0, Color::TRANSPARENT)
        .hover_group()
        .hover_fill(style.hover_fill)
        .hover_border(style.hover_border)
        .press_fill(style.press_fill)
        .press_border(style.press_border)
        .press_scale(0.96)
        .focus_fill(style.hover_fill)
        .focus_border(style.hover_border)
        .cursor(Cursor::Pointer)
        .child(
            look.icon_el(icon, 15.0, style.rest_icon)
                .group_color(style.hover_icon),
        )
}

fn footer_bar_shell(state: &StartMenuState, look: &KylverLook, actions_row: El) -> El {
    let is_omacast = state.config.layout == LauncherLayout::Omacast;
    let base_footer_h = if is_omacast {
        OMACAST_FOOTER_HEIGHT
    } else {
        FOOTER_HEIGHT
    };
    let footer_h = (base_footer_h * look.font_scale().max(1.0)).round();

    let mut bar = row()
        .key("startmenu-footer")
        .w_full()
        .min_h(footer_h)
        .px(16.0)
        .gap(12.0)
        .items_center()
        .child(footer_left_block(state, look))
        .child(spacer())
        .child(actions_row);

    if is_omacast {
        let r = radius_px(look, PANEL_RADIUS_BASE);
        bar = bar
            .fill(omacast_footer_fill(look))
            .corners([0.0, 0.0, r, r]);
    }

    bar
}

fn footer_bar(state: &StartMenuState, look: &KylverLook) -> El {
    let action_size = footer_action_size(state.config.layout);

    let settings_btn = footer_action_button(
        SETTINGS_BUTTON_KEY,
        "Settings (Ctrl+,)",
        FOOTER_SETTINGS_ICON,
        action_size,
        false,
        look,
    )
    .on_press_tx(|s: &mut StartMenuState, tx: &mut Tx| {
        s.trigger_open_settings(Some(tx));
    });

    let mut actions_row = row()
        .gap(4.0)
        .items_center()
        .child(settings_btn)
        .child(el().w(1.0).h(16.0).mx(4.0).fill(look.border_subtle));

    for (idx, action) in FOOTER_POWER_ACTIONS.iter().enumerate() {
        let kind = action.kind;
        let btn = footer_action_button(
            format!("startmenu-power-{idx}"),
            action.label,
            footer_power_icon(action.kind),
            action_size,
            action.danger,
            look,
        )
        .on_press_tx(move |s: &mut StartMenuState, tx: &mut Tx| {
            let skip_confirm = tx.mods().shift;
            s.trigger_power_action_with_confirm(kind, skip_confirm, Some(tx));
        });
        actions_row = actions_row.child(btn);
    }

    footer_bar_shell(state, look, actions_row)
}

fn app_icon_tile(look: &KylverLook, spec: AppIconSpec, label: &str, selected: bool) -> El {
    let kit = &look.kit;
    if spec.branded_tile {
        return row()
            .w(26.0)
            .h(26.0)
            .center()
            .radius(radius_px(look, 4.0))
            .fill(kit.c.text_base)
            .a11y_hidden()
            .child(icons::render_icon(
                spec.art,
                16.0,
                look.transparency.opaque(look.bg_base),
            ));
    }

    if spec.name == IconName::AppWindow {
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
        return tile;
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
        .child(icons::render_icon(spec.art, 15.0, icon_color));
    if selected {
        tile = tile.border(1.0, kit.c.border_focus);
    }
    tile
}

fn badge_pill(label: &str, look: &KylverLook, accent: bool) -> El {
    let kit = &look.kit;
    let (fill, border, fg) = if accent {
        (
            kit.alpha(look.accent, 0.16),
            kit.alpha(look.accent, 0.36),
            look.text_accent,
        )
    } else {
        (muted_pill_fill(look), look.border_subtle, look.text_muted)
    };
    row()
        .min_h((18.0 * look.font_scale().max(1.0)).round())
        .px(6.0)
        .center()
        .radius(radius_px(look, 3.0))
        .fill(fill)
        .border(1.0, border)
        .a11y_hidden()
        .child(
            text(label.to_owned())
                .font(scaled_font(
                    look,
                    TextStyle {
                        size: 9.5,
                        weight: 600.0,
                        ..kit.ty.small_medium
                    },
                ))
                .color(fg),
        )
}

fn apply_row_selection(mut row_el: El, selected: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    if selected {
        let selected_fill = TableStyle::from_kit(kit).selected;
        row_el = row_el
            .fill(selected_fill)
            .outline(1.0, -1.0, kit.c.border_focus);
    }
    row_el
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
    if lower.ends_with(".rs")
        || lower.ends_with(".ts")
        || lower.ends_with(".js")
        || lower.ends_with(".py")
        || lower.ends_with(".toml")
        || lower.ends_with(".json")
        || lower.ends_with(".yaml")
        || lower.ends_with(".yml")
        || lower.ends_with(".luau")
    {
        IconName::FileCode
    } else if lower.ends_with(".md") || lower.ends_with(".txt") || lower.ends_with(".log") {
        IconName::FileText
    } else if lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".webp")
        || lower.ends_with(".svg")
    {
        IconName::Image
    } else {
        IconName::File
    }
}
