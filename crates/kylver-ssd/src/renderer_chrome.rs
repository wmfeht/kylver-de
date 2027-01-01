// SPDX-License-Identifier: MIT

use kylver_core::{
    ButtonSide, ButtonStyle, ChromeBackground, ChromeDivider, ChromeSpec, TabStyle, TabTruncation,
    TitlebarAlign, TitlebarButton, WindowId,
};
use kylver_kit::panel_ui::scale_text_style;
use kylver_kit::{IconName, KylverLook, icon_el, readable_app_name, resolve_app_icon};
use rune::{Color, El, TextStyle, col, el, row, spacer, text};

use crate::hit_test::{
    SsdHitZone, TabSlotLayout, TabStripHitState, TitlebarButtonSlot, TitlebarLayout,
    compute_tab_strip_layout_for_state, compute_titlebar_layout,
};
use crate::policy::{
    DEFAULT_CONTROL_ICON_PX, DEFAULT_TAB_CLOSE_PAD_PX, SsdMetrics, SsdTabItem, SsdWindowState,
};
use crate::resolve::resolve_color;

use crate::renderer::SsdViewState;

const DOT_VISUAL_PX: f32 = 12.0;
const TAB_CONTENT_GAP_PX: f32 = 4.0;
const TAB_ICON_PX: f32 = 14.0;
const TAB_LABEL_GAP_PX: f32 = 6.0;
const TAB_ICON_MIN_WIDTH_PX: f32 = 28.0;
pub(super) const TAB_TEXT_MIN_WIDTH_PX: f32 = 16.0;

pub(super) fn effective_chrome_metrics(state: &SsdViewState) -> SsdMetrics {
    if state.draw_border {
        state.metrics
    } else {
        state.metrics.without_border()
    }
}

pub(super) fn border_color_for_state(state: SsdWindowState, look: &KylverLook) -> Color {
    match state {
        SsdWindowState::Normal => look.border_subtle,
        SsdWindowState::Focused => look.border_accent,
        SsdWindowState::Grabbed => look.text_warning,
        SsdWindowState::DropTarget => look.text_success,
    }
}

pub(super) fn build_frame_border_view(state: &SsdViewState) -> El {
    let bw = state.metrics.border_width(state.state);
    let border_color = border_color_for_state(state.state, &state.look);

    el().w(state.width)
        .h(state.height)
        .radius(state.metrics.outer_radius)
        .fill(Color::TRANSPARENT)
        .border(bw, border_color)
}

fn chrome_root_container(state: &SsdViewState, metrics: &SsdMetrics, header_block: El) -> El {
    let mut root = col()
        .w(state.width)
        .h(state.height)
        .radius(metrics.outer_radius)
        .clip_rounded(metrics.outer_radius)
        .fill(Color::TRANSPARENT);
    if state.draw_border {
        let bw = metrics.border_width(state.state);
        let border_color = border_color_for_state(state.state, &state.look);
        root = root.padding(bw).border(bw, border_color);
    }
    root.child(header_block).child(spacer())
}

fn resolve_background(bg: &ChromeBackground, is_active: bool, look: &KylverLook) -> Color {
    match bg {
        ChromeBackground::Bar => {
            if is_active {
                look.bg_bar
            } else {
                look.bg_raised
            }
        }
        ChromeBackground::Raised => look.bg_raised,
        ChromeBackground::Base => look.bg_base,
        ChromeBackground::Transparent => Color::TRANSPARENT,
        ChromeBackground::Color(color_ref) => resolve_color(color_ref, look),
    }
}

fn resolve_divider_color(divider: ChromeDivider, look: &KylverLook) -> Option<Color> {
    match divider {
        ChromeDivider::None => None,
        ChromeDivider::Subtle => Some(look.border_subtle),
        ChromeDivider::Base => Some(look.border_base),
        ChromeDivider::Accent => Some(look.border_accent),
    }
}

fn with_divider(mut block: El, divider: ChromeDivider, look: &KylverLook) -> El {
    if let Some(color) = resolve_divider_color(divider, look) {
        block = block.child(el().w_full().h(1.0).fill(color));
    }
    block
}

