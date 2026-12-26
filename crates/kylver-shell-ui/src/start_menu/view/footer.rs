// SPDX-License-Identifier: MIT

use kylver_kit::icons::IconName;
use kylver_kit::look::KylverLook;
use kylver_services::launcher::{LauncherActionKind, MenuKind, PowerActionKind};
use kylver_shell_core::{ComponentHost, ShellAction};
use rune::{Color, Cursor, El, Tx, col, el, row, spacer, text};
use rune_kit::TableStyle;

use super::{
    PANEL_RADIUS_BASE, control_surface_fill, count_status_pill, omacast_footer_fill, radius_px,
    scaled_font,
};
use crate::start_menu::state::{
    COPY_RETRY_BUTTON_KEY, ClipboardCopyState, FOOTER_POWER_ACTIONS, FooterPowerAction,
    LAUNCH_EDIT_BUTTON_KEY, LAUNCH_REMOVE_RECENT_BUTTON_KEY, LAUNCH_RETRY_BUTTON_KEY,
    LaunchRecoveryState, SETTINGS_BUTTON_KEY, SHELF_FOOTER_HEIGHT, StartMenuState,
    UNPIN_UNDO_BUTTON_KEY, session_power_action_for,
};

const OMACAST_FOOTER_HEIGHT: f32 = SHELF_FOOTER_HEIGHT;
const OMACAST_FOOTER_ACTION_SIZE: f32 = 28.0;
const OMACAST_FOOTER_LOGO_SIZE: f32 = 24.0;

fn default_footer_legend(state: &StartMenuState) -> String {
    if state.edit_pins {
        return "Edit pins · Move or unpin · Esc Done".to_owned();
    }
    let mut parts = vec!["←↑↓→ Navigate".to_owned()];
    if let Some(verb) = state.selected_footer_verb() {
        parts.push(format!("↵ {verb}"));
    }
    if state.is_nested_view() {
        parts.push("Bksp Back".to_owned());
        parts.push("Alt+Home Home".to_owned());
    } else if !state.pinned_tiles.is_empty() {
        parts.push("Alt+Arrows Move".to_owned());
        if let Some(range) = state.pinned_shortcut_range() {
            let noun = if range.count == 1 { "Pin" } else { "Pins" };
            parts.push(format!("{} {noun}", range.label));
        }
    }
    parts.push("Esc Close".to_owned());
    parts.join(" · ")
}

