use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use kylver_kit::look::KylverLook;
use kylver_services::launcher::{
    AppBadge, DesktopApp, LauncherSnapshot, OpenWindowEntry, PinStore, RecentFile,
    build_kylver_menu_tree,
};
use kylver_services::{
    BarPosition, ClockSnapshot, LauncherConfig, LauncherLayout, PinnedLayout, ServiceSlice,
    ShellSnapshot, SliceRevisions, ThemeSnapshot,
};
use kylver_shell_core::{ShellAction, ShellDispatcher, SurfaceContext};
use kylver_shell_ui::start_menu::{
    ContextMenuOrigin, HomeFocus, PAGE_STEP, RECENT_FOLDER_ID, START_MENU_ID, StartMenuState,
    TreeRowKind, ViewMode,
};
use rune::{Key, KeyEvent, Mods, PointerPress};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use crate::local_box::LocalBox;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum StartMenuAction {
    Show,
    Hide,
    Dismiss,
    OpenRoute(String),
    ReturnHome,
    NavigateBack,
    JumpToBreadcrumb(usize),
    EnterMenuFolder {
        target: String,
        origin_id: String,
    },
    LeaveMenuFolder,
    SetQuery(String),
    AppendQuery(String),
    PopQueryChar,
    ClearQuery,
    DeleteQueryWord,
    StepSelection(isize),
    ActivateSelected,
    ActivateTreeRow(usize),
    ActivatePinnedTile(usize),
    ActivateBrowseIndex(usize),
    ActivateSearchIndex(usize),
    ToggleFocusTab,
    RightNav,
    LeftNav,
    OpenContextMenuTree(usize),
    OpenContextMenuPin(usize),
    CloseContextMenu,
    PinItem(String),
    UnpinItem(String),
    HoverTreeRow(usize),
    HoverPinnedTile(usize),
    HoverBrowseRow(usize),
    HoverSearchRow(usize),
    SwitchLayout(bool),
    SwitchPinnedLayout(bool),
    ToggleShowOpenWindows,
    SetMaxRecent(usize),
    ApplySnapshot {
        drop_apps: bool,
        drop_windows: bool,
        drop_recent: bool,
        clear_pins: bool,
        drop_appearance_submenu: bool,
        light_theme: bool,
        top_bar: bool,
    },
    Command {
        action: String,
        arg: Option<String>,
    },
}

