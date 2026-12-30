// SPDX-License-Identifier: MIT

use kylver_kit::icons::IconName;
use kylver_kit::look::KylverLook;
use kylver_services::launcher::{LauncherActionKind, MenuKind, PowerActionKind, RecentFilesStatus};
use kylver_shell_core::{ComponentHost, ShellAction};
use rune::{Color, Cursor, El, TextStyle, Tx, row, spacer, text};
use rune_kit::TableStyle;

use super::{
    PANEL_RADIUS_BASE, control_surface_fill, count_status_pill, omacast_footer_fill, radius_px,
    scaled_font, surface_fill,
};
use crate::start_menu::state::{
    COPY_RETRY_BUTTON_KEY, ClipboardCopyState, FOOTER_POWER_ACTIONS, FooterPowerAction,
    LAUNCH_EDIT_BUTTON_KEY, LAUNCH_REMOVE_RECENT_BUTTON_KEY, LAUNCH_RETRY_BUTTON_KEY,
    LaunchRecoveryState, PrefixScope, SETTINGS_BUTTON_KEY, SHELF_FOOTER_HEIGHT, SHELF_WIDTH,
    StartMenuState, UNPIN_UNDO_BUTTON_KEY, UPDATE_BUTTON_KEY, UpdateIndicator,
    session_power_action_for,
};

const OMACAST_FOOTER_HEIGHT: f32 = SHELF_FOOTER_HEIGHT;
const OMACAST_FOOTER_ACTION_SIZE: f32 = 28.0;
const KEYCAP_RADIUS_BASE: f32 = 3.0;
const FOOTER_ACTION_GAP: f32 = 4.0;
const FOOTER_HINT_GAP: f32 = 12.0;