pub(super) fn build_titlebar_view(state: &SsdViewState) -> El {
    let look = &state.look;
    let metrics = effective_chrome_metrics(state);
    if metrics.titlebar_height <= 0.0 {
        return el().w(state.width).h(state.height);
    }
    let bw = metrics.border_width(state.state);
    let tb = &state.chrome.titlebar;
    let layout = compute_titlebar_layout(state.width, state.state, &metrics);
    let header_bg = resolve_background(&tb.background, state.state.is_active(), look);
    let header_row_h = (metrics.titlebar_height - metrics.titlebar_divider_px).max(1.0);
    let eff_pad_x = titlebar_row_pad_x(&layout, metrics.button_side, bw);

    let buttons_el = titlebar_buttons(state, &layout);
    let has_icon_button = tb.buttons.contains(&TitlebarButton::Icon);
    let title_w = layout.title_rect.width;
    let title_el = (title_w > 0.0)
        .then(|| TitleCaption::new(state, !has_icon_button).build(state, title_w, header_row_h));

    let mut header_row = row().w_full().h(header_row_h).px(eff_pad_x).items_center();
    match metrics.button_side {
        ButtonSide::Right => {
            if let Some(caption) = title_el {
                header_row = header_row.child(caption);
            }
            if let Some(first_btn) = layout.buttons.first() {
                let title_end = if title_w > 0.0 {
                    layout.title_rect.x + title_w
                } else {
                    layout.title_rect.x
                };
                let gap = (first_btn.rect.x - title_end).max(0.0);
                if gap > 0.0 {
                    header_row = header_row.child(el().w(gap).h(1.0));
                }
            }
            if let Some(buttons) = buttons_el {
                header_row = header_row.child(buttons);
            }
        }
        ButtonSide::Left => {
            if let Some(buttons) = buttons_el {
                header_row = header_row.child(buttons);
            }
            if let Some(last_btn) = layout.buttons.last() {
                let btns_end = last_btn.rect.x + last_btn.rect.width;
                let gap = (layout.title_rect.x - btns_end).max(0.0);
                if gap > 0.0 {
                    header_row = header_row.child(el().w(gap).h(1.0));
                }
            }
            if let Some(caption) = title_el {
                header_row = header_row.child(caption);
            }
        }
    }

    let header_block = with_divider(
        col()
            .w_full()
            .h(metrics.titlebar_height)
            .fill(header_bg)
            .child(header_row),
        tb.divider,
        look,
    );
    chrome_root_container(state, &metrics, header_block)
}

fn titlebar_row_pad_x(layout: &TitlebarLayout, button_side: ButtonSide, bw: f32) -> f32 {
    match button_side {
        ButtonSide::Right => (layout.title_rect.x - bw).max(0.0),
        ButtonSide::Left => layout
            .buttons
            .first()
            .map_or((layout.title_rect.x - bw).max(0.0), |slot| {
                (slot.rect.x - bw).max(0.0)
            }),
    }
}

pub(super) struct TitleCaption<'a> {
    pub(super) title_color: Color,
    pub(super) accent_dot_color: Color,
    pub(super) display_title: &'a str,
    pub(super) app_icon: IconName,
    pub(super) title_font: TextStyle,
    pub(super) allow_icon: bool,
}

impl<'a> TitleCaption<'a> {
    pub(super) fn new(state: &'a SsdViewState, allow_icon: bool) -> Self {
        let look = &state.look;
        let title_color = if state.state.is_active() {
            look.text_strong
        } else {
            look.text_base
        };
        let accent_dot_color = match state.state {
            SsdWindowState::Normal => look.border_base,
            SsdWindowState::Focused => look.accent,
            SsdWindowState::Grabbed => look.text_warning,
            SsdWindowState::DropTarget => look.text_success,
        };
        let display_title = resolve_window_title(&state.title, &state.app_id);
        let app_icon = resolve_app_icon("", &state.app_id, display_title, false, false, false).name;
        let title_font = scale_text_style(
            TextStyle {
                size: 12.0,
                weight: if state.state.is_active() {
                    600.0
                } else {
                    500.0
                },
                ..look.kit.ty.ui
            }
            .lh(16.0),
            look.font_scale(),
        );
        Self {
            title_color,
            accent_dot_color,
            display_title,
            app_icon,
            title_font,
            allow_icon,
        }
    }

