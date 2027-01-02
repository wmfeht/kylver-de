// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use kylver_kit::look::KylverLook;
use kylver_services::launcher::{
    AppBadge, DesktopApp, LauncherSnapshot, OpenWindowEntry, PinStore, RecentFile,
    build_kylver_menu_tree,
};
use kylver_services::{
    BarPosition, ClockSnapshot, LauncherConfig, ServiceSlice, ShellSnapshot, SliceRevisions,
    ThemeSnapshot,
};
use kylver_shell_core::{ShellAction, ShellDispatcher, SurfaceContext};
use kylver_shell_ui::start_menu::{
    ContextMenuOrigin, ContextMenuState, HomeFocus, START_MENU_ID, StartMenuState, TreeRowKind,
    ViewMode,
};
use rune::{Key, KeyEvent, Mods, PointerPress};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use kylver_tear_support::LocalBox;

mod checks;
mod choices;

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
    ToggleEditPins,
    ToggleShowOpenWindows,
    SetMaxRecent(usize),
    ApplySnapshot {
        drop_apps: bool,
        drop_windows: bool,
        drop_recent: bool,
        clear_pins: bool,
        drop_appearance_submenu: bool,
        prefer_dgpu_apps: bool,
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

struct SampleAppSpec<'a> {
    id: &'a str,
    name: &'a str,
    exec: &'a str,
    badge: AppBadge,
    prefers_non_default_gpu: bool,
}

fn sample_app(spec: SampleAppSpec<'_>) -> DesktopApp {
    let SampleAppSpec {
        id,
        name,
        exec,
        badge,
        prefers_non_default_gpu,
    } = spec;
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
        prefers_non_default_gpu,
        startup_wm_class: None,
        badge,
        desktop_file: PathBuf::from(format!("/usr/share/applications/{id}.desktop")),
    }
}

#[derive(Default)]
struct LauncherChanges {
    drop_apps: bool,
    drop_windows: bool,
    drop_recent: bool,
    clear_pins: bool,
    drop_appearance_submenu: bool,
    prefer_dgpu_apps: bool,
}

fn sample_windows(drop_windows: bool) -> Vec<OpenWindowEntry> {
    if drop_windows {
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
                icon_name: None,
                icon_path: None,
            },
            OpenWindowEntry {
                window_id: 20,
                app_id: "foot".to_owned(),
                title: "Cargo Shell".to_owned(),
                workspace_id: 2,
                focused: true,
                floating: false,
                fullscreen: false,
                icon_name: None,
                icon_path: None,
            },
        ]
    }
}

fn sample_apps(prefer_dgpu_apps: bool) -> Vec<DesktopApp> {
    vec![
        sample_app(SampleAppSpec {
            id: "foot",
            name: "Foot Terminal",
            exec: "foot",
            badge: AppBadge::None,
            prefers_non_default_gpu: false,
        }),
        sample_app(SampleAppSpec {
            id: "firefox",
            name: "Firefox Browser",
            exec: "firefox",
            badge: AppBadge::None,
            prefers_non_default_gpu: prefer_dgpu_apps,
        }),
        sample_app(SampleAppSpec {
            id: "btop",
            name: "Btop Monitor",
            exec: "btop",
            badge: AppBadge::Tui,
            prefers_non_default_gpu: false,
        }),
        sample_app(SampleAppSpec {
            id: "code",
            name: "VS Code",
            exec: "code",
            badge: AppBadge::None,
            prefers_non_default_gpu: prefer_dgpu_apps,
        }),
        sample_app(SampleAppSpec {
            id: "blender",
            name: "Blender 3D",
            exec: "blender",
            badge: AppBadge::None,
            prefers_non_default_gpu: true,
        }),
        sample_app(SampleAppSpec {
            id: "notes",
            name: "Kylver Notes",
            exec: "kylver-notes",
            badge: AppBadge::WebApp,
            prefers_non_default_gpu: false,
        }),
    ]
}

fn build_launcher(changes: LauncherChanges) -> LauncherSnapshot {
    let LauncherChanges {
        drop_apps,
        drop_windows,
        drop_recent,
        clear_pins,
        drop_appearance_submenu,
        prefer_dgpu_apps,
    } = changes;
    let apps = if drop_apps {
        Vec::new()
    } else {
        sample_apps(prefer_dgpu_apps)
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

    let open_windows = sample_windows(drop_windows);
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

pub(crate) fn blank_shell_snapshot() -> ShellSnapshot {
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
            wallpaper_config: Default::default(),
        },
        decoration: Default::default(),
        config: Default::default(),
        launcher: Default::default(),
        keybinds: Default::default(),
        tray: Default::default(),
        media: Default::default(),
        network: Default::default(),
        power: Default::default(),
        pipewire: Default::default(),
        idle: Default::default(),
        fcitx5: Default::default(),
        bluetooth: Default::default(),
        clipboard: Default::default(),
        notifications: Default::default(),
        capture: Default::default(),
        brightness_by_connector: Default::default(),
        monitor: Default::default(),
        polkit: Default::default(),
        portal_picker: Default::default(),
        updates: Default::default(),
        slices: SliceRevisions::initial(),
        revision: 1,
    }
}

