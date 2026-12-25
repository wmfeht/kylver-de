// SPDX-License-Identifier: MIT

use kylver_kit::icons::IconName;
use kylver_kit::look::KylverLook;
use kylver_services::launcher::{LauncherActionKind, MenuKind, PowerActionKind};
use kylver_shell_core::{ComponentHost, ShellAction};
use rune::{Color, Cursor, El, Tx, col, el, row, spacer, text};
use rune_kit::TableStyle;

use super::{PANEL_RADIUS_BASE, badge_pill, omacast_footer_fill, radius_px, scaled_font};
use crate::start_menu::state::{
    COPY_RETRY_BUTTON_KEY, ClipboardCopyState, FOOTER_POWER_ACTIONS, FooterPowerAction,
    SETTINGS_BUTTON_KEY, StartMenuState, session_power_action_for,
};

const OMACAST_FOOTER_HEIGHT: f32 = 46.0;
const OMACAST_FOOTER_ACTION_SIZE: f32 = 28.0;

fn default_footer_legend(state: &StartMenuState) -> String {
    let verb = state.selected_footer_verb();
    let verb = verb.as_deref().unwrap_or("Open");
    if state.is_nested_view() {
        return format!("↑↓ Navigate · ↵ {verb} · Bksp Back · Alt+Home Home · Esc Close");
    }
    match state.pinned_shortcut_range() {
        Some(range) => {
            let noun = if range.count == 1 { "Pin" } else { "Pins" };
            format!(
                "↑↓ Navigate · ↵ {verb} · {} {noun} · Esc Close",
                range.label
            )
        }
        None => format!("↑↓ Navigate · ↵ {verb} · Esc Close"),
    }
}

fn footer_hint_row(
    state: &StartMenuState,
    legend: String,
    look: &KylverLook,
    interactive: bool,
) -> El {
    let kit = &look.kit;
    let copy_failed = matches!(state.copy_state, ClipboardCopyState::Failed { .. });
    let hint_color = if copy_failed {
        kit.c.danger.fg
    } else {
        kit.c.text_weak
    };
    let hint_el = text(legend)
        .key("startmenu-footer-hint")
        .role("status")
        .font(scaled_font(look, kit.ty.small))
        .color(hint_color)
        .truncate();
    if !copy_failed {
        return hint_el;
    }
    row()
        .gap(6.0)
        .items_center()
        .shrink()
        .min_w(0.0)
        .child(hint_el.shrink().min_w(0.0))
        .child(retry_copy_button(look, interactive))
}

fn scoped_search_legend(scope: &str, empty: bool, verb: Option<&str>) -> String {
    if empty {
        return format!("No matches in {scope} · ↵ Search everywhere · Esc Clear");
    }
    match verb {
        Some(action) => format!("↵ {action} · Ctrl+↵ Search everywhere · Esc Clear"),
        None => format!("Searching {scope} · Ctrl+↵ Search everywhere · Esc Clear"),
    }
}

fn search_legend(state: &StartMenuState) -> String {
    if state.search_rows.is_empty() {
        return "Esc Clear".to_owned();
    }
    match state.selected_footer_verb() {
        Some(verb) => format!("↵ {verb} · Esc Clear"),
        None => "↑↓ Navigate · Esc Clear".to_owned(),
    }
}

fn calculator_legend(action_kind: &LauncherActionKind) -> String {
    if matches!(action_kind, LauncherActionKind::CopyText { .. }) {
        "↵ Copy & Close · Ctrl+C Copy · Esc Clear".to_owned()
    } else {
        "Edit expression · Esc Clear".to_owned()
    }
}

fn footer_legend(state: &StartMenuState) -> String {
    if state.has_valid_context_menu() {
        return "↑↓ Navigate · ↵ Select · Esc Close menu".to_owned();
    }
    if let Some(hint) = &state.status_hint {
        return hint.clone();
    }
    if state.is_command_mode() {
        return "↵ Run · Shift+↵ Terminal · Tab Complete · Esc Clear".to_owned();
    }
    if let Some(scope) = state.search_scope_label().filter(|_| state.is_searching()) {
        let verb = state.selected_footer_verb();
        return scoped_search_legend(&scope, state.search_rows.is_empty(), verb.as_deref());
    }
    if let Some(entry) = state
        .selected_search_row()
        .filter(|entry| entry.row.kind == MenuKind::Calculator)
    {
        return calculator_legend(&entry.row.action_kind);
    }
    if state.is_searching() {
        return search_legend(state);
    }
    if !state.query.text.is_empty() {
        return "Esc Clear".to_owned();
    }
    default_footer_legend(state)
}

fn footer_left_block(state: &StartMenuState, look: &KylverLook, interactive: bool) -> El {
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

    let legend = footer_legend(state);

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
                .child(footer_hint_row(state, legend, look, interactive)),
        )
}