    fn build(self, state: &SsdViewState, title_w: f32, header_row_h: f32) -> El {
        let look = &state.look;
        let tb = &state.chrome.titlebar;
        let mut title_row = row()
            .w(title_w)
            .h(header_row_h)
            .min_w(0.0)
            .gap(6.0)
            .items_center()
            .clip_rounded(0.0);
        if tb.title_align == TitlebarAlign::Center {
            title_row = title_row.justify_center();
        }
        if tb.show_focus_dot && title_w >= 10.0 {
            title_row =
                title_row.child(el().size(6.0, 6.0).radius(3.0).fill(self.accent_dot_color));
        }
        if self.allow_icon && tb.show_icon && title_w >= 28.0 {
            let icon_color = if state.state.is_active() {
                look.text_accent
            } else {
                look.text_muted
            };
            title_row = title_row.child(icon_el(self.app_icon, 13.0, icon_color));
        }
        if tb.show_title && title_w >= 16.0 {
            title_row = title_row.child(
                text(self.display_title)
                    .font(self.title_font)
                    .color(self.title_color)
                    .truncate(),
            );
        }
        title_row
    }
}

fn titlebar_buttons(state: &SsdViewState, layout: &TitlebarLayout) -> Option<El> {
    if layout.buttons.is_empty() {
        return None;
    }
    let mut buttons = row().gap(state.metrics.button_gap).items_center();
    for slot in &layout.buttons {
        buttons = buttons.child(build_titlebar_button(state, slot));
    }
    Some(buttons)
}

fn button_zone_and_icon(
    state: &SsdViewState,
    kind: TitlebarButton,
) -> (Option<SsdHitZone>, IconName) {
    match kind {
        TitlebarButton::Close => (Some(SsdHitZone::ButtonClose), IconName::Close),
        TitlebarButton::Minimize => (Some(SsdHitZone::ButtonMinimize), IconName::Minimize),
        TitlebarButton::Maximize => {
            let icon = if state.is_maximized {
                IconName::Restore
            } else {
                IconName::Maximize
            };
            (Some(SsdHitZone::ButtonMaximize), icon)
        }
        TitlebarButton::Pin => {
            let icon = if state.is_floating {
                IconName::Pin
            } else {
                IconName::LayoutFloating
            };
            (Some(SsdHitZone::ButtonFloat), icon)
        }
        TitlebarButton::Icon => {
            let display_title = resolve_window_title(&state.title, &state.app_id);
            let icon = resolve_app_icon("", &state.app_id, display_title, false, false, false).name;
            (None, icon)
        }
    }
}

pub(super) fn control_icon_size(button_size: f32) -> f32 {
    (button_size * 0.5).clamp(10.0, DEFAULT_CONTROL_ICON_PX)
}

pub(super) fn button_rest_fill(look: &KylverLook) -> Color {
    look.kit
        .alpha(look.text_strong, if look.kit.dark { 0.07 } else { 0.05 })
}

pub(super) fn inactive_tab_fill(look: &KylverLook) -> Color {
    look.kit
        .alpha(look.text_strong, if look.kit.dark { 0.05 } else { 0.04 })
}