pub struct StartMenuApp {
    pub state: StartMenuState,
    pub dispatcher: ShellDispatcher,
    pub action_rx: mpsc::Receiver<ShellAction>,
    pub snap_rev: u64,
    pub pointer_seq: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct StartMenuSnap {
    pub visible: bool,
    pub mode: String,
    pub active_menu: String,
    pub menu_folder: String,
    pub query: String,
    pub tree_len: usize,
    pub tree_selected: usize,
    pub pinned_len: usize,
    pub pinned_selected: usize,
    pub browse_len: usize,
    pub browse_selected: usize,
    pub search_len: usize,
    pub search_selected: usize,
    pub has_context_menu: bool,
}

fn sample_app(id: &str, name: &str, exec: &str, badge: AppBadge) -> DesktopApp {
    DesktopApp {
        id: format!("apps.{id}"),
        desktop_id: id.to_owned(),
        name: name.to_owned(),
        generic_name: format!("{name} App"),
        comment: format!("Launch {name}"),
        exec: exec.to_owned(),
        raw_exec: exec.to_owned(),
        icon_name: id.to_owned(),
        icon_path: None,
        keywords: vec![id.to_owned(), "tool".to_owned()],
        categories: vec!["Utility".to_owned()],
        terminal: matches!(badge, AppBadge::Tui),
        startup_wm_class: None,
        badge,
        desktop_file: PathBuf::from(format!("/usr/share/applications/{id}.desktop")),
    }
}

fn build_launcher(
    drop_apps: bool,
    drop_windows: bool,
    drop_recent: bool,
    clear_pins: bool,
    drop_appearance_submenu: bool,
) -> LauncherSnapshot {
    let apps = if drop_apps {
        Vec::new()
    } else {
        vec![
            sample_app("foot", "Foot Terminal", "foot", AppBadge::None),
            sample_app("firefox", "Firefox Browser", "firefox", AppBadge::None),
            sample_app("btop", "Btop Monitor", "btop", AppBadge::Tui),
            sample_app("code", "VS Code", "code", AppBadge::None),
            sample_app("notes", "Kylver Notes", "kylver-notes", AppBadge::WebApp),
        ]
    };

    let mut menu_tree = build_kylver_menu_tree(&apps, kylver_services::bundled_preset_names());
    if drop_appearance_submenu {
        menu_tree.items.remove("appearance.themes");
        menu_tree.order.retain(|id| id != "appearance.themes");
        menu_tree.items.remove("appearance");
        menu_tree.order.retain(|id| id != "appearance");
    }

    let pins = if clear_pins {
        PinStore::default()
    } else {
        let mut store = PinStore::from_ids([
            "apps.foot".to_owned(),
            "apps.firefox".to_owned(),
            "apps.btop".to_owned(),
            "apps.code".to_owned(),
        ]);
        let _ = store.pin("appearance");
        store
    };

    let open_windows = if drop_windows {
        Vec::new()
    } else {
        vec![
            OpenWindowEntry {
                window_id: 10,
                app_id: "firefox".to_owned(),
                title: "Rust Docs".to_owned(),
                workspace_id: 1,
                focused: false,
                floating: false,
                fullscreen: false,
            },
            OpenWindowEntry {
                window_id: 20,
                app_id: "foot".to_owned(),
                title: "Cargo Shell".to_owned(),
                workspace_id: 2,
                focused: true,
                floating: false,
                fullscreen: false,
            },
        ]
    };

    LauncherSnapshot {
        apps,
        open_windows,
        recent_files: sample_recent_files(drop_recent),
        pins,
        menu_tree,
        ..LauncherSnapshot::offline()
    }
}

fn sample_recent_files(drop_recent: bool) -> Vec<RecentFile> {
    if drop_recent {
        Vec::new()
    } else {
        vec![
            RecentFile {
                path: PathBuf::from("/home/tester/notes/plan.md"),
                name: "plan.md".to_owned(),
                parent_display: "~/notes".to_owned(),
                is_dir: false,
                modified_unix: 1_700_000_000,
                relative_time: "2 min ago".to_owned(),
            },
            RecentFile {
                path: PathBuf::from("/home/tester/code/main.rs"),
                name: "main.rs".to_owned(),
                parent_display: "~/code".to_owned(),
                is_dir: false,
                modified_unix: 1_700_000_010,
                relative_time: "1 min ago".to_owned(),
            },
            RecentFile {
                path: PathBuf::from("/home/tester/docs/spec.txt"),
                name: "spec.txt".to_owned(),
                parent_display: "~/docs".to_owned(),
                is_dir: false,
                modified_unix: 1_700_000_020,
                relative_time: "just now".to_owned(),
            },
        ]
    }
}

fn blank_shell_snapshot() -> ShellSnapshot {
    ShellSnapshot {
        compositor: Default::default(),
        clock: ClockSnapshot {
            time_short: "12:00".to_owned(),
            time_seconds: "12:00:00".to_owned(),
            date_short: "Sat Dec 12".to_owned(),
            date_iso: "2026-12-12".to_owned(),
            unix_seconds: 1_797_000_000,
        },
        theme: ThemeSnapshot {
            tokens: kylver_tokens::SemanticTokens::dark_default(),
            revision: 1,
            active_preset: "kylver-dark".to_owned(),
        },
        decoration: Default::default(),
        config: Default::default(),
        launcher: Default::default(),
        tray: Default::default(),
        media: Default::default(),
        network: Default::default(),
        power: Default::default(),
        pipewire: Default::default(),
        idle: Default::default(),
        fcitx5: Default::default(),
        bluetooth: Default::default(),
        clipboard: Vec::new(),
        notifications: Default::default(),
        capture: Default::default(),
        brightness_by_connector: Default::default(),
        monitor: Default::default(),
        polkit: Default::default(),
        portal_picker: Default::default(),
        slices: SliceRevisions::initial(),
        revision: 1,
    }
}

pub struct StartMenuHost;

impl Host for StartMenuHost {
    type App = LocalBox<StartMenuApp>;
    type Action = StartMenuAction;
    type Reply = ();
    type Snap = StartMenuSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LocalBox<StartMenuApp>, Failure> {
        LocalBox::new(|| {
            let (tx, rx) = mpsc::channel();
            let dispatcher = ShellDispatcher::from_mpsc(tx);
            let launcher = build_launcher(false, false, false, false, false);
            let cfg = LauncherConfig {
                layout: LauncherLayout::StartMenu,
                pinned_layout: PinnedLayout::Tiles,
                max_recent: 8,
                show_open_windows: true,
                ..LauncherConfig::default()
            };
            let mut state = StartMenuState::new(KylverLook::default(), launcher, cfg);
            state.on_show();
            Ok(StartMenuApp {
                state,
                dispatcher,
                action_rx: rx,
                snap_rev: 1,
                pointer_seq: 1,
            })
        })
    }

