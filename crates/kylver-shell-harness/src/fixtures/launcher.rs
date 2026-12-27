// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::CompositorSnapshot;
use kylver_services::launcher::{RecentFile, build_kylver_menu_tree};
use kylver_services::{
    AppBadge, DesktopApp, LauncherSnapshot, OpenWindowEntry, PinStore, bundled_preset_names,
};
use std::path::PathBuf;

pub(super) fn build_launcher_snapshot(comp: &CompositorSnapshot) -> LauncherSnapshot {
    let apps = launcher_apps();
    let menu_tree = build_kylver_menu_tree(&apps, bundled_preset_names());

    let open_windows: Vec<OpenWindowEntry> = comp
        .windows
        .iter()
        .map(|w| OpenWindowEntry {
            window_id: w.id,
            app_id: w.app_id.clone(),
            title: w.title.clone(),
            workspace_id: w.workspace_id,
            focused: w.focused,
            floating: w.floating,
            fullscreen: w.fullscreen,
        })
        .collect();

    let recent_files = recent_files();
    let mut pins = PinStore::default();
    for app in apps.iter().take(6) {
        let _ = pins.pin(&app.id);
    }

    LauncherSnapshot {
        apps,
        open_windows,
        recent_files,
        pins,
        menu_tree,
        ..LauncherSnapshot::default()
    }
}

fn recent_files() -> Vec<RecentFile> {
    vec![
        RecentFile {
            path: PathBuf::from(
                "/home/kylver/dev/kylver-de/crates/kylver-shell-ui/src/bar/status_bar.rs",
            ),
            name: "status_bar.rs".to_owned(),
            parent_display: "~/dev/kylver-de/crates/kylver-shell-ui/src/bar".to_owned(),
            is_dir: false,
            modified_unix: 1_796_899_100,
            relative_time: "4 min ago".to_owned(),
        },
        RecentFile {
            path: PathBuf::from("/home/kylver/notes/architecture-plan.md"),
            name: "architecture-plan.md".to_owned(),
            parent_display: "~/notes".to_owned(),
            is_dir: false,
            modified_unix: 1_796_898_200,
            relative_time: "19 min ago".to_owned(),
        },
        RecentFile {
            path: PathBuf::from("/home/kylver/.config/kylver/config.toml"),
            name: "config.toml".to_owned(),
            parent_display: "~/.config/kylver".to_owned(),
            is_dir: false,
            modified_unix: 1_796_895_600,
            relative_time: "1 hr ago".to_owned(),
        },
    ]
}

struct AppSpec {
    id: &'static str,
    name: &'static str,
    comment: &'static str,
    exec: &'static str,
    badge: AppBadge,
}

fn launcher_apps() -> Vec<DesktopApp> {
    vec![
        AppSpec {
            id: "foot",
            name: "Foot Terminal",
            comment: "Fast Wayland terminal",
            exec: "foot",
            badge: AppBadge::Tui,
        },
        AppSpec {
            id: "firefox",
            name: "Firefox",
            comment: "Web Browser",
            exec: "firefox",
            badge: AppBadge::None,
        },
        AppSpec {
            id: "nvim",
            name: "Neovim",
            comment: "Hyperextensible Vim-based text editor",
            exec: "nvim",
            badge: AppBadge::Tui,
        },
        AppSpec {
            id: "spotify",
            name: "Spotify",
            comment: "Music streaming",
            exec: "spotify",
            badge: AppBadge::None,
        },
        AppSpec {
            id: "files",
            name: "Files",
            comment: "Browse local files",
            exec: "nautilus",
            badge: AppBadge::None,
        },
        AppSpec {
            id: "settings",
            name: "Kylver Settings",
            comment: "Desktop appearance and inputs",
            exec: "kylverctl",
            badge: AppBadge::None,
        },
        AppSpec {
            id: "btop",
            name: "Btop Monitor",
            comment: "Interactive system resource monitor",
            exec: "btop",
            badge: AppBadge::Tui,
        },
        AppSpec {
            id: "docs",
            name: "Kylver Docs",
            comment: "Desktop architecture and Luau extension guide",
            exec: "xdg-open https://kylver.dev/docs",
            badge: AppBadge::WebApp,
        },
    ]
    .into_iter()
    .map(fixture_app)
    .collect()
}

fn fixture_app(spec: AppSpec) -> DesktopApp {
    let AppSpec {
        id,
        name,
        comment,
        exec,
        badge,
    } = spec;
    let terminal = matches!(badge, AppBadge::Tui);
    DesktopApp {
        id: format!("apps.{id}"),
        desktop_id: id.to_owned(),
        name: name.to_owned(),
        generic_name: comment.to_owned(),
        comment: comment.to_owned(),
        exec: exec.to_owned(),
        raw_exec: exec.to_owned(),
        icon_name: id.to_owned(),
        icon_path: None,
        keywords: vec![id.to_owned(), name.to_ascii_lowercase()],
        categories: vec!["Utility".to_owned()],
        terminal,
        prefers_non_default_gpu: false,
        startup_wm_class: None,
        badge,
        desktop_file: PathBuf::from(format!("/usr/share/applications/{id}.desktop")),
    }
}