pub struct StartMenuHost;
impl StartMenuApp {
    fn toggle_focus(&mut self) {
        // Emulate Tab key in Home without needing a Rune Tx.
        if matches!(self.state.mode, ViewMode::Home) && !self.state.is_searching() {
            self.state.home_focus = match self.state.home_focus {
                HomeFocus::Menu if !self.state.pinned_tiles.is_empty() => HomeFocus::Pinned,
                HomeFocus::Menu | HomeFocus::Pinned => HomeFocus::Menu,
            };
        } else {
            self.state.step_selection(1, None);
        }
    }

    fn right_nav(&mut self) {
        if !self.state.query.text.is_empty() {
            return;
        }
        match &self.state.mode {
            ViewMode::Home => match self.state.home_focus {
                HomeFocus::Menu => self.right_from_tree(),
                HomeFocus::Pinned => self.right_from_pins(),
            },
            ViewMode::Browse { .. } => self.right_from_browse(),
        }
    }

    fn right_from_tree(&mut self) {
        let Some(row) = self.state.tree_rows.get(self.state.tree_selected).cloned() else {
            return;
        };
        match row.row_kind {
            TreeRowKind::RecentFolder if !self.state.recent_expanded => {
                self.state.activate_tree_row(self.state.tree_selected, None);
            }
            TreeRowKind::Menu if row.is_folder => {
                self.state.activate_tree_row(self.state.tree_selected, None);
            }
            _ => {
                if !self.state.pinned_tiles.is_empty() {
                    self.state.home_focus = HomeFocus::Pinned;
                }
            }
        }
    }

    fn right_from_pins(&mut self) {
        if !self.state.pinned_tiles.is_empty()
            && self.state.pinned_selected + 1 < self.state.pinned_tiles.len()
        {
            self.state.pinned_selected += 1;
        }
    }

    fn right_from_browse(&mut self) {
        if let Some(row) = self.state.browse_rows.get(self.state.browse_selected)
            && matches!(
                row.kind,
                kylver_services::launcher::MenuKind::Menu
                    | kylver_services::launcher::MenuKind::Link
            )
        {
            self.state
                .activate_browse_index(self.state.browse_selected, None);
        }
    }

    fn left_nav(&mut self) {
        if !self.state.query.text.is_empty() {
            return;
        }
        match &self.state.mode {
            ViewMode::Home if self.state.home_focus == HomeFocus::Pinned => {
                let cols = self.state.pinned_cols();
                if self.state.pinned_selected.is_multiple_of(cols) {
                    self.state.home_focus = HomeFocus::Menu;
                } else {
                    self.state.pinned_selected -= 1;
                }
            }
            _ => {
                let _ = self.state.navigate_back(None);
            }
        }
    }

    fn tree_context(&mut self, idx: usize) {
        if let Some(row) = self.state.tree_rows.get(idx).cloned() {
            self.state.open_context_menu(ContextMenuState {
                item_id: row.item_id,
                label: row.label,
                is_container: row.is_folder,
                origin: ContextMenuOrigin::MenuItem,
                point: PointerPress { x: 120.0, y: 80.0 },
            });
        }
    }

    fn pin_context(&mut self, idx: usize) {
        if let Some(tile) = self.state.pinned_tiles.get(idx).cloned() {
            self.state.open_context_menu(ContextMenuState {
                item_id: tile.item_id,
                label: tile.label,
                is_container: false,
                origin: ContextMenuOrigin::PinnedTile { index: idx },
                point: PointerPress { x: 420.0, y: 120.0 },
            });
        }
    }

    fn hover(
        &mut self,
        idx: usize,
        y: f32,
        select: fn(&mut StartMenuState, usize, PointerPress) -> bool,
    ) {
        self.pointer_seq += 1;
        let p = PointerPress {
            x: self.pointer_seq as f32,
            y,
        };
        let _ = select(&mut self.state, idx, p);
    }

    fn update_config(&mut self, change: impl FnOnce(&mut LauncherConfig)) {
        self.snap_rev += 1;
        let mut snap = blank_shell_snapshot();
        snap.launcher = Arc::new(self.state.launcher.clone());
        snap.config.launcher = self.state.config.clone();
        change(&mut snap.config.launcher);
        let mut slices = SliceRevisions::default();
        for _ in 0..self.snap_rev {
            slices.bump(ServiceSlice::Config);
        }
        snap.slices = slices;
        self.apply_context(snap);
    }

    fn apply_context(&mut self, snap: ShellSnapshot) {
        let ctx = SurfaceContext::new(
            START_MENU_ID,
            Arc::new(snap),
            None,
            (1920.0, 1080.0),
            1.0,
            self.state.visible,
        );
        let _ = self.state.apply_context(&ctx);
    }