fn footer_hint_row(
    state: &StartMenuState,
    legend: String,
    look: &KylverLook,
    interactive: bool,
) -> El {
    let kit = &look.kit;
    let copy_failed = matches!(state.copy_state, ClipboardCopyState::Failed { .. });
    let launch_failed = matches!(state.launch_state, LaunchRecoveryState::Failed { .. });
    let hint_color = if copy_failed || launch_failed {
        kit.c.danger.fg
    } else {
        kit.c.text_weak
    };
    let hint_el = text(legend)
        .key("startmenu-footer-hint")
        .role("status")
        .font(scaled_font(look, kit.ty.small))
        .color(hint_color)
        .truncate()
        .shrink()
        .min_w(0.0);
    let mut hint_row = row()
        .key("startmenu-footer-hint-row")
        .gap(6.0)
        .items_center()
        .shrink()
        .min_w(0.0)
        .child(hint_el);
    if copy_failed {
        hint_row = hint_row.child(retry_copy_button(look, interactive));
    } else if launch_failed {
        hint_row = attach_launch_recovery_buttons(hint_row, state, look, interactive);
    } else if state.can_undo_unpin()
        && let Some(undo) = state.last_removed_pin.as_ref()
    {
        hint_row = hint_row.child(undo_unpin_button(look, &undo.label, interactive));
    }
    hint_row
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

fn disabled_provider_legend(
    state: &StartMenuState,
    provider: crate::start_menu::state::DisabledProvider,
) -> String {
    if state.search_rows.is_empty() {
        return format!(
            "{} · ↵ Open Launcher Settings · Esc Clear",
            provider.heading()
        );
    }
    match state.selected_footer_verb() {
        Some(verb) => format!("{} · ↵ {verb} · Esc Clear", provider.heading()),
        None => format!("{} · ↑↓ Navigate · Esc Clear", provider.heading()),
    }
}

fn scoped_legend(state: &StartMenuState, scope: &str) -> String {
    let empty = state.search_rows.is_empty();
    if empty && let Some(notice) = state.scoped_source_notice() {
        return format!("{} · ↵ Search everywhere · Esc Clear", notice.heading);
    }
    let verb = state.selected_footer_verb();
    scoped_search_legend(scope, empty, verb.as_deref())
}

fn active_search_legend(state: &StartMenuState) -> String {
    if let Some(provider) = state.disabled_provider_notice() {
        return disabled_provider_legend(state, provider);
    }
    if let Some(scope) = state.search_scope_label() {
        return scoped_legend(state, &scope);
    }
    if let Some(entry) = state
        .selected_search_row()
        .filter(|entry| entry.row.kind == MenuKind::Calculator)
    {
        return calculator_legend(&entry.row.action_kind);
    }
    search_legend(state)
}

fn command_mode_legend(state: &StartMenuState) -> String {
    let Some(entry) = state.selected_search_row() else {
        return "Esc Clear".to_owned();
    };
    let mut parts = Vec::new();
    if let Some(verb) = state.selected_footer_verb() {
        parts.push(format!("↵ {verb}"));
    }
    if !matches!(
        entry.row.action_kind,
        LauncherActionKind::RunCommand { terminal: true, .. }
    ) {
        parts.push("Shift+↵ Terminal".to_owned());
    }
    if let Some(candidate) = state.command_completion_target() {
        parts.push(format!("Tab Complete `{candidate}`"));
    }
    parts.push("Esc Clear".to_owned());
    parts.join(" · ")
}

fn footer_legend(state: &StartMenuState) -> String {
    if state.has_valid_context_menu() {
        return "↑↓ Navigate · ↵ Select · Esc Close menu".to_owned();
    }
    if let Some(hint) = &state.status_hint {
        return hint.clone();
    }
    if state.is_command_mode() {
        return command_mode_legend(state);
    }
    if state.is_searching() {
        return active_search_legend(state);
    }
    if !state.query.text.is_empty() {
        return "Esc Clear".to_owned();
    }
    default_footer_legend(state)
}

fn footer_description(state: &StartMenuState) -> Option<String> {
    if state.has_valid_context_menu() || state.status_hint.is_some() {
        return None;
    }
    if state.is_searching() && state.search_rows.is_empty() {
        return None;
    }
    state.selected_footer_description()
}

fn footer_meta_row(state: &StartMenuState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let mut meta_row = row().gap(6.0).items_center().shrink().min_w(0.0).child(
        text("Kylver")
            .font(scaled_font(look, kit.ty.small_medium))
            .color(kit.c.text_strong),
    );
    if state.is_searching() {
        let count = state.current_item_count();
        let count_text = if count == 1 {
            "1 match".to_owned()
        } else {
            format!("{count} matches")
        };
        meta_row = meta_row.child(count_status_pill(&count_text, look));
    }
    if let Some(description) = footer_description(state) {
        meta_row = meta_row.child(
            text(description)
                .key("startmenu-footer-description")
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_muted)
                .truncate()
                .shrink()
                .min_w(0.0),
        );
    }
    meta_row
}

fn footer_left_block(state: &StartMenuState, look: &KylverLook, interactive: bool) -> El {
    let brand_mark = look
        .icon_el(
            IconName::KylverLogo,
            OMACAST_FOOTER_LOGO_SIZE,
            look.kit.c.icon_accent,
        )
        .key("startmenu-footer-logo")
        .a11y_hidden();

    let legend = footer_legend(state);

    row()
        .gap(10.0)
        .items_center()
        .shrink()
        .min_w(0.0)
        .child(brand_mark)
        .child(
            col()
                .gap(1.0)
                .shrink()
                .min_w(0.0)
                .child(footer_meta_row(state, look))
                .child(footer_hint_row(state, legend, look, interactive)),
        )
}