fn build_titlebar_button(state: &SsdViewState, slot: &TitlebarButtonSlot) -> El {
    let look = &state.look;
    let size = slot.rect.width;
    let (zone, icon_name) = button_zone_and_icon(state, slot.kind);
    let hovered = zone.is_some() && state.hovered_zone == zone;
    let Some(hit_zone) = zone else {
        let icon_color = if state.state.is_active() {
            look.text_accent
        } else {
            look.text_muted
        };
        return el().size(size, size).center().child(icon_el(
            icon_name,
            control_icon_size(size).min(15.0),
            icon_color,
        ));
    };

    if state.chrome.titlebar.button_style == ButtonStyle::Dots {
        return build_dot_button(state, (size, slot.kind, icon_name), hovered);
    }

    let danger = hit_zone == SsdHitZone::ButtonClose;
    let (bg, icon_color) = if hovered {
        if danger {
            (look.kit.c.danger.bg, look.kit.c.danger.icon)
        } else {
            (look.kit.c.hover, look.text_strong)
        }
    } else {
        let icon = if state.state.is_active() {
            look.text_strong
        } else {
            look.text_base
        };
        (button_rest_fill(look), icon)
    };
    let radius = match state.chrome.titlebar.button_style {
        ButtonStyle::Pills => size * 0.5,
        ButtonStyle::Icons | ButtonStyle::Dots => state.metrics.button_radius,
    };
    el().size(size, size)
        .center()
        .radius(radius)
        .fill(bg)
        .child(icon_el(icon_name, control_icon_size(size), icon_color))
}

fn build_dot_button(
    state: &SsdViewState,
    (size, kind, icon_name): (f32, TitlebarButton, IconName),
    hovered: bool,
) -> El {
    let look = &state.look;
    let dot_diameter = DOT_VISUAL_PX.min(size).max(8.0);
    let dot_color = if !state.state.is_active() && !hovered {
        look.border_base
    } else {
        match kind {
            TitlebarButton::Close => look.border_danger,
            TitlebarButton::Minimize => look.text_warning,
            TitlebarButton::Maximize => look.text_success,
            TitlebarButton::Pin => look.accent,
            TitlebarButton::Icon => look.text_accent,
        }
    };
    let mut dot = el()
        .size(dot_diameter, dot_diameter)
        .center()
        .radius(dot_diameter * 0.5)
        .fill(dot_color);
    if hovered {
        dot = dot.child(icon_el(
            icon_name,
            (dot_diameter - 4.0).max(6.0),
            look.bg_base,
        ));
    }
    el().size(size, size).center().child(dot)
}

pub(super) fn build_tab_strip_view(state: &SsdViewState) -> El {
    let look = &state.look;
    let metrics = effective_chrome_metrics(state);
    if metrics.tab_strip_height <= 0.0 {
        return el().w(state.width).h(state.height);
    }
    let ts = &state.chrome.tab_strip;
    let has_explicit_tabs = !state.tabs.is_empty();
    let fallback_tab;
    let tabs: &[SsdTabItem] = if has_explicit_tabs {
        &state.tabs
    } else {
        fallback_tab = [SsdTabItem {
            window_id: WindowId(0),
            title: resolve_window_title(&state.title, &state.app_id).to_owned(),
            app_id: state.app_id.clone(),
            active: true,
            focused: state.state.is_active(),
            urgent: false,
        }];
        &fallback_tab
    };

    let tab_state = TabStripHitState {
        tab_count: tabs.len(),
        active_index: tabs.iter().position(|t| t.active),
        hovered_tab: match state.hovered_zone {
            Some(SsdHitZone::TabSelect(idx) | SsdHitZone::TabClose(idx)) => Some(idx),
            _ => None,
        },
    };
    let slots = compute_tab_strip_layout_for_state(state.width, state.state, tab_state, &metrics);
    let effective_gap = if slots.len() >= 2 {
        (slots[1].rect.x - (slots[0].rect.x + slots[0].rect.width)).max(0.0)
    } else {
        0.0
    };
    let pad_top = metrics
        .tab_padding_y
        .min((metrics.tab_strip_height * 0.2).max(0.0));
    let pad_bottom = if metrics.tab_style == TabStyle::Folders {
        0.0
    } else {
        pad_top
    };
    let fonts = TabFonts::new(look, &state.chrome);
    let mut tabs_row = row()
        .w_full()
        .h((metrics.tab_strip_height - metrics.tab_divider_px).max(1.0))
        .pl(metrics.tab_padding_x)
        .pr(metrics.tab_padding_x)
        .pt(pad_top)
        .pb(pad_bottom)
        .gap(effective_gap)
        .items_center();

    for (tab, slot) in tabs.iter().zip(slots.iter()) {
        if slot.rect.width <= 0.0 {
            continue;
        }
        tabs_row = tabs_row.child(build_tab_slot(state, tab, slot, &fonts));
    }

    let strip_bg = resolve_background(&ts.background, state.state.is_active(), look);
    let strip_block = with_divider(
        col()
            .w_full()
            .h(metrics.tab_strip_height)
            .fill(strip_bg)
            .child(tabs_row),
        ts.divider,
        look,
    );
    chrome_root_container(state, &metrics, strip_block)
}