    fn apply_snapshot(&mut self, changes: LauncherChanges, light_theme: bool, top_bar: bool) {
        self.snap_rev += 1;
        let mut snap = blank_shell_snapshot();
        snap.launcher = Arc::new(build_launcher(changes));
        snap.config.launcher = self.state.config.clone();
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
        for _ in 0..self.snap_rev {
            slices.bump(ServiceSlice::Launcher);
            slices.bump(ServiceSlice::Config);
            slices.bump(ServiceSlice::Theme);
        }
        snap.slices = slices;
        self.apply_context(snap);
    }

    fn change_snapshot(&mut self, action: StartMenuAction) {
        use StartMenuAction::*;
        match action {
            ToggleEditPins => self.state.toggle_edit_pins(None),
            ToggleShowOpenWindows => {
                self.update_config(|cfg| cfg.show_open_windows = !cfg.show_open_windows)
            }
            SetMaxRecent(max_recent) => self.update_config(|cfg| cfg.max_recent = max_recent),
            ApplySnapshot {
                drop_apps,
                drop_windows,
                drop_recent,
                clear_pins,
                drop_appearance_submenu,
                prefer_dgpu_apps,
                light_theme,
                top_bar,
            } => self.apply_snapshot(
                LauncherChanges {
                    drop_apps,
                    drop_windows,
                    drop_recent,
                    clear_pins,
                    drop_appearance_submenu,
                    prefer_dgpu_apps,
                },
                light_theme,
                top_bar,
            ),
            _ => unreachable!("expected snapshot action"),
        }
    }

    fn apply(&mut self, action: StartMenuAction) {
        use StartMenuAction::*;
        match action {
            Show => self.state.on_show(),
            Hide => self.state.on_hide(),
            Dismiss => self.state.dismiss(None),
            OpenRoute(r) => self.state.open_route(&r, None),
            ReturnHome => self.state.return_home(None),
            NavigateBack => {
                let _ = self.state.navigate_back(None);
            }
            JumpToBreadcrumb(idx) => self.state.jump_to_breadcrumb(idx, None),
            EnterMenuFolder { target, origin_id } => {
                self.state.enter_menu_folder(&target, &origin_id, None);
            }
            LeaveMenuFolder => {
                let _ = self.state.leave_menu_folder(None);
            }
            SetQuery(q) => self.state.set_query(&q),
            AppendQuery(s) => self.state.append_query_text(&s),
            PopQueryChar => {
                let _ = self.state.pop_query_char();
            }
            ClearQuery => self.state.clear_query(None),
            DeleteQueryWord => self.state.delete_query_word(None),
            StepSelection(delta) => self.state.step_selection(delta, None),
            ActivateSelected => self.state.activate_selected(None),
            ActivateTreeRow(idx) => self.state.activate_tree_row(idx, None),
            ActivatePinnedTile(idx) => self.state.activate_pinned_tile(idx, None),
            ActivateBrowseIndex(idx) => self.state.activate_browse_index(idx, None),
            ActivateSearchIndex(idx) => self.state.activate_search_index(idx, None),
            ToggleFocusTab => self.toggle_focus(),
            RightNav => self.right_nav(),
            LeftNav => self.left_nav(),
            OpenContextMenuTree(idx) => self.tree_context(idx),
            OpenContextMenuPin(idx) => self.pin_context(idx),
            CloseContextMenu => self.state.close_context_menu(),
            PinItem(id) => {
                let _ = self.state.pin_item(&id);
            }
            UnpinItem(id) => {
                let _ = self.state.unpin_item(&id);
            }
            HoverTreeRow(idx) => self.hover(idx, 40.0, StartMenuState::hover_tree_row),
            HoverPinnedTile(idx) => self.hover(idx, 60.0, StartMenuState::hover_pinned_tile),
            HoverBrowseRow(idx) => self.hover(idx, 80.0, StartMenuState::hover_browse_row),
            HoverSearchRow(idx) => self.hover(idx, 100.0, StartMenuState::hover_search_row),
            ToggleEditPins => self.state.toggle_edit_pins(None),
            ToggleShowOpenWindows | SetMaxRecent(..) | ApplySnapshot { .. } => {
                self.change_snapshot(action)
            }
            Command { action, arg } => {
                let args: Vec<String> = arg.into_iter().collect();
                let _ = self.state.handle_command(&action, &args, &self.dispatcher);
            }
        }
    }
}

impl Host for StartMenuHost {
    type App = LocalBox<StartMenuApp>;
    type Action = StartMenuAction;
    type Reply = ();
    type Snap = StartMenuSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LocalBox<StartMenuApp>, Failure> {
        LocalBox::new(|| {
            let (tx, rx) = mpsc::channel();
            let dispatcher = ShellDispatcher::from_mpsc(tx);
            let launcher = build_launcher(LauncherChanges::default());
            let cfg = LauncherConfig {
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

            app.apply(action);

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

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<StartMenuAction>> {
        w.app::<LocalBox<StartMenuApp>>("menu")
            .exec(|app| choices::MenuTargets::capture(&app.state))
            .choices()
    }

    fn act(&self, w: &mut World<'_, ()>, action: StartMenuAction) -> Result<(), Failure> {
        w.send("menu", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        w.app::<LocalBox<StartMenuApp>>("menu")
            .exec(|app| checks::validate(&app.state))
    }
}
