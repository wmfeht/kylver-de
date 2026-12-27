// SPDX-License-Identifier: MIT

use kylver_kit::icons::IconName;
use kylver_kit::look::KylverLook;
use kylver_services::launcher::RecentFilesStatus;
use rune::{Cursor, El, LiveRegion, Tx, col, row, text};

use super::lists::search_everywhere_button;
use super::{RenderMode, control_surface_fill, muted_pill_fill, radius_px, scaled_font};
use crate::start_menu::state::{
    DisabledProvider, NoticeCopy, PrefixScope, StartMenuState, recent_notice_copy,
    recent_scoped_empty_copy, windows_disabled_copy,
};

fn open_settings_button(look: &KylverLook, mode: RenderMode, primary: bool) -> El {
    let kit = &look.kit;
    let (fill, border, fg) = if primary {
        (
            kit.alpha(look.accent, 0.16),
            kit.alpha(look.border_accent, 0.45),
            kit.c.text_accent,
        )
    } else {
        (muted_pill_fill(look), kit.c.border_muted, kit.c.text_base)
    };
    let mut btn = row()
        .key("startmenu-open-settings-btn")
        .role("button")
        .label("Open Launcher Settings")
        .px(if primary { 12.0 } else { 8.0 })
        .py(if primary { 6.0 } else { 4.0 })
        .gap(6.0)
        .items_center()
        .radius(radius_px(look, 4.0))
        .fill(fill)
        .border(1.0, border)
        .child(look.icon_el(
            IconName::Settings,
            if primary { 13.0 } else { 11.0 },
            if primary {
                kit.c.icon_accent
            } else {
                kit.c.icon_muted
            },
        ))
        .child(
            text("Open Launcher Settings")
                .font(scaled_font(look, kit.ty.small_medium))
                .color(fg),
        );
    if mode == RenderMode::Interactive {
        btn = btn
            .hover(kit.c.hover)
            .focus_ring(2.0, -2.0, kit.c.border_focus)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut StartMenuState, tx: &mut Tx| {
                s.open_launcher_settings(Some(tx));
            });
    }
    btn
}

fn provider_icon(provider: DisabledProvider) -> IconName {
    match provider {
        DisabledProvider::Calculator => IconName::Calculator,
        DisabledProvider::CommandRunner => IconName::Terminal,
    }
}

pub(super) fn disabled_provider_empty_state(
    provider: DisabledProvider,
    look: &KylverLook,
    mode: RenderMode,
) -> El {
    let kit = &look.kit;
    col()
        .key("startmenu-disabled-provider-empty")
        .w_full()
        .grow(1.0)
        .px(24.0)
        .center()
        .gap(6.0)
        .child(look.icon_el(provider_icon(provider), 22.0, kit.c.icon_muted))
        .child(
            text(provider.heading())
                .role("status")
                .live_region(LiveRegion::Polite)
                .font(scaled_font(look, kit.ty.ui))
                .color(kit.c.text_base),
        )
        .child(
            text(provider.detail())
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak),
        )
        .child(row().pt(6.0).child(open_settings_button(look, mode, true)))
}

fn conflict_manage_button(look: &KylverLook, mode: RenderMode) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let mut btn = row()
        .key("startmenu-conflict-manage-btn")
        .role("button")
        .label("Manage launcher providers")
        .px(8.0)
        .py(4.0)
        .gap(5.0)
        .items_center()
        .shrink()
        .radius(radius_px(look, 4.0))
        .fill(kit.alpha(c.warning.fg, if kit.dark { 0.18 } else { 0.14 }))
        .border(1.0, kit.alpha(c.warning.fg, 0.45))
        .child(
            text("Manage")
                .font(scaled_font(look, kit.ty.small_medium))
                .color(c.warning.fg),
        );
    if mode == RenderMode::Interactive {
        btn = btn
            .hover(kit.c.hover)
            .focus_ring(2.0, -2.0, kit.c.border_focus)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut StartMenuState, tx: &mut Tx| {
                s.open_launcher_settings(Some(tx));
            });
    }
    btn
}