struct InlineButtonSpec {
    key: &'static str,
    label: &'static str,
    danger: bool,
    interactive: bool,
}

fn inline_footer_button(look: &KylverLook, spec: InlineButtonSpec) -> El {
    let kit = &look.kit;
    let (fill, border, fg, hover_fill, press_fill) = if spec.danger {
        (
            kit.alpha(kit.c.danger.fg, if kit.dark { 0.18 } else { 0.14 }),
            look.border_danger,
            kit.c.danger.fg,
            kit.alpha(kit.c.danger.fg, if kit.dark { 0.28 } else { 0.22 }),
            kit.alpha(kit.c.danger.fg, if kit.dark { 0.36 } else { 0.30 }),
        )
    } else {
        (
            control_surface_fill(look),
            kit.c.border_base,
            kit.c.text_base,
            TableStyle::from_kit(kit).selected,
            kit.c.pressed,
        )
    };
    let btn = row()
        .key(spec.key)
        .px(6.0)
        .py(1.0)
        .items_center()
        .radius(radius_px(look, 4.0))
        .fill(fill)
        .border(1.0, border)
        .child(
            text(spec.label)
                .font(scaled_font(look, kit.ty.small_medium))
                .color(fg),
        );
    if !spec.interactive {
        return btn;
    }
    btn.role("button")
        .label(spec.label)
        .cursor(Cursor::Pointer)
        .hover_fill(hover_fill)
        .press_fill(press_fill)
        .focus_ring(2.0, -2.0, kit.c.border_focus)
}

fn retry_copy_button(look: &KylverLook, interactive: bool) -> El {
    let btn = inline_footer_button(
        look,
        InlineButtonSpec {
            key: COPY_RETRY_BUTTON_KEY,
            label: "Retry",
            danger: true,
            interactive,
        },
    );
    if !interactive {
        return btn;
    }
    btn.help("Retry copying to clipboard (Ctrl+C)").on_press(
        |s: &mut StartMenuState, tx: &mut Tx| {
            s.retry_clipboard_copy(Some(tx));
        },
    )
}

fn attach_launch_recovery_buttons(
    mut hint_row: El,
    state: &StartMenuState,
    look: &KylverLook,
    interactive: bool,
) -> El {
    let mut edit = inline_footer_button(
        look,
        InlineButtonSpec {
            key: LAUNCH_EDIT_BUTTON_KEY,
            label: "Edit",
            danger: false,
            interactive,
        },
    );
    let mut retry = inline_footer_button(
        look,
        InlineButtonSpec {
            key: LAUNCH_RETRY_BUTTON_KEY,
            label: "Retry",
            danger: true,
            interactive,
        },
    );
    if interactive {
        edit = edit
            .help("Restore query and selection for editing")
            .on_press(|s: &mut StartMenuState, tx: &mut Tx| {
                s.edit_failed_launch(Some(tx));
            });
        retry = retry.help("Retry the failed launch").on_press(
            |s: &mut StartMenuState, tx: &mut Tx| {
                s.retry_failed_launch(Some(tx));
            },
        );
    }
    hint_row = hint_row.child(edit).child(retry);
    if state.can_remove_missing_recent() {
        let mut remove = inline_footer_button(
            look,
            InlineButtonSpec {
                key: LAUNCH_REMOVE_RECENT_BUTTON_KEY,
                label: "Remove",
                danger: true,
                interactive,
            },
        );
        if interactive {
            remove = remove
                .help("Remove missing entry from recent files")
                .on_press(|s: &mut StartMenuState, tx: &mut Tx| {
                    s.remove_missing_recent_entry(Some(tx));
                });
        }
        hint_row = hint_row.child(remove);
    }
    hint_row
}

