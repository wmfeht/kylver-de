// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_luau::{SearchActionOutput, SearchMenuItemInput, SearchResultRowOutput};

use crate::launcher::LauncherSnapshot;
use crate::launcher::model::{
    AppBadge, BuiltInMenuRoute, DisplayRow, LauncherActionKind, MenuItem, MenuKind,
    PowerActionKind, RowSection,
};

pub(super) fn convert_menu_item(
    snapshot: &LauncherSnapshot,
    entry: &MenuItem,
) -> SearchMenuItemInput {
    let target = entry.open_target().to_owned();
    let child_count = if entry.is_container() {
        snapshot.menu_tree.child_count(&target)
    } else {
        0
    };
    SearchMenuItemInput {
        id: entry.id.clone(),
        parent: entry.parent.clone(),
        kind: menu_kind_str(entry.kind).to_owned(),
        badge: badge_str(entry.badge).to_owned(),
        icon: entry.icon.clone(),
        app_icon: entry.app_icon.clone(),
        icon_path: entry
            .icon_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        app_id: entry.app_id.clone(),
        label: entry.label.clone(),
        original_label: entry.original_label.clone(),
        icon_override: entry.icon_override.clone(),
        color_override: entry.color_override.clone(),
        title: entry.title.clone(),
        target,
        path: snapshot.menu_tree.path_for(&entry.id),
        parent_path: snapshot.menu_tree.parent_path_for(&entry.id),
        description: entry.description.clone(),
        child_count,
        aliases: entry.aliases.clone(),
        search_terms: entry.search_terms.clone(),
        order: entry.order,
        pinned: snapshot.pins.is_pinned(&entry.id),
        action: convert_action_to_output(&entry.action_kind),
    }
}

const fn menu_kind_str(kind: MenuKind) -> &'static str {
    match kind {
        MenuKind::Menu => "menu",
        MenuKind::Action => "action",
        MenuKind::Link => "link",
        MenuKind::App => "app",
        MenuKind::Window => "window",
        MenuKind::RecentFile => "recent-file",
        MenuKind::Calculator => "calculator",
        MenuKind::Command => "command",
    }
}

const fn badge_str(badge: AppBadge) -> &'static str {
    match badge {
        AppBadge::None => "none",
        AppBadge::Tui => "tui",
        AppBadge::WebApp => "web-app",
    }
}

fn convert_action_to_output(action: &LauncherActionKind) -> SearchActionOutput {
    match action {
        LauncherActionKind::LaunchApp {
            app_id,
            exec,
            terminal,
        } => SearchActionOutput::LaunchApp {
            app_id: app_id.clone(),
            exec: exec.clone(),
            terminal: *terminal,
        },
        LauncherActionKind::FocusWindow { window_id } => SearchActionOutput::FocusWindow {
            window_id: *window_id,
        },
        LauncherActionKind::OpenFile { path } => SearchActionOutput::OpenFile {
            path: path.to_string_lossy().into_owned(),
        },
        LauncherActionKind::SwitchTheme { preset } => SearchActionOutput::SwitchTheme {
            preset: preset.clone(),
        },
        LauncherActionKind::OpenModal { modal_id } => SearchActionOutput::OpenModal {
            modal_id: modal_id.clone(),
        },
        LauncherActionKind::OpenSettings { page } => {
            SearchActionOutput::OpenSettings { page: page.clone() }
        }
        LauncherActionKind::PowerAction { action } => SearchActionOutput::PowerAction {
            action: action.as_str().to_owned(),
        },
        LauncherActionKind::Submenu { target } => SearchActionOutput::Submenu {
            target: target.clone(),
        },
        LauncherActionKind::BuiltInRoute { route } => SearchActionOutput::BuiltInRoute {
            route: route.as_str().to_owned(),
        },
        LauncherActionKind::CopyText { value, feedback } => SearchActionOutput::CopyText {
            value: value.clone(),
            feedback: feedback.clone(),
        },
        LauncherActionKind::RunCommand { command, terminal } => SearchActionOutput::RunCommand {
            command: command.clone(),
            terminal: *terminal,
        },
        LauncherActionKind::None => SearchActionOutput::None,
    }
}