pub(super) struct TabContentLayout {
    pub(super) pad_l: f32,
    pub(super) pad_r: f32,
    pub(super) available_label_w: f32,
}

impl TabContentLayout {
    pub(super) fn for_slot(slot: &TabSlotLayout, has_explicit_tabs: bool) -> Self {
        let close_w = if has_explicit_tabs {
            slot.close_button.map_or(0.0, |rect| rect.width)
        } else {
            0.0
        };
        let pad_l = if slot.rect.width >= 32.0 {
            8.0
        } else {
            (slot.rect.width * 0.25).min(2.0)
        };
        let pad_r = if close_w > 0.0 {
            DEFAULT_TAB_CLOSE_PAD_PX
        } else {
            pad_l
        };
        let close_reserve = if close_w > 0.0 {
            TAB_CONTENT_GAP_PX + close_w
        } else {
            0.0
        };
        let available_label_w = (slot.rect.width - pad_l - pad_r - close_reserve).max(0.0);
        Self {
            pad_l,
            pad_r,
            available_label_w,
        }
    }
}

struct TabFonts {
    active: TextStyle,
    inactive: TextStyle,
}

impl TabFonts {
    fn new(look: &KylverLook, chrome: &ChromeSpec) -> Self {
        let size = if chrome.tab_strip.style == TabStyle::Compact {
            11.0
        } else {
            12.0
        };
        let font = |weight| {
            scale_text_style(
                TextStyle {
                    size,
                    weight,
                    ..look.kit.ty.ui
                }
                .lh(16.0),
                look.font_scale(),
            )
        };
        Self {
            active: font(600.0),
            inactive: font(400.0),
        }
    }

    fn for_tab(&self, tab: &SsdTabItem) -> TextStyle {
        if tab.active {
            self.active
        } else {
            self.inactive
        }
    }

    fn label_group(&self, state: &SsdViewState, tab: &SsdTabItem, style: TabLabelStyle) -> El {
        let look = &state.look;
        let ts = &state.chrome.tab_strip;
        let tab_label = resolve_window_title(&tab.title, &tab.app_id);
        let tab_icon = resolve_app_icon("", &tab.app_id, tab_label, false, false, false);

        let mut label_group = row()
            .grow(1.0)
            .min_w(0.0)
            .gap(TAB_LABEL_GAP_PX)
            .items_center()
            .clip_rounded(0.0);
        let show_icon = ts.show_icon && style.width >= TAB_ICON_MIN_WIDTH_PX;
        if show_icon {
            label_group = label_group.child(icon_el(
                tab_icon.name,
                TAB_ICON_PX,
                if tab.active {
                    look.text_strong
                } else {
                    look.text_base
                },
            ));
        }
        let text_w = if show_icon {
            style.width - TAB_ICON_PX - TAB_LABEL_GAP_PX
        } else {
            style.width
        };
        if ts.show_title && text_w >= TAB_TEXT_MIN_WIDTH_PX {
            let mut label_el = text(tab_label).font(self.for_tab(tab)).color(style.color);
            if ts.truncate == TabTruncation::Ellipsis {
                label_el = label_el.truncate();
            }
            label_group = label_group.child(label_el);
        }

        label_group
    }
}