fn undo_unpin_button(look: &KylverLook, label: &str, interactive: bool) -> El {
    let kit = &look.kit;
    let btn = row()
        .key(UNPIN_UNDO_BUTTON_KEY)
        .px(6.0)
        .py(1.0)
        .items_center()
        .radius(radius_px(look, 4.0))
        .fill(kit.alpha(look.accent, 0.16))
        .border(1.0, kit.alpha(look.border_accent, 0.45))
        .child(
            text("Undo")
                .font(scaled_font(look, kit.ty.small_medium))
                .color(kit.c.text_accent),
        );
    if !interactive {
        return btn;
    }
    btn.role("button")
        .label(format!("Undo unpin {label}"))
        .help(format!("Undo unpin {label} (Ctrl+Z)"))
        .cursor(Cursor::Pointer)
        .hover_fill(kit.alpha(look.accent, 0.26))
        .press_fill(kit.alpha(look.accent, 0.34))
        .focus_fill(kit.alpha(look.accent, 0.26))
        .focus_border(kit.c.border_focus)
        .focus_ring(2.0, -2.0, kit.c.border_focus)
        .on_press(|s: &mut StartMenuState, tx: &mut Tx| {
            s.undo_last_unpin(Some(tx));
        })
}

pub(crate) const FOOTER_SETTINGS_ICON: IconName = IconName::Settings;

pub(crate) const fn footer_power_icon(kind: PowerActionKind) -> IconName {
    match kind {
        PowerActionKind::Lock => IconName::Lock,
        PowerActionKind::Suspend => IconName::Moon,
        PowerActionKind::Logout => IconName::LogOut,
        PowerActionKind::Reboot => IconName::RotateCcw,
        PowerActionKind::Shutdown => IconName::Power,
    }
}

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

struct FooterButton {
    key: &'static str,
    label: &'static str,
    tooltip: &'static str,
    icon: IconName,
    danger: bool,
}

impl FooterButton {
    const fn settings() -> Self {
        Self {
            key: SETTINGS_BUTTON_KEY,
            label: "Settings",
            tooltip: "Settings (Ctrl+,)",
            icon: FOOTER_SETTINGS_ICON,
            danger: false,
        }
    }

    const fn power(action: &FooterPowerAction) -> Self {
        Self {
            key: action.key,
            label: action.label,
            tooltip: action.tooltip,
            icon: footer_power_icon(action.kind),
            danger: action.danger,
        }
    }

    fn render(self, look: &KylverLook) -> El {
        let style = footer_button_style(look, self.danger);
        row()
            .key(self.key)
            .role("button")
            .label(self.label)
            .help(self.tooltip)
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
                look.icon_el(self.icon, 15.0, style.rest_icon)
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

fn footer_actions_row(settings_btn: El, look: &KylverLook) -> El {
    row()
        .key("startmenu-footer-actions")
        .h(OMACAST_FOOTER_ACTION_SIZE)
        .gap(4.0)
        .items_center()
        .child(settings_btn)
        .child(el().w(1.0).h(16.0).mx(4.0).fill(look.border_subtle))
}

pub(super) fn footer_bar(state: &StartMenuState, look: &KylverLook, compact: bool) -> El {
    let settings_btn =
        FooterButton::settings()
            .render(look)
            .on_press(|s: &mut StartMenuState, tx: &mut Tx| {
                s.trigger_open_settings(Some(tx));
            });

    let actions_row = FOOTER_POWER_ACTIONS.iter().fold(
        footer_actions_row(settings_btn, look),
        |actions, action| {
            let kind = action.kind;
            actions.child(FooterButton::power(action).render(look).on_press(
                move |s: &mut StartMenuState, tx: &mut Tx| {
                    s.trigger_power_action(kind, Some(tx));
                },
            ))
        },
    );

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

    let actions_row = FOOTER_POWER_ACTIONS.iter().fold(
        footer_actions_row(settings_btn, look),
        |actions, action| {
            let kind = action.kind;
            let session_action = session_power_action_for(kind);
            actions.child(FooterButton::power(action).render(look).on_press(
                move |host: &mut ComponentHost| {
                    let skip_confirm = matches!(kind, PowerActionKind::Lock)
                        || !host.ctx.snapshot.config.power_confirm_policy().enabled;
                    host.dispatch(ShellAction::HideLauncher);
                    host.dispatch(ShellAction::RequestSessionAction {
                        action: session_action,
                        skip_confirm,
                    });
                },
            ))
        },
    );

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