    fn act(
        &self,
        app: &mut LocalBox<StartMenuApp>,
        action: StartMenuAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |app| {
            // Drain any stale queued actions from previous steps.
            let _ = app.state.take_actions();
            while app.action_rx.try_recv().is_ok() {}

            match action {
                StartMenuAction::Show => app.state.on_show(),
                StartMenuAction::Hide => app.state.on_hide(),
                StartMenuAction::Dismiss => app.state.dismiss(None),
                StartMenuAction::OpenRoute(r) => app.state.open_route(&r, None),
                StartMenuAction::ReturnHome => app.state.return_home(None),
                StartMenuAction::NavigateBack => {
                    let _ = app.state.navigate_back(None);
                }
                StartMenuAction::JumpToBreadcrumb(idx) => app.state.jump_to_breadcrumb(idx, None),
                StartMenuAction::EnterMenuFolder { target, origin_id } => {
                    app.state.enter_menu_folder(&target, &origin_id, None);
                }
                StartMenuAction::LeaveMenuFolder => {
                    let _ = app.state.leave_menu_folder(None);
                }
                StartMenuAction::SetQuery(q) => app.state.set_query(&q),
                StartMenuAction::AppendQuery(s) => app.state.append_query_text(&s),
                StartMenuAction::PopQueryChar => {
                    let _ = app.state.pop_query_char();
                }
                StartMenuAction::ClearQuery => app.state.clear_query(None),
                StartMenuAction::DeleteQueryWord => app.state.delete_query_word(None),
                StartMenuAction::StepSelection(delta) => app.state.step_selection(delta, None),
                StartMenuAction::ActivateSelected => app.state.activate_selected(None),
                StartMenuAction::ActivateTreeRow(idx) => app.state.activate_tree_row(idx, None),
                StartMenuAction::ActivatePinnedTile(idx) => {
                    app.state.activate_pinned_tile(idx, None)
                }
                StartMenuAction::ActivateBrowseIndex(idx) => {
                    app.state.activate_browse_index(idx, None)
                }
                StartMenuAction::ActivateSearchIndex(idx) => {
                    app.state.activate_search_index(idx, None)
                }
                StartMenuAction::ToggleFocusTab => {
                    // Emulate Tab key in Home without needing a Rune Tx.
                    if matches!(app.state.mode, ViewMode::Home) && !app.state.is_searching() {
                        app.state.home_focus = match app.state.home_focus {
                            HomeFocus::Menu if !app.state.pinned_tiles.is_empty() => {
                                HomeFocus::Pinned
                            }
                            HomeFocus::Menu | HomeFocus::Pinned => HomeFocus::Menu,
                        };
                    } else {
                        app.state.step_selection(1, None);
                    }
                }
                StartMenuAction::RightNav => {
                    // Drive handle_key via a fresh minimal Rune runtime? No — test directly through
                    // StartMenuState public methods matching Right arrow semantics:
                    if app.state.query.text.is_empty() {
                        match &app.state.mode {
                            ViewMode::Home => match app.state.home_focus {
                                HomeFocus::Menu => {
                                    if let Some(row) =
                                        app.state.tree_rows.get(app.state.tree_selected).cloned()
                                    {
                                        match row.row_kind {
                                            TreeRowKind::RecentFolder
                                                if !app.state.recent_expanded =>
                                            {
                                                app.state.activate_tree_row(
                                                    app.state.tree_selected,
                                                    None,
                                                );
                                            }
                                            TreeRowKind::Menu if row.is_folder => {
                                                app.state.activate_tree_row(
                                                    app.state.tree_selected,
                                                    None,
                                                );
                                            }
                                            _ => {
                                                if !app.state.pinned_tiles.is_empty() {
                                                    app.state.home_focus = HomeFocus::Pinned;
                                                }
                                            }
                                        }
                                    }
                                }
                                HomeFocus::Pinned => {
                                    if !app.state.pinned_tiles.is_empty()
                                        && app.state.pinned_selected + 1
                                            < app.state.pinned_tiles.len()
                                    {
                                        app.state.pinned_selected += 1;
                                    }
                                }
                            },
                            ViewMode::Browse { .. } => {
                                if let Some(row) =
                                    app.state.browse_rows.get(app.state.browse_selected)
                                    && matches!(
                                        row.kind,
                                        kylver_services::launcher::MenuKind::Menu
                                            | kylver_services::launcher::MenuKind::Link
                                    )
                                {
                                    app.state
                                        .activate_browse_index(app.state.browse_selected, None);
                                }
                            }
                        }
                    }
                }
                StartMenuAction::LeftNav => {
                    if app.state.query.text.is_empty() {
                        match &app.state.mode {
                            ViewMode::Home if app.state.home_focus == HomeFocus::Pinned => {
                                let cols = app.state.pinned_cols();
                                if app.state.pinned_selected.is_multiple_of(cols) {
                                    app.state.home_focus = HomeFocus::Menu;
                                } else {
                                    app.state.pinned_selected -= 1;
                                }
                            }
                            _ => {
                                let _ = app.state.navigate_back(None);
                            }
                        }
                    }
                }
                StartMenuAction::OpenContextMenuTree(idx) => {
                    if let Some(row) = app.state.tree_rows.get(idx).cloned() {
                        app.state.open_context_menu(
                            row.item_id,
                            row.label,
                            row.is_folder,
                            ContextMenuOrigin::MenuItem,
                            PointerPress { x: 120.0, y: 80.0 },
                        );
                    }
                }
                StartMenuAction::OpenContextMenuPin(idx) => {
                    if let Some(tile) = app.state.pinned_tiles.get(idx).cloned() {
                        app.state.open_context_menu(
                            tile.item_id,
                            tile.label,
                            false,
                            ContextMenuOrigin::PinnedTile { index: idx },
                            PointerPress { x: 420.0, y: 120.0 },
                        );
                    }
                }
                StartMenuAction::CloseContextMenu => app.state.close_context_menu(),
                StartMenuAction::PinItem(id) => {
                    let _ = app.state.pin_item(&id);
                }
                StartMenuAction::UnpinItem(id) => {
                    let _ = app.state.unpin_item(&id);
                }
                StartMenuAction::HoverTreeRow(idx) => {
                    app.pointer_seq += 1;
                    let p = PointerPress {
                        x: app.pointer_seq as f32,
                        y: 40.0,
                    };
                    let _ = app.state.hover_tree_row(idx, p);
                }
                StartMenuAction::HoverPinnedTile(idx) => {
                    app.pointer_seq += 1;
                    let p = PointerPress {
                        x: app.pointer_seq as f32,
                        y: 60.0,
                    };
                    let _ = app.state.hover_pinned_tile(idx, p);
                }
                StartMenuAction::HoverBrowseRow(idx) => {
                    app.pointer_seq += 1;
                    let p = PointerPress {
                        x: app.pointer_seq as f32,
                        y: 80.0,
                    };
                    let _ = app.state.hover_browse_row(idx, p);
                }
                StartMenuAction::HoverSearchRow(idx) => {
                    app.pointer_seq += 1;
                    let p = PointerPress {
                        x: app.pointer_seq as f32,
                        y: 100.0,
                    };
                    let _ = app.state.hover_search_row(idx, p);
                }
                StartMenuAction::SwitchLayout(omacast) => {
                    app.snap_rev += 1;
                    let mut snap = blank_shell_snapshot();
                    snap.launcher = app.state.launcher.clone();
                    snap.config.launcher = app.state.config.clone();
                    snap.config.launcher.layout = if omacast {
                        LauncherLayout::Omacast
                    } else {
                        LauncherLayout::StartMenu
                    };
                    let mut slices = SliceRevisions::default();
                    for _ in 0..app.snap_rev {
                        slices.bump(ServiceSlice::Config);
                    }
                    snap.slices = slices;
                    let ctx = SurfaceContext::new(
                        START_MENU_ID,
                        Arc::new(snap),
                        None,
                        (1920.0, 1080.0),
                        1.0,
                        app.state.visible,
                    );
                    let _ = app.state.apply_context(&ctx);
                }
                StartMenuAction::SwitchPinnedLayout(list) => {
                    app.snap_rev += 1;
                    let mut snap = blank_shell_snapshot();
                    snap.launcher = app.state.launcher.clone();
                    snap.config.launcher = app.state.config.clone();
                    snap.config.launcher.pinned_layout = if list {
                        PinnedLayout::List
                    } else {
                        PinnedLayout::Tiles
                    };
                    let mut slices = SliceRevisions::default();
                    for _ in 0..app.snap_rev {
                        slices.bump(ServiceSlice::Config);
                    }
                    snap.slices = slices;
                    let ctx = SurfaceContext::new(
                        START_MENU_ID,
                        Arc::new(snap),
                        None,
                        (1920.0, 1080.0),
                        1.0,
                        app.state.visible,
                    );
                    let _ = app.state.apply_context(&ctx);
                }
                StartMenuAction::ToggleShowOpenWindows => {
                    app.snap_rev += 1;
                    let mut snap = blank_shell_snapshot();
                    snap.launcher = app.state.launcher.clone();
                    snap.config.launcher = app.state.config.clone();
                    snap.config.launcher.show_open_windows =
                        !snap.config.launcher.show_open_windows;
                    let mut slices = SliceRevisions::default();
                    for _ in 0..app.snap_rev {
                        slices.bump(ServiceSlice::Config);
                    }
                    snap.slices = slices;
                    let ctx = SurfaceContext::new(
                        START_MENU_ID,
                        Arc::new(snap),
                        None,
                        (1920.0, 1080.0),
                        1.0,
                        app.state.visible,
                    );
                    let _ = app.state.apply_context(&ctx);
                }
                StartMenuAction::SetMaxRecent(max_recent) => {
                    app.snap_rev += 1;
                    let mut snap = blank_shell_snapshot();
                    snap.launcher = app.state.launcher.clone();
                    snap.config.launcher = app.state.config.clone();
                    snap.config.launcher.max_recent = max_recent;
                    let mut slices = SliceRevisions::default();
                    for _ in 0..app.snap_rev {
                        slices.bump(ServiceSlice::Config);
                    }
                    snap.slices = slices;
                    let ctx = SurfaceContext::new(
                        START_MENU_ID,
                        Arc::new(snap),
                        None,
                        (1920.0, 1080.0),
                        1.0,
                        app.state.visible,
                    );
                    let _ = app.state.apply_context(&ctx);
                }
                StartMenuAction::ApplySnapshot {
                    drop_apps,
                    drop_windows,
                    drop_recent,
                    clear_pins,
                    drop_appearance_submenu,
                    light_theme,
                    top_bar,
                } => {
                    app.snap_rev += 1;
                    let mut snap = blank_shell_snapshot();
                    snap.launcher = build_launcher(
                        drop_apps,
                        drop_windows,
                        drop_recent,
                        clear_pins,
                        drop_appearance_submenu,
                    );
                    snap.config.launcher = app.state.config.clone();
                    snap.config.bar.position = if top_bar {
                        BarPosition::Top
                    } else {
                        BarPosition::Bottom
                    };
                    snap.theme.tokens = if light_theme {
                        kylver_tokens::kylver_light()
                    } else {
                        kylver_tokens::SemanticTokens::dark_default()
                    };
                    let mut slices = SliceRevisions::default();
                    for _ in 0..app.snap_rev {
                        slices.bump(ServiceSlice::Launcher);
                        slices.bump(ServiceSlice::Config);
                        slices.bump(ServiceSlice::Theme);
                    }
                    snap.slices = slices;
                    let ctx = SurfaceContext::new(
                        START_MENU_ID,
                        Arc::new(snap),
                        None,
                        (1920.0, 1080.0),
                        1.0,
                        app.state.visible,
                    );
                    let _ = app.state.apply_context(&ctx);
                }
                StartMenuAction::Command { action, arg } => {
                    let args: Vec<String> = arg.into_iter().collect();
                    let _ = app.state.handle_command(&action, &args, &app.dispatcher);
                }
            }

            // Also touch key_event/status_json helpers to ensure no panics.
            let _ = app.state.status_json();
            let _ = app.state.header_title();
            let _ = app.state.menu_folder_title();
            let _ = KeyEvent {
                key: Key::Escape,
                mods: Mods::default(),
            };
        });
        Ok(())
    }