fn tab_fill_and_label(state: &SsdViewState, tab: &SsdTabItem, hovered_tab: bool) -> (Color, Color) {
    let look = &state.look;
    let ts = &state.chrome.tab_strip;
    let active_bg = ts
        .active_background
        .as_ref()
        .map_or(look.kit.c.hover, |c| resolve_color(c, look));
    let hover_bg = ts
        .hover_background
        .as_ref()
        .map_or(look.kit.c.hover, |c| resolve_color(c, look));
    match ts.style {
        TabStyle::Underline => {
            if tab.active {
                let bg = ts
                    .active_background
                    .as_ref()
                    .map_or(Color::TRANSPARENT, |c| resolve_color(c, look));
                (bg, look.text_strong)
            } else if hovered_tab {
                (hover_bg, look.text_strong)
            } else {
                (Color::TRANSPARENT, look.text_base)
            }
        }
        TabStyle::Folders => {
            if tab.active {
                let bg = ts
                    .active_background
                    .as_ref()
                    .map_or(look.bg_elevated, |c| resolve_color(c, look));
                (bg, look.text_strong)
            } else if hovered_tab {
                (hover_bg, look.text_strong)
            } else {
                (Color::TRANSPARENT, look.text_base)
            }
        }
        TabStyle::Pills | TabStyle::Compact => {
            if tab.active {
                (active_bg, look.text_strong)
            } else if hovered_tab {
                (hover_bg, look.text_strong)
            } else {
                (inactive_tab_fill(look), look.text_base)
            }
        }
    }
}

fn build_tab_slot(
    state: &SsdViewState,
    tab: &SsdTabItem,
    slot: &TabSlotLayout,
    fonts: &TabFonts,
) -> El {
    let look = &state.look;
    let metrics = &state.metrics;
    let has_explicit_tabs = !state.tabs.is_empty();
    let hovered_tab =
        has_explicit_tabs && state.hovered_zone == Some(SsdHitZone::TabSelect(slot.index));
    let hovered_close =
        has_explicit_tabs && state.hovered_zone == Some(SsdHitZone::TabClose(slot.index));
    let (pill_bg, label_color) = tab_fill_and_label(state, tab, hovered_tab);
    let indicator_color = tab_indicator(state, tab);
    let content_layout = TabContentLayout::for_slot(slot, has_explicit_tabs);
    let label_group = fonts.label_group(
        state,
        tab,
        TabLabelStyle {
            width: content_layout.available_label_w,
            color: label_color,
        },
    );
    let pill_content = tab_content(state, slot, label_group, hovered_close);
    let mut tab_el = col()
        .w(slot.rect.width)
        .h(slot.rect.height)
        .fill(pill_bg)
        .child(pill_content)
        .child(
            el().w_full()
                .h(metrics.tab_indicator_height)
                .fill(indicator_color),
        );

    match metrics.tab_style {
        TabStyle::Pills | TabStyle::Compact => {
            tab_el = tab_el
                .radius(metrics.button_radius)
                .clip_rounded(metrics.button_radius);
            if tab.active {
                tab_el = tab_el.border(1.0, look.kit.alpha(look.accent, 0.42));
            }
        }
        TabStyle::Folders => {
            tab_el = tab_el.radius(metrics.button_radius).clip_corners([
                metrics.button_radius,
                metrics.button_radius,
                0.0,
                0.0,
            ]);
            if tab.active {
                tab_el = tab_el.border_sides([1.0, 1.0, 0.0, 1.0], look.border_subtle);
            }
        }
        TabStyle::Underline => {
            tab_el = tab_el.clip_rounded(0.0);
        }
    }

    tab_el
}

fn tab_content(
    state: &SsdViewState,
    slot: &TabSlotLayout,
    label_group: El,
    hovered_close: bool,
) -> El {
    let look = &state.look;
    let metrics = &state.metrics;
    let content_layout = TabContentLayout::for_slot(slot, !state.tabs.is_empty());
    let mut pill_content = row()
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .pl(content_layout.pad_l)
        .pr(content_layout.pad_r)
        .gap(TAB_CONTENT_GAP_PX)
        .items_center()
        .child(label_group);

    if !state.tabs.is_empty()
        && let Some(close_rect) = slot.close_button
    {
        let (close_bg, close_fg) = if hovered_close {
            (look.kit.alpha(look.text_strong, 0.14), look.text_strong)
        } else {
            (Color::TRANSPARENT, look.text_base)
        };
        let icon_sz = control_icon_size(close_rect.width.min(close_rect.height));
        pill_content = pill_content.child(
            el().size(close_rect.width, close_rect.height)
                .center()
                .radius(metrics.button_radius)
                .fill(close_bg)
                .child(icon_el(IconName::Close, icon_sz, close_fg)),
        );
    }

    pill_content
}