fn retry_copy_button(look: &KylverLook, interactive: bool) -> El {
    let kit = &look.kit;
    let btn = row()
        .key(COPY_RETRY_BUTTON_KEY)
        .px(6.0)
        .py(1.0)
        .items_center()
        .radius(radius_px(look, 4.0))
        .fill(kit.alpha(kit.c.danger.fg, if kit.dark { 0.18 } else { 0.14 }))
        .border(1.0, look.border_danger)
        .child(
            text("Retry")
                .font(scaled_font(look, kit.ty.small_medium))
                .color(kit.c.danger.fg),
        );
    if !interactive {
        return btn;
    }
    btn.role("button")
        .label("Retry")
        .cursor(Cursor::Pointer)
        .hover_fill(kit.alpha(kit.c.danger.fg, if kit.dark { 0.28 } else { 0.22 }))
        .press_fill(kit.alpha(kit.c.danger.fg, if kit.dark { 0.36 } else { 0.30 }))
        .on_press(|s: &mut StartMenuState, tx: &mut Tx| {
            s.retry_clipboard_copy(Some(tx));
        })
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

struct FooterButton {
    key: String,
    label: &'static str,
    icon: IconName,
    danger: bool,
}

impl FooterButton {
    fn settings() -> Self {
        Self {
            key: SETTINGS_BUTTON_KEY.into(),
            label: "Settings (Ctrl+,)",
            icon: FOOTER_SETTINGS_ICON,
            danger: false,
        }
    }

    fn power(idx: usize, action: &FooterPowerAction) -> Self {
        Self {
            key: format!("startmenu-power-{idx}"),
            label: action.label,
            icon: footer_power_icon(action.kind),
            danger: action.danger,
        }
    }

    fn render(self, look: &KylverLook) -> El {
        let Self {
            key,
            label,
            icon,
            danger,
        } = self;
        let style = footer_button_style(look, danger);
        let label = label.to_owned();
        row()
            .key(key)
            .role("button")
            .label(label.clone())
            .help(label)
            .w(OMACAST_FOOTER_ACTION_SIZE)
            .h(OMACAST_FOOTER_ACTION_SIZE)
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
}

struct FooterLayout {
    actions_row: El,
    interactive: bool,
    compact: bool,
}

fn footer_bar_shell(state: &StartMenuState, look: &KylverLook, layout: FooterLayout) -> El {
    let footer_h = (OMACAST_FOOTER_HEIGHT * look.font_scale().max(1.0)).round();
    let r = radius_px(look, PANEL_RADIUS_BASE);
    let (pad_x, gap) = if layout.compact {
        (12.0, 8.0)
    } else {
        (16.0, 12.0)
    };

    row()
        .key("startmenu-footer")
        .w_full()
        .min_w(0.0)
        .min_h(footer_h)
        .px(pad_x)
        .gap(gap)
        .items_center()
        .fill(omacast_footer_fill(look))
        .corners([0.0, 0.0, r, r])
        .child(footer_left_block(state, look, layout.interactive))
        .child(spacer())
        .child(layout.actions_row)
}

pub(super) fn footer_bar(state: &StartMenuState, look: &KylverLook, compact: bool) -> El {
    let settings_btn =
        FooterButton::settings()
            .render(look)
            .on_press(|s: &mut StartMenuState, tx: &mut Tx| {
                s.trigger_open_settings(Some(tx));
            });

    let mut actions_row = row()
        .key("startmenu-footer-actions")
        .h(OMACAST_FOOTER_ACTION_SIZE)
        .gap(4.0)
        .items_center()
        .child(settings_btn)
        .child(el().w(1.0).h(16.0).mx(4.0).fill(look.border_subtle));

    for (idx, action) in FOOTER_POWER_ACTIONS.iter().enumerate() {
        let kind = action.kind;
        let btn = FooterButton::power(idx, action).render(look).on_press(
            move |s: &mut StartMenuState, tx: &mut Tx| {
                s.trigger_power_action(kind, Some(tx));
            },
        );
        actions_row = actions_row.child(btn);
    }

    footer_bar_shell(
        state,
        look,
        FooterLayout {
            actions_row,
            interactive: true,
            compact,
        },
    )
}

pub(super) fn component_footer_bar(state: &StartMenuState, look: &KylverLook, compact: bool) -> El {
    let settings_btn =
        FooterButton::settings()
            .render(look)
            .on_press(|host: &mut ComponentHost| {
                host.dispatch(ShellAction::OpenSettings(None));
                host.dispatch(ShellAction::HideLauncher);
            });

    let mut actions_row = row()
        .key("startmenu-footer-actions")
        .h(OMACAST_FOOTER_ACTION_SIZE)
        .gap(4.0)
        .items_center()
        .child(settings_btn)
        .child(el().w(1.0).h(16.0).mx(4.0).fill(look.border_subtle));

    for (idx, action) in FOOTER_POWER_ACTIONS.iter().enumerate() {
        let kind = action.kind;
        let session_action = session_power_action_for(kind);
        let btn = FooterButton::power(idx, action).render(look).on_press(
            move |host: &mut ComponentHost| {
                let skip_confirm = matches!(kind, PowerActionKind::Lock)
                    || !host.ctx.snapshot.config.power_confirm_policy().enabled;
                host.dispatch(ShellAction::HideLauncher);
                host.dispatch(ShellAction::RequestSessionAction {
                    action: session_action,
                    skip_confirm,
                });
            },
        );
        actions_row = actions_row.child(btn);
    }

    footer_bar_shell(
        state,
        look,
        FooterLayout {
            actions_row,
            interactive: false,
            compact,
        },
    )
}
