// SPDX-License-Identifier: MIT

use kylver_services::LauncherConfig;
use kylver_services::launcher::{RecentFilesStatus, evaluate_query, parse_command_runner_query};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisabledProvider {
    Calculator,
    CommandRunner,
}

impl DisabledProvider {
    pub(crate) const fn heading(self) -> &'static str {
        match self {
            Self::Calculator => "Inline Calculator is disabled",
            Self::CommandRunner => "Run a program is disabled",
        }
    }

    pub(crate) const fn detail(self) -> &'static str {
        match self {
            Self::Calculator => {
                "Enable Inline Calculator in Launcher Settings to evaluate math expressions."
            }
            Self::CommandRunner => {
                "Enable Run a program (> prefix) in Launcher Settings to directly launch a program with arguments and show $PATH completions."
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrefixScope {
    Windows,
    Files,
}

impl PrefixScope {
    pub(crate) const fn prefix(self) -> char {
        match self {
            Self::Windows => '@',
            Self::Files => '/',
        }
    }
}

pub(crate) fn prefix_scope_for_query(query: &str, config: &LauncherConfig) -> Option<PrefixScope> {
    let trimmed = query.trim();
    if trimmed.starts_with('/') {
        return Some(PrefixScope::Files);
    }
    if config.show_open_windows && trimmed.starts_with('@') {
        return Some(PrefixScope::Windows);
    }
    None
}

pub(crate) fn prefix_empty_copy(
    scope: PrefixScope,
    has_file_index: bool,
    recent_status: RecentFilesStatus,
) -> NoticeCopy {
    match scope {
        PrefixScope::Windows => NoticeCopy {
            heading: "No matches in Open Windows",
            detail: "Only open windows were searched for @ queries.",
            opens_settings: false,
        },
        PrefixScope::Files if has_file_index => NoticeCopy {
            heading: "No matches in Files",
            detail: if recent_status == RecentFilesStatus::Loaded {
                "Only indexed and recent files were searched for / queries."
            } else {
                "Only indexed files were searched for / queries."
            },
            opens_settings: false,
        },
        PrefixScope::Files => match recent_status {
            RecentFilesStatus::Disabled | RecentFilesStatus::Unavailable => {
                recent_notice_copy(recent_status)
            }
            RecentFilesStatus::Empty => NoticeCopy {
                heading: "No matches in Recent Files",
                detail: "No recently used local files are indexed yet. Only recent history was searched for / queries, not all files on disk.",
                opens_settings: false,
            },
            RecentFilesStatus::Loaded => NoticeCopy {
                heading: "No matches in Recent Files",
                detail: "Only recently used local files were searched for / queries.",
                opens_settings: false,
            },
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NoticeCopy {
    pub(crate) heading: &'static str,
    pub(crate) detail: &'static str,
    pub(crate) opens_settings: bool,
}

pub(crate) const fn recent_notice_copy(status: RecentFilesStatus) -> NoticeCopy {
    match status {
        RecentFilesStatus::Disabled => NoticeCopy {
            heading: "Recent Files indexing is off",
            detail: "Max recent files is set to 0 in Launcher Settings. This tracks recently used local files, not all files on disk.",
            opens_settings: true,
        },
        RecentFilesStatus::Unavailable => NoticeCopy {
            heading: "Recent Files history is unavailable",
            detail: "Could not read recently-used.xbel. Check file permissions or refresh providers in Launcher Settings.",
            opens_settings: true,
        },
        RecentFilesStatus::Empty | RecentFilesStatus::Loaded => NoticeCopy {
            heading: "No recent files yet",
            detail: "Recently used local files and folders appear here after you open them. To browse all files, use the Files app.",
            opens_settings: false,
        },
    }
}

pub(crate) const fn recent_folder_description(status: RecentFilesStatus) -> &'static str {
    match status {
        RecentFilesStatus::Disabled => "Recent Files indexing is off (max recent files is 0)",
        RecentFilesStatus::Unavailable => "Recent Files history could not be read",
        RecentFilesStatus::Empty => "No recently used local files yet",
        RecentFilesStatus::Loaded => "Recently used local files and folders",
    }
}

pub(crate) const fn recent_scoped_empty_copy(status: RecentFilesStatus) -> NoticeCopy {
    match status {
        RecentFilesStatus::Disabled | RecentFilesStatus::Unavailable => recent_notice_copy(status),
        RecentFilesStatus::Empty => NoticeCopy {
            heading: "No matches in Recent Files",
            detail: "No recently used local files are indexed yet. This searches recent history only, not all files on disk.",
            opens_settings: false,
        },
        RecentFilesStatus::Loaded => NoticeCopy {
            heading: "No matches in Recent Files",
            detail: "Only recently used local files were searched.",
            opens_settings: false,
        },
    }
}

pub(crate) const fn windows_disabled_copy() -> NoticeCopy {
    NoticeCopy {
        heading: "Open windows are disabled",
        detail: "Turn on Show open windows in Launcher Settings to list and search compositor windows.",
        opens_settings: true,
    }
}

pub(crate) fn disabled_provider_for_query(
    query: &str,
    config: &LauncherConfig,
) -> Option<DisabledProvider> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !config.enable_command_runner && parse_command_runner_query(trimmed).is_some() {
        return Some(DisabledProvider::CommandRunner);
    }
    if !config.enable_calculator && is_explicit_calculation(trimmed) {
        return Some(DisabledProvider::Calculator);
    }
    None
}

fn is_explicit_calculation(trimmed: &str) -> bool {
    trimmed.starts_with('=') || evaluate_query(trimmed).is_some()
}

pub(crate) fn scoped_source_notice(
    route: &str,
    config: &LauncherConfig,
    recent_status: RecentFilesStatus,
) -> Option<NoticeCopy> {
    match route {
        "recent"
            if matches!(
                recent_status,
                RecentFilesStatus::Disabled | RecentFilesStatus::Unavailable
            ) =>
        {
            Some(recent_notice_copy(recent_status))
        }
        "windows" if !config.show_open_windows => Some(windows_disabled_copy()),
        _ => None,
    }
}

fn scoped_placeholder(
    config: &LauncherConfig,
    scope: &str,
    recent_status: RecentFilesStatus,
) -> &'static str {
    if let Some(notice) = scoped_source_notice(scope, config, recent_status) {
        return notice.heading;
    }
    match scope {
        "recent" => "Search recent files...",
        "windows" => "Search open windows...",
        "apps" => "Search apps...",
        _ => "Search...",
    }
}

pub(crate) fn search_placeholder(
    config: &LauncherConfig,
    scope: Option<&str>,
    recent_status: RecentFilesStatus,
) -> String {
    if let Some(route) = scope {
        return scoped_placeholder(config, route, recent_status).to_owned();
    }
    let mut parts = vec!["apps"];
    if config.show_open_windows {
        parts.push("windows");
    }
    if config.max_recent > 0 {
        parts.push("recent files");
    }
    if config.enable_calculator {
        parts.push("math");
    }
    if config.enable_command_runner {
        parts.push("> program");
    }
    if parts.len() == 1 {
        return "Search apps or actions...".to_owned();
    }
    format!("Search {}...", join_or(&parts))
}

pub(crate) fn no_match_message(config: &LauncherConfig) -> String {
    let mut parts = vec!["apps"];
    if config.show_open_windows {
        parts.push("open windows");
    }
    if config.max_recent > 0 {
        parts.push("recent files");
    }
    parts.push("actions");
    format!("No matching {}", join_or(&parts))
}

fn join_or(parts: &[&str]) -> String {
    match parts {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [first, second] => format!("{first} or {second}"),
        [init @ .., last] => format!("{}, or {last}", init.join(", ")),
    }
}