pub(super) fn convert_row(provider_id: &str, row: SearchResultRowOutput) -> DisplayRow {
    DisplayRow {
        provider_id: provider_id.to_owned(),
        item_id: row.id,
        kind: parse_menu_kind(row.kind.as_deref()),
        badge: parse_badge(row.badge.as_deref()),
        icon: row.icon.unwrap_or_else(|| "search".to_owned()),
        app_icon: row.app_icon.unwrap_or_default(),
        icon_path: row.icon_path.map(PathBuf::from),
        app_id: row.app_id.unwrap_or_default(),
        label: row.label.clone(),
        original_label: row.original_label.unwrap_or(row.label),
        icon_override: row.icon_override,
        color_override: row.color_override,
        target: row.target.unwrap_or_default(),
        detail: row.detail.unwrap_or_default(),
        path: row.path.unwrap_or_default(),
        child_count: row.child_count.unwrap_or(0),
        action_kind: convert_action_from_output(row.action),
        pinned: row.pinned.unwrap_or(false),
        score: row.score,
        section: parse_section(row.section.as_deref()),
        match_ranges: row
            .match_ranges
            .into_iter()
            .map(|s| (s.start, s.end))
            .collect(),
        detail_match_ranges: row
            .detail_match_ranges
            .into_iter()
            .map(|s| (s.start, s.end))
            .collect(),
        last_launched: row.last_launched,
    }
}

fn parse_menu_kind(raw: Option<&str>) -> MenuKind {
    match raw {
        Some("menu") => MenuKind::Menu,
        Some("link") => MenuKind::Link,
        Some("app") => MenuKind::App,
        Some("window") => MenuKind::Window,
        Some("recent-file") => MenuKind::RecentFile,
        Some("calculator") => MenuKind::Calculator,
        Some("command") => MenuKind::Command,
        _ => MenuKind::Action,
    }
}

fn parse_badge(raw: Option<&str>) -> AppBadge {
    match raw {
        Some("tui") => AppBadge::Tui,
        Some("web-app") => AppBadge::WebApp,
        _ => AppBadge::None,
    }
}

fn parse_section(raw: Option<&str>) -> RowSection {
    match raw {
        Some("pinned") => RowSection::Pinned,
        Some("main") => RowSection::Main,
        Some("windows") => RowSection::Windows,
        Some("apps") => RowSection::Apps,
        Some("recent") => RowSection::Recent,
        Some("drilldown") => RowSection::Drilldown,
        Some("calculator") => RowSection::Calculator,
        Some("command") => RowSection::Command,
        _ => RowSection::Extension,
    }
}

fn convert_action_from_output(action: SearchActionOutput) -> LauncherActionKind {
    match action {
        SearchActionOutput::LaunchApp {
            app_id,
            exec,
            terminal,
        } => LauncherActionKind::LaunchApp {
            app_id,
            exec,
            terminal,
        },
        SearchActionOutput::FocusWindow { window_id } => {
            LauncherActionKind::FocusWindow { window_id }
        }
        SearchActionOutput::OpenFile { path } => LauncherActionKind::OpenFile {
            path: PathBuf::from(path),
        },
        SearchActionOutput::SwitchTheme { preset } => LauncherActionKind::SwitchTheme { preset },
        SearchActionOutput::OpenModal { modal_id } => LauncherActionKind::OpenModal { modal_id },
        SearchActionOutput::OpenSettings { page } => LauncherActionKind::OpenSettings { page },
        SearchActionOutput::PowerAction { action } => match action.as_str() {
            "lock" => LauncherActionKind::PowerAction {
                action: PowerActionKind::Lock,
            },
            "suspend" => LauncherActionKind::PowerAction {
                action: PowerActionKind::Suspend,
            },
            "logout" => LauncherActionKind::PowerAction {
                action: PowerActionKind::Logout,
            },
            "reboot" => LauncherActionKind::PowerAction {
                action: PowerActionKind::Reboot,
            },
            "shutdown" => LauncherActionKind::PowerAction {
                action: PowerActionKind::Shutdown,
            },
            _ => LauncherActionKind::None,
        },
        SearchActionOutput::Submenu { target } => LauncherActionKind::Submenu { target },
        SearchActionOutput::BuiltInRoute { route } => match route.as_str() {
            "apps" => LauncherActionKind::BuiltInRoute {
                route: BuiltInMenuRoute::Apps,
            },
            "windows" => LauncherActionKind::BuiltInRoute {
                route: BuiltInMenuRoute::Windows,
            },
            "recent" => LauncherActionKind::BuiltInRoute {
                route: BuiltInMenuRoute::Recent,
            },
            "themes" => LauncherActionKind::BuiltInRoute {
                route: BuiltInMenuRoute::Themes,
            },
            "power" => LauncherActionKind::BuiltInRoute {
                route: BuiltInMenuRoute::Power,
            },
            _ => LauncherActionKind::BuiltInRoute {
                route: BuiltInMenuRoute::Root,
            },
        },
        SearchActionOutput::CopyText { value, feedback } => {
            LauncherActionKind::CopyText { value, feedback }
        }
        SearchActionOutput::RunCommand { command, terminal } => {
            LauncherActionKind::RunCommand { command, terminal }
        }
        SearchActionOutput::None => LauncherActionKind::None,
    }
}