pub(super) fn conflict_banner(
    conflict: &kylver_services::launcher::ProviderConflictDiagnostic,
    look: &KylverLook,
    mode: RenderMode,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    row()
        .key("startmenu-conflict-banner")
        .role("status")
        .live_region(LiveRegion::Polite)
        .label(conflict.summary.clone())
        .w_full()
        .px(16.0)
        .py(8.0)
        .gap(10.0)
        .items_center()
        .fill(kit.alpha(c.warning.fg, if kit.dark { 0.12 } else { 0.08 }))
        .border(1.0, kit.alpha(c.warning.fg, 0.35))
        .child(look.icon_el(IconName::Warning, 15.0, c.warning.icon))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(format!(
                        "Conflict on {} ({})",
                        conflict.display_trigger, conflict.predicate
                    ))
                    .font(scaled_font(look, kit.ty.small_medium))
                    .color(c.text_strong)
                    .truncate(),
                )
                .child(
                    text(format!(
                        "Claimed by {} · Using {}",
                        conflict.provider_ids.join(", "),
                        conflict.fallback.description()
                    ))
                    .font(scaled_font(look, kit.ty.small))
                    .color(c.text_muted)
                    .truncate(),
                ),
        )
        .child(conflict_manage_button(look, mode))
}

pub(super) fn disabled_provider_banner(
    provider: DisabledProvider,
    look: &KylverLook,
    mode: RenderMode,
) -> El {
    let kit = &look.kit;
    row()
        .key("startmenu-disabled-provider-banner")
        .role("status")
        .live_region(LiveRegion::Polite)
        .w_full()
        .px(16.0)
        .py(8.0)
        .gap(10.0)
        .items_center()
        .fill(control_surface_fill(look))
        .border(1.0, kit.c.border_muted)
        .child(look.icon_el(provider_icon(provider), 15.0, kit.c.icon_muted))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(provider.heading())
                        .font(scaled_font(look, kit.ty.small_medium))
                        .color(kit.c.text_base)
                        .truncate(),
                )
                .child(
                    text(provider.detail())
                        .font(scaled_font(look, kit.ty.small))
                        .color(kit.c.text_weak)
                        .truncate(),
                ),
        )
        .child(open_settings_button(look, mode, false))
}

struct EmptyStateCopy {
    icon: IconName,
    heading: String,
    detail: Option<String>,
    opens_settings: bool,
}

impl EmptyStateCopy {
    fn from_notice(icon: IconName, copy: NoticeCopy) -> Self {
        Self {
            icon,
            heading: copy.heading.to_owned(),
            detail: Some(copy.detail.to_owned()),
            opens_settings: copy.opens_settings,
        }
    }

    fn windows_disabled() -> Self {
        Self::from_notice(IconName::AppWindow, windows_disabled_copy())
    }

    fn scoped_miss(scope: &str, detail: String) -> Self {
        Self {
            icon: IconName::Search,
            heading: format!("No matches in {scope}"),
            detail: Some(detail),
            opens_settings: false,
        }
    }
}

fn empty_state_shell(key: &'static str, copy: EmptyStateCopy, look: &KylverLook) -> El {
    let kit = &look.kit;
    let mut empty = col()
        .key(key)
        .w_full()
        .grow(1.0)
        .px(24.0)
        .center()
        .gap(6.0)
        .child(look.icon_el(copy.icon, 22.0, kit.c.icon_muted))
        .child(
            text(copy.heading)
                .role("status")
                .live_region(LiveRegion::Polite)
                .font(scaled_font(look, kit.ty.ui))
                .color(kit.c.text_base),
        );
    if let Some(detail) = copy.detail {
        empty = empty.child(
            text(detail)
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak),
        );
    }
    empty
}

pub(super) fn browse_empty_state(
    state: &StartMenuState,
    route: &str,
    look: &KylverLook,
    mode: RenderMode,
) -> El {
    let copy = browse_empty_copy(state, route);
    let opens_settings = copy.opens_settings;
    let mut empty = empty_state_shell("startmenu-browse-empty", copy, look);
    if opens_settings {
        empty = empty.child(row().pt(6.0).child(open_settings_button(look, mode, true)));
    }
    empty
}