#[derive(Clone, Copy)]
enum KeycapKind {
    Return,
    AltArrows,
    ShiftReturn,
    CtrlReturn,
    Key(&'static str),
}

impl KeycapKind {
    const fn a11y_name(self) -> &'static str {
        match self {
            Self::Return => "↵",
            Self::AltArrows => "Alt+←→",
            Self::ShiftReturn => "Shift+↵",
            Self::CtrlReturn => "Ctrl+↵",
            Self::Key(label) => label,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum HintPriority {
    Primary,
    Secondary,
    Tertiary,
}

struct FooterHint {
    keycap: KeycapKind,
    label: &'static str,
    priority: HintPriority,
}

impl FooterHint {
    const fn new(keycap: KeycapKind, label: &'static str) -> Self {
        Self {
            keycap,
            label,
            priority: HintPriority::Primary,
        }
    }

    const fn secondary(keycap: KeycapKind, label: &'static str) -> Self {
        Self {
            keycap,
            label,
            priority: HintPriority::Secondary,
        }
    }

    const fn tertiary(keycap: KeycapKind, label: &'static str) -> Self {
        Self {
            keycap,
            label,
            priority: HintPriority::Tertiary,
        }
    }
}

enum FooterContent {
    Hints {
        title: Option<String>,
        status: Option<String>,
        hints: Vec<FooterHint>,
    },
    Status {
        message: String,
    },
}

fn drag_footer_content(state: &StartMenuState) -> Option<FooterContent> {
    let drag = state.shelf_drag.active.as_ref().filter(|d| d.dragging)?;
    let total = state.pinned_tiles.len().max(1);
    let pos = drag
        .target_index
        .unwrap_or(drag.source_index)
        .min(total - 1)
        + 1;
    Some(FooterContent::Hints {
        title: Some(drag.label.clone()),
        status: Some(format!("Position {pos} of {total}")),
        hints: vec![FooterHint::new(KeycapKind::Key("Esc"), "Cancel")],
    })
}

fn command_footer_content(state: &StartMenuState) -> FooterContent {
    let title = state.selected_footer_title();
    let Some(entry) = state.selected_search_row() else {
        return FooterContent::Hints {
            title,
            status: None,
            hints: vec![FooterHint::new(KeycapKind::Key("Esc"), "Clear")],
        };
    };
    let mut hints = Vec::new();
    if let Some(verb) = state.selected_footer_short_verb() {
        hints.push(FooterHint::new(KeycapKind::Return, verb));
    }
    if !matches!(
        entry.row.action_kind,
        LauncherActionKind::RunCommand { terminal: true, .. }
    ) {
        hints.push(FooterHint::tertiary(KeycapKind::ShiftReturn, "Terminal"));
    }
    if state.command_completion_target().is_some() {
        hints.push(FooterHint::secondary(KeycapKind::Key("Tab"), "Complete"));
    }
    hints.push(FooterHint::new(KeycapKind::Key("Esc"), "Clear"));
    FooterContent::Hints {
        title,
        status: None,
        hints,
    }
}

fn files_index_status(state: &StartMenuState) -> Option<String> {
    if state.prefix_search_scope() != Some(PrefixScope::Files) {
        return None;
    }
    let index = &state.launcher.file_index;
    let label = if index.is_indexing() {
        "Indexing…"
    } else if index.coverage().is_partial() {
        "Partial index"
    } else {
        return None;
    };
    let count = state.current_item_count();
    if count == 0 {
        Some(label.to_owned())
    } else if count == 1 {
        Some(format!("1 match · {label}"))
    } else {
        Some(format!("{count} matches · {label}"))
    }
}

fn prefix_empty_footer_title(state: &StartMenuState, heading: &str) -> String {
    match state.prefix_search_scope() {
        Some(PrefixScope::Windows) => "Open Windows · 0".to_owned(),
        Some(PrefixScope::Files)
            if !state.launcher.file_index.is_empty() || state.launcher.file_index.is_indexing() =>
        {
            "Files · 0".to_owned()
        }
        Some(PrefixScope::Files)
            if matches!(
                state.effective_recent_status(),
                RecentFilesStatus::Empty | RecentFilesStatus::Loaded
            ) =>
        {
            "Recent Files · 0".to_owned()
        }
        _ => heading.to_owned(),
    }
}

fn prefix_empty_footer_content(state: &StartMenuState, heading: &str) -> FooterContent {
    let mut hints = Vec::new();
    if state.prefix_query_body().is_some() {
        hints.push(FooterHint::new(KeycapKind::Return, "Search all"));
    }
    hints.push(FooterHint::new(KeycapKind::Key("Esc"), "Clear"));
    FooterContent::Hints {
        title: Some(prefix_empty_footer_title(state, heading)),
        status: files_index_status(state),
        hints,
    }
}

fn empty_search_footer_content(state: &StartMenuState) -> FooterContent {
    if let Some(notice) = state.prefix_empty_notice() {
        return prefix_empty_footer_content(state, notice.heading);
    }
    FooterContent::Hints {
        title: Some("No matches".to_owned()),
        status: None,
        hints: vec![FooterHint::new(KeycapKind::Key("Esc"), "Clear")],
    }
}

fn search_footer_content(state: &StartMenuState) -> FooterContent {
    if let Some(provider) = state.disabled_provider_notice() {
        let mut hints = Vec::new();
        if state.search_rows.is_empty() {
            hints.push(FooterHint::new(KeycapKind::Return, "Settings"));
        } else if let Some(verb) = state.selected_footer_short_verb() {
            hints.push(FooterHint::new(KeycapKind::Return, verb));
        }
        hints.push(FooterHint::new(KeycapKind::Key("Esc"), "Clear"));
        return FooterContent::Hints {
            title: Some(provider.heading().to_owned()),
            status: None,
            hints,
        };
    }
    if let Some(scope) = state.search_scope_label() {
        return scoped_search_footer_content(state, &scope);
    }
    if let Some(entry) = state
        .selected_search_row()
        .filter(|entry| entry.row.kind == MenuKind::Calculator)
    {
        return calculator_footer_content(state, &entry.row.action_kind);
    }
    if state.search_rows.is_empty() {
        return empty_search_footer_content(state);
    }
    let mut hints = Vec::new();
    if let Some(verb) = state.selected_footer_short_verb() {
        hints.push(FooterHint::new(KeycapKind::Return, verb));
    }
    hints.push(FooterHint::new(KeycapKind::Key("Esc"), "Clear"));
    FooterContent::Hints {
        title: state.selected_footer_title(),
        status: files_index_status(state),
        hints,
    }
}

fn scoped_search_footer_content(state: &StartMenuState, scope: &str) -> FooterContent {
    if state.search_rows.is_empty() {
        let title = state.scoped_source_notice().map_or_else(
            || format!("{scope} · 0"),
            |notice| notice.heading.to_owned(),
        );
        return FooterContent::Hints {
            title: Some(title),
            status: None,
            hints: vec![
                FooterHint::new(KeycapKind::Return, "Search all"),
                FooterHint::new(KeycapKind::Key("Esc"), "Clear"),
            ],
        };
    }
    let mut hints = Vec::new();
    if let Some(verb) = state.selected_footer_short_verb() {
        hints.push(FooterHint::new(KeycapKind::Return, verb));
    }
    hints.push(FooterHint::secondary(KeycapKind::CtrlReturn, "Search all"));
    hints.push(FooterHint::new(KeycapKind::Key("Esc"), "Clear"));
    FooterContent::Hints {
        title: state.selected_footer_title(),
        status: None,
        hints,
    }
}

fn calculator_footer_content(
    state: &StartMenuState,
    action_kind: &LauncherActionKind,
) -> FooterContent {
    if matches!(action_kind, LauncherActionKind::CopyText { .. }) {
        FooterContent::Hints {
            title: state.selected_footer_title(),
            status: None,
            hints: vec![
                FooterHint::new(KeycapKind::Return, "Copy"),
                FooterHint::new(KeycapKind::Key("Esc"), "Clear"),
            ],
        }
    } else {
        FooterContent::Hints {
            title: Some("Edit expression".to_owned()),
            status: None,
            hints: vec![FooterHint::new(KeycapKind::Key("Esc"), "Clear")],
        }
    }
}

fn default_footer_content(state: &StartMenuState) -> FooterContent {
    if state.edit_pins {
        return FooterContent::Hints {
            title: Some("Edit pins".to_owned()),
            status: None,
            hints: vec![FooterHint::new(KeycapKind::Key("Esc"), "Done")],
        };
    }
    let mut hints = Vec::new();
    if let Some(verb) = state.selected_footer_short_verb() {
        hints.push(FooterHint::new(KeycapKind::Return, verb));
    }
    if state.is_nested_view() {
        hints.push(FooterHint::secondary(KeycapKind::Key("Backspace"), "Back"));
    } else if !state.pinned_tiles.is_empty() {
        hints.push(FooterHint::secondary(KeycapKind::AltArrows, "Move"));
    }
    FooterContent::Hints {
        title: state.selected_footer_title(),
        status: None,
        hints,
    }
}

fn footer_content(state: &StartMenuState) -> FooterContent {
    if state.has_valid_context_menu() {
        let title = state.context_menu.as_ref().map(|ctx| ctx.label.clone());
        return FooterContent::Hints {
            title,
            status: None,
            hints: vec![
                FooterHint::new(KeycapKind::Return, "Select"),
                FooterHint::new(KeycapKind::Key("Esc"), "Close"),
            ],
        };
    }
    if let Some(drag_content) = drag_footer_content(state) {
        return drag_content;
    }
    if let Some(hint) = &state.status_hint {
        return FooterContent::Status {
            message: hint.clone(),
        };
    }
    if state.is_command_mode() {
        return command_footer_content(state);
    }
    if state.is_searching() {
        return search_footer_content(state);
    }
    if !state.query.text.is_empty() {
        return FooterContent::Hints {
            title: None,
            status: None,
            hints: vec![FooterHint::new(KeycapKind::Key("Esc"), "Clear")],
        };
    }
    default_footer_content(state)
}

fn hints_a11y_label(status: Option<&str>, hints: &[FooterHint]) -> String {
    let mut parts = Vec::new();
    if let Some(st) = status {
        parts.push(st.to_owned());
    }
    for hint in hints {
        parts.push(format!("{} {}", hint.keycap.a11y_name(), hint.label));
    }
    parts.join(" · ")
}

fn keycap_text(label: &'static str, look: &KylverLook) -> El {
    let kit = &look.kit;
    text(label)
        .font(scaled_font(look, kit.ty.small_medium))
        .color(kit.c.text_strong)
        .a11y_hidden()
}

pub(crate) fn keycap_fill(look: &KylverLook) -> Color {
    surface_fill(look, look.bg_elevated, look.bg_elevated, 0.72)
}

pub(crate) fn keycap_border(look: &KylverLook) -> Color {
    let footer_bg = crate::composite_srgb_over(omacast_footer_fill(look), look.bg_overlay);
    let base = Color {
        a: 1.0,
        ..look.border_base
    };
    let blended = crate::composite_srgb_over(look.kit.alpha(look.text_muted, 0.45), base);
    if crate::linear_contrast_ratio(blended, footer_bg) >= 3.0 {
        return blended;
    }
    let mut best = blended;
    for step in 1..=10 {
        let candidate =
            crate::composite_srgb_over(look.kit.alpha(look.text_base, step as f32 * 0.1), base);
        best = candidate;
        if crate::linear_contrast_ratio(candidate, footer_bg) >= 3.0 {
            break;
        }
    }
    best
}

fn render_keycap(kind: KeycapKind, look: &KylverLook) -> El {
    let kit = &look.kit;
    let scale = look.font_scale().max(1.0);
    let min_h = (21.0 * scale).round();
    let icon_sz = (12.0 * scale).round();
    let mut cap = row()
        .min_h(min_h)
        .px(6.0)
        .gap(3.0)
        .center()
        .radius(radius_px(look, KEYCAP_RADIUS_BASE))
        .fill(keycap_fill(look))
        .border(1.0, keycap_border(look))
        .a11y_hidden();
    match kind {
        KeycapKind::Return => {
            cap = cap.min_w((26.0 * scale).round()).child(look.icon_el(
                IconName::CornerDownLeft,
                icon_sz,
                kit.c.text_strong,
            ));
        }
        KeycapKind::AltArrows => {
            cap = cap
                .px(7.0)
                .child(keycap_text("Alt +", look))
                .child(look.icon_el(IconName::ArrowLeft, icon_sz, kit.c.text_strong))
                .child(look.icon_el(IconName::ArrowRight, icon_sz, kit.c.text_strong));
        }
        KeycapKind::ShiftReturn => {
            cap = cap.child(keycap_text("Shift +", look)).child(look.icon_el(
                IconName::CornerDownLeft,
                icon_sz,
                kit.c.text_strong,
            ));
        }
        KeycapKind::CtrlReturn => {
            cap = cap.child(keycap_text("Ctrl +", look)).child(look.icon_el(
                IconName::CornerDownLeft,
                icon_sz,
                kit.c.text_strong,
            ));
        }
        KeycapKind::Key(label) => {
            cap = cap.child(keycap_text(label, look));
        }
    }
    cap
}

fn render_hint_item(hint: &FooterHint, look: &KylverLook) -> El {
    let kit = &look.kit;
    row()
        .gap(6.0)
        .items_center()
        .child(render_keycap(hint.keycap, look))
        .child(
            text(hint.label)
                .font(scaled_font(look, kit.ty.small_medium))
                .color(kit.c.text_base)
                .a11y_hidden(),
        )
}

fn footer_title_el(title: String, look: &KylverLook) -> El {
    let kit = &look.kit;
    text(title)
        .key("startmenu-footer-title")
        .font(scaled_font(
            look,
            TextStyle {
                size: 13.0,
                weight: 600.0,
                ..kit.ty.small_medium
            },
        ))
        .color(kit.c.text_strong)
        .truncate()
        .shrink()
        .min_w(0.0)
}

fn footer_status_row(
    state: &StartMenuState,
    message: String,
    look: &KylverLook,
    interactive: bool,
) -> El {
    let kit = &look.kit;
    let copy_failed = matches!(state.copy_state, ClipboardCopyState::Failed { .. });
    let launch_failed = matches!(state.launch_state, LaunchRecoveryState::Failed { .. });
    let hint_color = if copy_failed || launch_failed {
        kit.c.danger.fg
    } else {
        kit.c.text_base
    };
    let hint_el = text(message)
        .key("startmenu-footer-hint")
        .role("status")
        .font(scaled_font(look, kit.ty.small_medium))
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

fn footer_hints_cluster(status: Option<String>, hints: Vec<FooterHint>, look: &KylverLook) -> El {
    let kit = &look.kit;
    let a11y_label = hints_a11y_label(status.as_deref(), &hints);
    let mut cluster = row()
        .key("startmenu-footer-hint")
        .role("status")
        .label(a11y_label)
        .gap(FOOTER_HINT_GAP)
        .items_center()
        .shrink()
        .min_w(0.0);
    if let Some(st) = status {
        cluster = cluster.child(
            text(st)
                .key("startmenu-footer-status")
                .font(scaled_font(look, kit.ty.small_medium))
                .color(kit.c.text_accent)
                .truncate()
                .shrink()
                .min_w(0.0)
                .a11y_hidden(),
        );
    }
    hints
        .iter()
        .fold(cluster, |c, hint| c.child(render_hint_item(hint, look)))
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
    panel_w: f32,
}

struct FooterHintsData {
    title: Option<String>,
    status: Option<String>,
    hints: Vec<FooterHint>,
}

fn footer_spacing(compact: bool) -> (f32, f32) {
    if compact { (12.0, 8.0) } else { (16.0, 12.0) }
}

fn footer_title_hints_gap(compact: bool) -> f32 {
    if compact { 12.0 } else { 20.0 }
}

fn hint_char_advance(look: &KylverLook, font_size: f32) -> f32 {
    let sans = look.families.sans.to_ascii_lowercase();
    let is_mono = sans.contains("mono")
        || sans.contains("fira")
        || sans.contains("jetbrains")
        || sans.contains("hack")
        || sans.contains("consolas")
        || sans.contains("inconsolata")
        || sans.contains("nerd");
    font_size * if is_mono { 0.66 } else { 0.56 }
}

fn estimate_keycap_width(kind: KeycapKind, scale: f32, icon_sz: f32, char_w: f32) -> f32 {
    let pad = 12.0;
    let gap = 3.0;
    match kind {
        KeycapKind::Return => (26.0 * scale).round().max(pad + icon_sz),
        KeycapKind::AltArrows => 14.0 + 5.0 * char_w + gap + icon_sz + gap + icon_sz,
        KeycapKind::ShiftReturn => pad + 7.0 * char_w + gap + icon_sz,
        KeycapKind::CtrlReturn => pad + 6.0 * char_w + gap + icon_sz,
        KeycapKind::Key(label) => pad + label.chars().count() as f32 * char_w,
    }
}

fn estimate_hints_cluster_width(
    hints: &[FooterHint],
    status: Option<&str>,
    look: &KylverLook,
) -> f32 {
    let scale = look.font_scale().max(1.0);
    let font_size = scaled_font(look, look.kit.ty.small_medium).size;
    let char_w = hint_char_advance(look, font_size);
    let icon_sz = (12.0 * scale).round();
    let mut item_count = 0usize;
    let mut total = 0.0_f32;
    if let Some(st) = status {
        total += st.chars().count() as f32 * char_w;
        item_count += 1;
    }
    for hint in hints {
        let cap_w = estimate_keycap_width(hint.keycap, scale, icon_sz, char_w);
        let label_w = hint.label.chars().count() as f32 * char_w;
        total += cap_w + 6.0 + label_w;
        item_count += 1;
    }
    total + item_count.saturating_sub(1) as f32 * FOOTER_HINT_GAP
}

fn drop_lowest_priority_hint(hints: &mut Vec<FooterHint>) -> bool {
    let Some(max_prio) = hints.iter().map(|h| h.priority).max() else {
        return false;
    };
    let Some(pos) = hints.iter().rposition(|h| h.priority == max_prio) else {
        return false;
    };
    hints.remove(pos);
    true
}

struct FooterCtx<'a> {
    state: &'a StartMenuState,
    look: &'a KylverLook,
    layout: &'a FooterLayout,
}

struct FooterLead<'a> {
    has_title: bool,
    status: Option<&'a str>,
    count_pill_text: Option<&'a str>,
}

fn count_pill_width(pill_text: Option<&str>, has_title: bool, look: &KylverLook) -> f32 {
    let Some(text) = pill_text else {
        return 0.0;
    };
    let pill_font_size = scaled_font(
        look,
        TextStyle {
            size: 9.5,
            weight: 600.0,
            ..look.kit.ty.small_medium
        },
    )
    .size;
    let pill_w = 14.0 + text.chars().count() as f32 * hint_char_advance(look, pill_font_size);
    let pill_gap = if has_title { 8.0 } else { 0.0 };
    pill_w + pill_gap
}

fn min_title_width(panel_w: f32, scale: f32) -> f32 {
    let base = if panel_w < SHELF_WIDTH { 48.0 } else { 44.0 };
    base * scale
}

fn update_pill_width(indicator: Option<&UpdateIndicator>, look: &KylverLook) -> f32 {
    let Some(ind) = indicator else {
        return 0.0;
    };
    let font_size = scaled_font(look, look.kit.ty.small_medium).size;
    let label_w = ind.badge_label.chars().count() as f32 * hint_char_advance(look, font_size);
    // Horizontal padding (16) + 2px borders + 6px dot + 6px gap + label + trailing gap.
    16.0 + 2.0 + 6.0 + 6.0 + label_w + FOOTER_ACTION_GAP
}

fn footer_hint_budget(
    lead: &FooterLead<'_>,
    indicator: Option<&UpdateIndicator>,
    look: &KylverLook,
    layout: &FooterLayout,
) -> f32 {
    let scale = look.font_scale().max(1.0);
    let (pad_x, bar_gap) = footer_spacing(layout.compact);
    let actions_w = (FOOTER_POWER_ACTIONS.len() + 1) as f32 * OMACAST_FOOTER_ACTION_SIZE
        + FOOTER_POWER_ACTIONS.len() as f32 * FOOTER_ACTION_GAP
        + update_pill_width(indicator, look);
    let available = (layout.panel_w - 2.0 * pad_x - bar_gap - actions_w).max(0.0);
    let has_lead = lead.has_title || lead.count_pill_text.is_some();
    let lead_gap = if has_lead {
        footer_title_hints_gap(layout.compact)
    } else {
        0.0
    };
    let pill_w = count_pill_width(lead.count_pill_text, lead.has_title, look);
    let title_w = if lead.has_title {
        min_title_width(layout.panel_w, scale)
    } else {
        0.0
    };
    (available - lead_gap - pill_w - title_w).max(0.0)
}

fn fit_footer_hints(hints: &mut Vec<FooterHint>, lead: &FooterLead<'_>, ctx: &FooterCtx<'_>) {
    if hints.is_empty() {
        return;
    }
    let budget = footer_hint_budget(
        lead,
        ctx.state.update_indicator.as_ref(),
        ctx.look,
        ctx.layout,
    );
    while !hints.is_empty() && estimate_hints_cluster_width(hints, lead.status, ctx.look) > budget {
        if !drop_lowest_priority_hint(hints) {
            break;
        }
    }
}

fn is_empty_scoped_or_prefix_search(state: &StartMenuState) -> bool {
    state.current_item_count() == 0
        && (state.search_scope_label().is_some() || state.prefix_search_scope().is_some())
}

fn search_count_pill_text(state: &StartMenuState, has_status: bool) -> Option<String> {
    if !state.is_searching() {
        return None;
    }
    if has_status {
        return None;
    }
    if state.has_valid_context_menu() {
        return None;
    }
    if is_empty_scoped_or_prefix_search(state) {
        return None;
    }
    let count = state.current_item_count();
    if count == 1 {
        Some("1 match".to_owned())
    } else {
        Some(format!("{count} matches"))
    }
}

fn append_footer_hints(bar: El, mut data: FooterHintsData, ctx: &FooterCtx<'_>) -> El {
    let count_pill_text = search_count_pill_text(ctx.state, data.status.is_some());
    let has_title = data.title.is_some();
    let lead_spec = FooterLead {
        has_title,
        status: data.status.as_deref(),
        count_pill_text: count_pill_text.as_deref(),
    };
    fit_footer_hints(&mut data.hints, &lead_spec, ctx);
    let has_hints = data.status.is_some() || !data.hints.is_empty();
    let has_lead = has_title || count_pill_text.is_some();
    let mut left_group = row()
        .gap(footer_title_hints_gap(ctx.layout.compact))
        .items_center()
        .shrink()
        .min_w(0.0);

    if has_lead {
        let mut lead = row().gap(8.0).items_center().shrink().min_w(0.0);
        if let Some(title_text) = data.title {
            lead = lead.child(footer_title_el(title_text, ctx.look));
        }
        if let Some(pill_text) = count_pill_text {
            lead = lead.child(count_status_pill(&pill_text, ctx.look));
        }
        left_group = left_group.child(lead);
    }
    if has_hints {
        left_group = left_group.child(footer_hints_cluster(data.status, data.hints, ctx.look));
    }
    bar.child(left_group).child(spacer())
}

fn footer_bar_shell(state: &StartMenuState, look: &KylverLook, layout: FooterLayout) -> El {
    let footer_h = (OMACAST_FOOTER_HEIGHT * look.font_scale().max(1.0)).round();
    let r = radius_px(look, PANEL_RADIUS_BASE);
    let (pad_x, gap) = footer_spacing(layout.compact);

    let bar = row()
        .key("startmenu-footer")
        .w_full()
        .min_w(0.0)
        .min_h(footer_h)
        .px(pad_x)
        .gap(gap)
        .items_center()
        .fill(omacast_footer_fill(look))
        .corners([0.0, 0.0, r, r]);

    let bar = match footer_content(state) {
        FooterContent::Status { message } => bar
            .child(footer_status_row(state, message, look, layout.interactive))
            .child(spacer()),
        FooterContent::Hints {
            title,
            status,
            hints,
        } => {
            let ctx = FooterCtx {
                state,
                look,
                layout: &layout,
            };
            append_footer_hints(
                bar,
                FooterHintsData {
                    title,
                    status,
                    hints,
                },
                &ctx,
            )
        }
    };

    bar.child(layout.actions_row)
}

fn update_pill_border(look: &KylverLook, restart_required: bool) -> Color {
    let kit = &look.kit;
    let footer_bg = crate::composite_srgb_over(omacast_footer_fill(look), look.bg_overlay);
    let base = if restart_required {
        kit.c.warning.icon
    } else {
        look.border_accent
    };
    let preferred = kit.alpha(base, 0.85);
    let composited = crate::composite_srgb_over(preferred, footer_bg);
    if crate::linear_contrast_ratio(composited, footer_bg) >= 3.0 {
        return preferred;
    }
    let solid = Color { a: 1.0, ..base };
    if crate::linear_contrast_ratio(solid, footer_bg) >= 3.0 {
        return solid;
    }
    keycap_border(look)
}

fn footer_update_pill(indicator: &UpdateIndicator, look: &KylverLook, interactive: bool) -> El {
    let style = footer_button_style(look, false);
    let kit = &look.kit;
    let (dot_color, pill_fill) = if indicator.restart_required {
        (
            kit.c.warning.icon,
            kit.alpha(kit.c.warning.fg, if kit.dark { 0.16 } else { 0.12 }),
        )
    } else {
        (
            kit.c.icon_accent,
            kit.alpha(kit.c.bg_accent, if kit.dark { 0.14 } else { 0.10 }),
        )
    };
    let pill_border = update_pill_border(look, indicator.restart_required);
    let dot = rune::el()
        .size(6.0, 6.0)
        .radius(3.0)
        .fill(dot_color)
        .a11y_hidden();
    let label = text(indicator.badge_label)
        .font(scaled_font(look, kit.ty.small_medium))
        .color(kit.c.text_strong)
        .a11y_hidden();
    let pill = row()
        .key(UPDATE_BUTTON_KEY)
        .role("button")
        .label(indicator.tooltip.clone())
        .help(indicator.tooltip.clone())
        .min_h(OMACAST_FOOTER_ACTION_SIZE)
        .px(8.0)
        .py(4.0)
        .gap(6.0)
        .items_center()
        .radius(radius_px(look, 4.0))
        .fill(pill_fill)
        .border(1.0, pill_border)
        .hover_fill(style.hover_fill)
        .hover_border(style.hover_border)
        .press_fill(style.press_fill)
        .press_border(style.press_border)
        .press_scale(0.97)
        .focus_fill(style.hover_fill)
        .focus_border(style.hover_border)
        .cursor(Cursor::Pointer)
        .child(dot)
        .child(label);
    if !interactive {
        return pill;
    }
    pill.focusable(true)
        .tab_always(true)
        .press_on_return()
        .focus_ring(2.0, -2.0, kit.c.border_focus)
}

fn footer_actions_row(update_btn: Option<El>, settings_btn: El) -> El {
    let mut actions = row()
        .key("startmenu-footer-actions")
        .min_h(OMACAST_FOOTER_ACTION_SIZE)
        .gap(FOOTER_ACTION_GAP)
        .items_center();
    if let Some(btn) = update_btn {
        actions = actions.child(btn);
    }
    actions.child(settings_btn)
}

pub(super) fn footer_bar(
    state: &StartMenuState,
    look: &KylverLook,
    compact: bool,
    panel_w: f32,
) -> El {
    let update_btn = state.update_indicator.as_ref().map(|indicator| {
        footer_update_pill(indicator, look, true).on_press(|s: &mut StartMenuState, tx: &mut Tx| {
            s.open_updates_settings(Some(tx));
        })
    });
    let settings_btn =
        FooterButton::settings()
            .render(look)
            .on_press(|s: &mut StartMenuState, tx: &mut Tx| {
                s.trigger_open_settings(Some(tx));
            });

    let actions_row = FOOTER_POWER_ACTIONS.iter().fold(
        footer_actions_row(update_btn, settings_btn),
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
            panel_w,
        },
    )
}

pub(super) fn component_footer_bar(
    state: &StartMenuState,
    look: &KylverLook,
    compact: bool,
    panel_w: f32,
) -> El {
    let update_btn = state.update_indicator.as_ref().map(|indicator| {
        footer_update_pill(indicator, look, false).on_press(|host: &mut ComponentHost| {
            host.dispatch(ShellAction::OpenSettings(Some("updates".to_owned())));
            host.dispatch(ShellAction::HideLauncher);
        })
    });
    let settings_btn =
        FooterButton::settings()
            .render(look)
            .on_press(|host: &mut ComponentHost| {
                host.dispatch(ShellAction::OpenSettings(None));
                host.dispatch(ShellAction::HideLauncher);
            });

    let actions_row = FOOTER_POWER_ACTIONS.iter().fold(
        footer_actions_row(update_btn, settings_btn),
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
            panel_w,
        },
    )
}