    fn observe(&self, app: &LocalBox<StartMenuApp>, _ctx: &HostCtx) -> Option<StartMenuSnap> {
        app.exec(|app| {
            let s = &app.state;
            let mode = match &s.mode {
                ViewMode::Home => "home".to_owned(),
                ViewMode::Browse { route, .. } => format!("browse:{route}"),
            };
            Some(StartMenuSnap {
                visible: s.visible,
                mode,
                active_menu: s.active_menu.clone(),
                menu_folder: s.menu_folder.clone(),
                query: s.query.text.clone(),
                tree_len: s.tree_rows.len(),
                tree_selected: s.tree_selected,
                pinned_len: s.pinned_tiles.len(),
                pinned_selected: s.pinned_selected,
                browse_len: s.browse_rows.len(),
                browse_selected: s.browse_selected,
                search_len: s.search_rows.len(),
                search_selected: s.search_selected,
                has_context_menu: s.context_menu.is_some(),
            })
        })
    }
}

pub struct StartMenuTest;

impl Test for StartMenuTest {
    type State = ();
    type Action = StartMenuAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "start-menu".to_owned(),
            description: Some(
                "StartMenuState view modes, focus, search, context menus, and live snapshot updates"
                    .to_owned(),
            ),
            max_steps: Some(30),
            bug: None,
            services: None,
            hosts: vec!["menu".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("menu", StartMenuHost)
    }