fn browse_empty_copy(state: &StartMenuState, route: &str) -> EmptyStateCopy {
    match route {
        "recent" => {
            let status = state.effective_recent_status();
            let icon = if status == RecentFilesStatus::Unavailable {
                IconName::Warning
            } else {
                IconName::Clock
            };
            EmptyStateCopy::from_notice(icon, recent_notice_copy(status))
        }
        "windows" if !state.config.show_open_windows => EmptyStateCopy::windows_disabled(),
        "windows" => EmptyStateCopy {
            icon: IconName::AppWindow,
            heading: "No open windows".to_owned(),
            detail: None,
            opens_settings: false,
        },
        _ => EmptyStateCopy {
            icon: IconName::Search,
            heading: "No items in this view".to_owned(),
            detail: None,
            opens_settings: false,
        },
    }
}

fn scoped_empty_copy(state: &StartMenuState, route: &str, scope: &str) -> EmptyStateCopy {
    match route {
        "recent" => {
            let status = state.effective_recent_status();
            let icon = if status == RecentFilesStatus::Unavailable {
                IconName::Warning
            } else {
                IconName::Search
            };
            EmptyStateCopy::from_notice(icon, recent_scoped_empty_copy(status))
        }
        "windows" if !state.config.show_open_windows => EmptyStateCopy::windows_disabled(),
        "windows" => EmptyStateCopy::scoped_miss(scope, "Only open windows were searched.".into()),
        "apps" => EmptyStateCopy::scoped_miss(scope, "Only installed apps were searched.".into()),
        _ => EmptyStateCopy::scoped_miss(scope, format!("Only items in {scope} were searched.")),
    }
}

fn prefix_empty_copy_for_state(state: &StartMenuState) -> Option<EmptyStateCopy> {
    let scope = state.prefix_search_scope()?;
    let notice = state.prefix_empty_notice()?;
    let icon = match scope {
        PrefixScope::Windows => IconName::AppWindow,
        PrefixScope::Files
            if state.launcher.file_index.is_empty()
                && state.effective_recent_status() == RecentFilesStatus::Unavailable =>
        {
            IconName::Warning
        }
        PrefixScope::Files => IconName::Search,
    };
    Some(EmptyStateCopy::from_notice(icon, notice))
}

fn empty_state_actions(
    show_search_everywhere: bool,
    opens_settings: bool,
    look: &KylverLook,
    mode: RenderMode,
) -> Option<El> {
    if !show_search_everywhere && !opens_settings {
        return None;
    }
    let mut actions = row().pt(6.0).gap(8.0).items_center();
    if show_search_everywhere {
        actions = actions.child(search_everywhere_button(look, mode, "↵", true));
    }
    if opens_settings {
        actions = actions.child(open_settings_button(look, mode, !show_search_everywhere));
    }
    Some(actions)
}

fn command_empty_copy() -> EmptyStateCopy {
    EmptyStateCopy {
        icon: IconName::Terminal,
        heading: "Type a program and arguments · No shell (no automatic pipes or redirection)"
            .to_owned(),
        detail: Some(
            "Enter runs directly · Shift+Enter runs in terminal · Tab inserts a $PATH or history completion".to_owned(),
        ),
        opens_settings: false,
    }
}

fn search_empty_copy(state: &StartMenuState, scope: Option<(&str, &str)>) -> EmptyStateCopy {
    if state.is_command_mode() {
        return command_empty_copy();
    }
    if let Some((route, scope_label)) = scope {
        return scoped_empty_copy(state, route, scope_label);
    }
    if let Some(prefix_copy) = prefix_empty_copy_for_state(state) {
        return prefix_copy;
    }
    EmptyStateCopy {
        icon: IconName::Search,
        heading: state.no_match_message(),
        detail: None,
        opens_settings: false,
    }
}

pub(super) fn search_empty_state(
    state: &StartMenuState,
    scope: Option<(&str, &str)>,
    look: &KylverLook,
    mode: RenderMode,
) -> El {
    let show_search_everywhere = scope.is_some() || state.prefix_query_body().is_some();
    let copy = search_empty_copy(state, scope);
    let opens_settings = copy.opens_settings;
    let mut empty = empty_state_shell("startmenu-search-empty", copy, look);
    if let Some(actions) = empty_state_actions(show_search_everywhere, opens_settings, look, mode) {
        empty = empty.child(actions);
    }
    empty
}