fn tab_indicator(state: &SsdViewState, tab: &SsdTabItem) -> Color {
    let look = &state.look;
    let ts = &state.chrome.tab_strip;
    if tab.active {
        if tab.focused || state.state.is_active() {
            ts.active_indicator
                .as_ref()
                .map_or(look.accent, |c| resolve_color(c, look))
        } else {
            look.border_base
        }
    } else if tab.urgent {
        ts.urgent_indicator
            .as_ref()
            .map_or(look.border_danger, |c| resolve_color(c, look))
    } else {
        Color::TRANSPARENT
    }
}

struct TabLabelStyle {
    width: f32,
    color: Color,
}

pub(super) fn resolve_window_title<'a>(title: &'a str, app_id: &'a str) -> &'a str {
    let trimmed_title = title.trim();
    if !trimmed_title.is_empty() {
        return trimmed_title;
    }
    let readable_app = readable_app_name(app_id);
    if !readable_app.is_empty() {
        return readable_app;
    }
    "Window"
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_core::{ChromeMode, ColorRef};
    use kylver_tokens::{Rgba, SemanticTokens};

    fn view_state(chrome: ChromeSpec) -> SsdViewState {
        let tokens = SemanticTokens::dark_default();
        let look = KylverLook::from_tokens(&tokens);
        let metrics = SsdMetrics::from_tokens_and_chrome(&tokens, &chrome).without_border();
        SsdViewState {
            title: "Alpha".to_owned(),
            app_id: "foot".to_owned(),
            chrome_mode: ChromeMode::Titlebar,
            chrome,
            state: SsdWindowState::Focused,
            is_floating: true,
            is_maximized: false,
            width: 480.0,
            height: 300.0,
            tabs: vec![SsdTabItem {
                window_id: WindowId(1),
                title: "Tab".to_owned(),
                app_id: "foot".to_owned(),
                active: true,
                focused: true,
                urgent: false,
            }],
            hovered_zone: None,
            draw_border: false,
            metrics,
            look,
        }
    }

    #[test]
    fn underline_and_folders_honor_explicit_active_background() {
        let mut chrome = ChromeSpec::default();
        chrome.tab_strip.active_background =
            Some(ColorRef::rgba(Rgba::from_rgb8(0x11, 0x22, 0x33)));
        for style in [TabStyle::Underline, TabStyle::Folders] {
            chrome.tab_strip.style = style;
            let state = view_state(chrome.clone());
            let (bg, _) = tab_fill_and_label(&state, &state.tabs[0], false);
            assert_eq!(bg, Color::srgb_u8(0x11, 0x22, 0x33), "{style:?}");
        }
    }

    #[test]
    fn left_side_titlebar_without_buttons_preserves_header_padding_x() {
        let mut chrome = ChromeSpec::default();
        chrome.titlebar.button_side = ButtonSide::Left;
        chrome.titlebar.buttons = Vec::new();
        chrome.titlebar.padding_x = Some(14.0);
        let state = view_state(chrome);
        let layout = compute_titlebar_layout(state.width, state.state, &state.metrics);
        assert_eq!(layout.title_rect.x, 14.0);
        assert_eq!(
            titlebar_row_pad_x(
                &layout,
                state.metrics.button_side,
                state.metrics.border_width(state.state),
            ),
            14.0
        );
        fn view(state: &SsdViewState, _cx: &mut rune::Cx<SsdViewState>) -> El {
            build_titlebar_view(state)
        }
        let size = (state.width, state.height);
        let mut runtime = rune::Runtime::new(state, view, size, rune::Env::new(true, 1.0));
        let _ = runtime.frame(0.016);
    }
}