    fn state(&self) -> () {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<StartMenuAction>> {
        let (
            visible,
            has_appearance,
            has_themes,
            tree_len,
            recent_idx,
            pinned_len,
            browse_len,
            search_len,
        ) = w.app::<LocalBox<StartMenuApp>>("menu").exec(|app| {
            let s = &app.state;
            let recent_idx = s
                .tree_rows
                .iter()
                .position(|r| r.item_id == RECENT_FOLDER_ID);
            (
                s.visible,
                s.launcher.menu_tree.get("appearance").is_some(),
                s.launcher.menu_tree.get("appearance.themes").is_some(),
                s.tree_rows.len(),
                recent_idx,
                s.pinned_tiles.len(),
                s.browse_rows.len(),
                s.search_rows.len(),
            )
        });
        let mut out = vec![
            Choice::exact(StartMenuAction::Show),
            Choice::exact(StartMenuAction::Hide),
            Choice::exact(StartMenuAction::Dismiss),
            Choice::exact(StartMenuAction::OpenRoute("root".to_owned())),
            Choice::exact(StartMenuAction::OpenRoute("apps".to_owned())).weight(2),
            Choice::exact(StartMenuAction::OpenRoute("windows".to_owned())),
            Choice::exact(StartMenuAction::OpenRoute("recent".to_owned())),
            Choice::exact(StartMenuAction::OpenRoute("appearance".to_owned())).weight(2),
            Choice::exact(StartMenuAction::OpenRoute("appearance.themes".to_owned())).weight(2),
            Choice::exact(StartMenuAction::OpenRoute("session".to_owned())),
            Choice::exact(StartMenuAction::OpenRoute("nonexistent.route".to_owned())),
            Choice::exact(StartMenuAction::ReturnHome),
            Choice::exact(StartMenuAction::NavigateBack).weight(2),
            Choice::exact(StartMenuAction::JumpToBreadcrumb(0)),
            Choice::exact(StartMenuAction::JumpToBreadcrumb(1)),
            Choice::exact(StartMenuAction::JumpToBreadcrumb(99)),
            Choice::exact(StartMenuAction::LeaveMenuFolder).weight(2),
            Choice::exact(StartMenuAction::SetQuery("foot".to_owned())).weight(2),
            Choice::exact(StartMenuAction::SetQuery("   ".to_owned())),
            Choice::exact(StartMenuAction::SetQuery("zzzz-no-match".to_owned())),
            Choice::exact(StartMenuAction::AppendQuery(" a".to_owned())),
            Choice::exact(StartMenuAction::PopQueryChar),
            Choice::exact(StartMenuAction::ClearQuery),
            Choice::exact(StartMenuAction::DeleteQueryWord),
            Choice::exact(StartMenuAction::StepSelection(1)).weight(2),
            Choice::exact(StartMenuAction::StepSelection(-1)).weight(2),
            Choice::exact(StartMenuAction::StepSelection(PAGE_STEP)),
            Choice::exact(StartMenuAction::StepSelection(-PAGE_STEP)),
            Choice::exact(StartMenuAction::ActivateSelected).weight(2),
            Choice::exact(StartMenuAction::ToggleFocusTab).weight(2),
            Choice::exact(StartMenuAction::RightNav).weight(2),
            Choice::exact(StartMenuAction::LeftNav).weight(2),
            Choice::exact(StartMenuAction::CloseContextMenu),
            Choice::exact(StartMenuAction::PinItem("apps.notes".to_owned())),
            Choice::exact(StartMenuAction::PinItem("apps.foot".to_owned())),
            Choice::exact(StartMenuAction::UnpinItem("apps.foot".to_owned())).weight(2),
            Choice::exact(StartMenuAction::UnpinItem("apps.firefox".to_owned())),
            Choice::exact(StartMenuAction::SwitchLayout(true)),
            Choice::exact(StartMenuAction::SwitchLayout(false)),
            Choice::exact(StartMenuAction::SwitchPinnedLayout(true)),
            Choice::exact(StartMenuAction::SwitchPinnedLayout(false)),
            Choice::exact(StartMenuAction::ToggleShowOpenWindows),
            Choice::exact(StartMenuAction::SetMaxRecent(0)),
            Choice::exact(StartMenuAction::SetMaxRecent(2)),
            Choice::exact(StartMenuAction::SetMaxRecent(8)),
            Choice::exact(StartMenuAction::ApplySnapshot {
                drop_apps: true,
                drop_windows: true,
                drop_recent: true,
                clear_pins: true,
                drop_appearance_submenu: true,
                light_theme: true,
                top_bar: true,
            })
            .weight(2),
            Choice::exact(StartMenuAction::ApplySnapshot {
                drop_apps: false,
                drop_windows: false,
                drop_recent: false,
                clear_pins: false,
                drop_appearance_submenu: false,
                light_theme: false,
                top_bar: false,
            })
            .weight(2),
            Choice::exact(StartMenuAction::ApplySnapshot {
                drop_apps: false,
                drop_windows: true,
                drop_recent: false,
                clear_pins: true,
                drop_appearance_submenu: true,
                light_theme: false,
                top_bar: true,
            }),
            Choice::exact(StartMenuAction::Command {
                action: "toggle".to_owned(),
                arg: None,
            }),
            Choice::exact(StartMenuAction::Command {
                action: "toggle".to_owned(),
                arg: Some("apps".to_owned()),
            }),
            Choice::exact(StartMenuAction::Command {
                action: "toggle".to_owned(),
                arg: Some("themes".to_owned()),
            }),
            Choice::exact(StartMenuAction::Command {
                action: "pin".to_owned(),
                arg: Some("apps.code".to_owned()),
            }),
            Choice::exact(StartMenuAction::Command {
                action: "unpin".to_owned(),
                arg: Some("apps.code".to_owned()),
            }),
        ];

        if visible {
            if has_appearance {
                out.push(
                    Choice::exact(StartMenuAction::EnterMenuFolder {
                        target: "appearance".to_owned(),
                        origin_id: "appearance".to_owned(),
                    })
                    .weight(2),
                );
            }
            if has_themes {
                out.push(Choice::exact(StartMenuAction::EnterMenuFolder {
                    target: "appearance.themes".to_owned(),
                    origin_id: "appearance.themes".to_owned(),
                }));
            }
            for idx in 0..tree_len.min(6) {
                out.push(Choice::exact(StartMenuAction::ActivateTreeRow(idx)));
                out.push(Choice::exact(StartMenuAction::OpenContextMenuTree(idx)));
                out.push(Choice::exact(StartMenuAction::HoverTreeRow(idx)));
            }
            // Always include the RecentFolder row if present.
            if let Some(recent_idx) = recent_idx {
                out.push(Choice::exact(StartMenuAction::ActivateTreeRow(recent_idx)).weight(2));
            }

            for idx in 0..pinned_len.min(5) {
                out.push(Choice::exact(StartMenuAction::ActivatePinnedTile(idx)));
                out.push(Choice::exact(StartMenuAction::OpenContextMenuPin(idx)).weight(2));
                out.push(Choice::exact(StartMenuAction::HoverPinnedTile(idx)));
            }
            for idx in 0..browse_len.min(4) {
                out.push(Choice::exact(StartMenuAction::ActivateBrowseIndex(idx)));
                out.push(Choice::exact(StartMenuAction::HoverBrowseRow(idx)));
            }
            for idx in 0..search_len.min(4) {
                out.push(Choice::exact(StartMenuAction::ActivateSearchIndex(idx)));
                out.push(Choice::exact(StartMenuAction::HoverSearchRow(idx)));
            }
        }

        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: StartMenuAction) -> Result<(), Failure> {
        w.send("menu", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        w.app::<LocalBox<StartMenuApp>>("menu").exec(|app| {
            let s = &app.state;

            // 1. All selection indices strictly in bounds (or 0 when list is empty).
            if s.tree_rows.is_empty() {
                if s.tree_selected != 0 {
                    return Err(Failure::assert(
                        "tree-selected-empty-zero",
                        format!("tree_rows empty but tree_selected={}", s.tree_selected),
                    ));
                }
            } else if s.tree_selected >= s.tree_rows.len() {
                return Err(Failure::assert(
                    "tree-selected-in-bounds",
                    format!(
                        "tree_selected={} >= tree_rows.len()={}",
                        s.tree_selected,
                        s.tree_rows.len()
                    ),
                ));
            }

            if s.pinned_tiles.is_empty() {
                if s.pinned_selected != 0 {
                    return Err(Failure::assert(
                        "pinned-selected-empty-zero",
                        format!(
                            "pinned_tiles empty but pinned_selected={}",
                            s.pinned_selected
                        ),
                    ));
                }
                if s.home_focus == HomeFocus::Pinned {
                    return Err(Failure::assert(
                        "pinned-focus-nonempty",
                        "home_focus is Pinned when pinned_tiles is empty".to_owned(),
                    ));
                }
            } else if s.pinned_selected >= s.pinned_tiles.len() {
                return Err(Failure::assert(
                    "pinned-selected-in-bounds",
                    format!(
                        "pinned_selected={} >= pinned_tiles.len()={}",
                        s.pinned_selected,
                        s.pinned_tiles.len()
                    ),
                ));
            }

            if s.browse_rows.is_empty() {
                if s.browse_selected != 0 {
                    return Err(Failure::assert(
                        "browse-selected-empty-zero",
                        format!(
                            "browse_rows empty but browse_selected={}",
                            s.browse_selected
                        ),
                    ));
                }
            } else if s.browse_selected >= s.browse_rows.len() {
                return Err(Failure::assert(
                    "browse-selected-in-bounds",
                    format!(
                        "browse_selected={} >= browse_rows.len()={}",
                        s.browse_selected,
                        s.browse_rows.len()
                    ),
                ));
            }

            if s.search_rows.is_empty() {
                if s.search_selected != 0 {
                    return Err(Failure::assert(
                        "search-selected-empty-zero",
                        format!(
                            "search_rows empty but search_selected={}",
                            s.search_selected
                        ),
                    ));
                }
            } else if s.search_selected >= s.search_rows.len() {
                return Err(Failure::assert(
                    "search-selected-in-bounds",
                    format!(
                        "search_selected={} >= search_rows.len()={}",
                        s.search_selected,
                        s.search_rows.len()
                    ),
                ));
            }

            // 2. When not searching, search_rows must be empty.
            if !s.is_searching() && !s.search_rows.is_empty() {
                return Err(Failure::assert(
                    "search-rows-empty-when-not-searching",
                    format!(
                        "not searching (query={:?}) but search_rows.len()={}",
                        s.query.text,
                        s.search_rows.len()
                    ),
                ));
            }

            // 3. ViewMode::Browse consistency with active_menu and breadcrumbs.
            if let ViewMode::Browse {
                ref route,
                ref breadcrumbs,
            } = s.mode
            {
                if s.active_menu != *route {
                    return Err(Failure::assert(
                        "browse-active-menu-matches-route",
                        format!("active_menu={:?} != Browse.route={route:?}", s.active_menu),
                    ));
                }
                if !route.is_empty() && route != "root" && breadcrumbs.is_empty() {
                    return Err(Failure::assert(
                        "browse-breadcrumbs-nonempty",
                        format!("Browse route={route:?} has empty breadcrumbs"),
                    ));
                }
            }

            // 4. Context menu target validity (especially PinnedTile index after unpin/snapshot update).
            if let Some(ref cm) = s.context_menu
                && let ContextMenuOrigin::PinnedTile { index } = cm.origin
            {
                match s.pinned_tiles.get(index) {
                    None => {
                        return Err(Failure::assert(
                            "start-menu-context-menu-valid-pin-index",
                            format!(
                                "context menu references out-of-bounds PinnedTile {index} (len={})",
                                s.pinned_tiles.len()
                            ),
                        ));
                    }
                    Some(tile) if tile.item_id != cm.item_id => {
                        return Err(Failure::assert(
                            "start-menu-context-menu-matches-pin-item",
                            format!(
                                "context menu at PinnedTile {index} targets {:?} but tile is {:?}",
                                cm.item_id, tile.item_id
                            ),
                        ));
                    }
                    _ => {}
                }
            }

            // 5. Recent folder max_recent cap respected in both tree_rows and Browse("recent").
            let recent_in_tree = s
                .tree_rows
                .iter()
                .filter(|r| matches!(r.row_kind, TreeRowKind::RecentFile(_)))
                .count();
            if recent_in_tree > s.config.max_recent {
                return Err(Failure::assert(
                    "tree-recent-respects-max",
                    format!(
                        "tree_rows has {recent_in_tree} recent files > max_recent {}",
                        s.config.max_recent
                    ),
                ));
            }
            if matches!(&s.mode, ViewMode::Browse { route, .. } if route == "recent")
                && s.browse_rows.len() > s.config.max_recent
            {
                return Err(Failure::assert(
                    "browse-recent-respects-max",
                    format!(
                        "browse_rows(recent) has {} > max_recent {}",
                        s.browse_rows.len(),
                        s.config.max_recent
                    ),
                ));
            }

            // 6. Hidden state invariants.
            if !s.visible && s.context_menu.is_some() {
                return Err(Failure::assert(
                    "hidden-clears-context-menu",
                    "panel is hidden but context_menu is still Some".to_owned(),
                ));
            }

            // 7. menu_folder must exist in menu_tree (unless "root") when in Home.
            if matches!(s.mode, ViewMode::Home)
                && s.menu_folder != "root"
                && s.launcher.menu_tree.get(&s.menu_folder).is_none()
            {
                return Err(Failure::assert(
                    "menu-folder-exists",
                    format!(
                        "Home menu_folder={:?} does not exist in menu_tree",
                        s.menu_folder
                    ),
                ));
            }

            // 8. show_open_windows == false hides "windows" row in root tree_rows.
            if !s.config.show_open_windows
                && s.menu_folder == "root"
                && s.tree_rows.iter().any(|r| r.item_id == "windows")
            {
                return Err(Failure::assert(
                    "hide-windows-row-when-disabled",
                    "show_open_windows is false but root tree_rows still contains 'windows'"
                        .to_owned(),
                ));
            }

            // 9. Pinned tile shortcuts strictly 1..=9 for first 9 tiles and None afterward.
            for (i, tile) in s.pinned_tiles.iter().enumerate() {
                if i < 9 && tile.shortcut.is_none() {
                    return Err(Failure::assert(
                        "pinned-shortcut-assigned",
                        format!("pinned tile {i} missing Alt shortcut"),
                    ));
                }
                if i >= 9 && tile.shortcut.is_some() {
                    return Err(Failure::assert(
                        "pinned-shortcut-capped",
                        format!("pinned tile {i} unexpectedly has Alt shortcut"),
                    ));
                }
            }

            Ok(())
        })
    }
}
