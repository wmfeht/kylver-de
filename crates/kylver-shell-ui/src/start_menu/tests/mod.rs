// SPDX-License-Identifier: MIT

mod accessibility;
mod action_verbs;
mod back_and_hints;
mod calculator;
mod clipboard_copy;
mod command_runner;
mod context_menu;
mod customize;
mod customize_focus;
mod expansion_and_conflicts;
mod guidance;
mod hidden_items;
mod launch_recovery;
mod navigation;
mod panel;
mod pin_discoverability;
mod pin_label_sync;
mod pointer_guard;
mod power;
mod ranking;
mod rendering;
mod routes;
mod search;
mod search_scope;
mod selection_refresh;
mod shelf;

use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use kylver_kit::look::KylverLook;
use kylver_services::launcher::{
    AppBadge, DesktopApp, LauncherSnapshot, OpenWindowEntry, PinStore, PowerActionKind, RecentFile,
    build_kylver_menu_tree,
};
use kylver_services::{LauncherConfig, ServiceHub, SessionPowerAction};
use kylver_shell_core::{CpuPanelRuntime, ShellAction};
use rune::{FontSmoothing, Key, Mods, PointerButton, PointerPress};

use super::*;

const VIEWPORT: (f32, f32) = (1440.0, 900.0);
const FRAME: f64 = 1.0 / 60.0;

fn context(snapshot: ShellSnapshot, visible: bool) -> SurfaceContext {
    SurfaceContext::new(
        START_MENU_ID,
        Arc::new(snapshot),
        None,
        VIEWPORT,
        1.0,
        visible,
    )
}

fn sample_app(desktop_id: &str, name: &str, exec: &str, keywords: &[&str]) -> DesktopApp {
    DesktopApp {
        id: format!("apps.{desktop_id}"),
        desktop_id: desktop_id.to_owned(),
        name: name.to_owned(),
        generic_name: format!("{name} App"),
        comment: format!("Launch {name}"),
        exec: exec.to_owned(),
        raw_exec: exec.to_owned(),
        icon_name: desktop_id.to_owned(),
        icon_path: None,
        keywords: keywords.iter().map(|s| (*s).to_owned()).collect(),
        categories: vec!["Utility".to_owned()],
        terminal: false,
        prefers_non_default_gpu: false,
        startup_wm_class: None,
        badge: AppBadge::None,
        desktop_file: PathBuf::from(format!("/usr/share/applications/{desktop_id}.desktop")),
    }
}

fn fixture_apps() -> Vec<DesktopApp> {
    vec![
        sample_app(
            "foot",
            "Foot Terminal",
            "foot --title Shell",
            &["terminal", "shell"],
        ),
        sample_app(
            "firefox",
            "Firefox",
            "firefox --new-window",
            &["browser", "web"],
        ),
        DesktopApp {
            terminal: true,
            badge: AppBadge::Tui,
            ..sample_app(
                "btop",
                "Btop Monitor",
                "btop --utf-force",
                &["monitor", "cpu"],
            )
        },
        DesktopApp {
            badge: AppBadge::WebApp,
            ..sample_app("custom-app", "Kylver Notes", "kylver-notes", &["notes"])
        },
    ]
}

fn fixture_launcher() -> LauncherSnapshot {
    let apps = fixture_apps();
    let menu_tree = build_kylver_menu_tree(&apps, kylver_services::bundled_preset_names());
    let pins = PinStore::from_ids(["apps.foot".to_owned(), "apps.firefox".to_owned()]);
    let open_windows = vec![
        OpenWindowEntry {
            window_id: 42,
            app_id: "firefox".to_owned(),
            title: "Rust Docs Reference".to_owned(),
            workspace_id: 2,
            focused: false,
            floating: false,
            fullscreen: false,
            icon_name: None,
            icon_path: None,
        },
        OpenWindowEntry {
            window_id: 77,
            app_id: "foot".to_owned(),
            title: "Cargo Test Runner".to_owned(),
            workspace_id: 1,
            focused: true,
            floating: false,
            fullscreen: false,
            icon_name: None,
            icon_path: None,
        },
    ];
    let recent_files = vec![RecentFile {
        path: PathBuf::from("/home/tester/notes/design-plan.md"),
        name: "design-plan.md".to_owned(),
        parent_display: "~/notes".to_owned(),
        is_dir: false,
        modified_unix: 1_700_000_000,
        relative_time: "5 min ago".to_owned(),
    }];

    LauncherSnapshot {
        apps,
        open_windows,
        recent_files,
        pins,
        menu_tree,
        ..LauncherSnapshot::default()
    }
}

fn fixture_state() -> StartMenuState {
    StartMenuState::new(
        KylverLook::default(),
        fixture_launcher(),
        LauncherConfig::default(),
    )
}

fn default_test_config() -> LauncherConfig {
    LauncherConfig {
        max_recent: 8,
        show_open_windows: true,
        ..LauncherConfig::default()
    }
}

struct MenuPanel {
    panel: RunePanelComponent<StartMenuState>,
    dispatcher: ShellDispatcher,
    rx: mpsc::Receiver<ShellAction>,
}

impl MenuPanel {
    fn new(state: StartMenuState) -> Self {
        let panel = StartMenu::from_state(state)
            .into_rune_panel()
            .expect("create start menu rune panel");
        let (tx, rx) = mpsc::channel();
        Self {
            panel,
            dispatcher: ShellDispatcher::from_mpsc(tx),
            rx,
        }
    }

    fn visible(state: StartMenuState) -> Self {
        let mut menu = Self::new(state);
        menu.panel.set_viewport(VIEWPORT, 1.0);
        menu.show();
        menu
    }

    fn default_visible() -> Self {
        Self::visible(StartMenuState::new(
            KylverLook::default(),
            fixture_launcher(),
            default_test_config(),
        ))
    }

    fn state(&self) -> &StartMenuState {
        &self.panel.cpu_runtime().runtime().state
    }

    fn update(&mut self, change: impl FnOnce(&mut StartMenuState)) {
        self.panel.cpu_runtime_mut().update_state(|state, _| {
            change(state);
            true
        });
    }

    #[track_caller]
    fn frame(&mut self, dt: f64) {
        self.panel
            .step_frame(dt, &self.dispatcher)
            .expect("menu frame");
    }

    fn show(&mut self) {
        self.panel.set_visible(true);
        self.frame(0.0);
    }

    #[track_caller]
    fn command(&mut self, action: &str, arg: &str) -> serde_json::Value {
        self.panel
            .on_command(action, &[arg.to_owned()], &self.dispatcher)
            .unwrap_or_else(|err| panic!("{action} {arg}: {err}"))
    }

    fn actions(&self) -> Vec<ShellAction> {
        drain_rx(&self.rx)
    }

    fn key(&mut self, key: Key, mods: Mods) {
        send_key(&mut self.panel, KeyEvent { key, mods }, &self.dispatcher);
    }

    fn press(&mut self, key: Key) {
        self.key(key, Mods::default());
    }

    fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.press(Key::Text(ch.to_string()));
        }
    }

    fn shortcut(&mut self, text: &str, mods: Mods) {
        self.key(Key::Text(text.to_owned()), mods);
    }

    #[track_caller]
    fn center(&self, key: &str) -> (f32, f32) {
        self.panel
            .cpu_runtime()
            .runtime()
            .find(key)
            .unwrap_or_else(|| panic!("{key} must be laid out"))
    }

    fn click_at(&mut self, pos: (f32, f32), dt: f64) {
        click(&mut self.panel, pos);
        self.frame(dt);
    }

    fn click(&mut self, key: &str, dt: f64) {
        self.click_at(self.center(key), dt);
    }
}

fn click(driver: &mut dyn PanelDriver, (x, y): (f32, f32)) {
    driver.on_pointer_move(x, y);
    driver.on_pointer_button(x, y, PointerButton::Primary, true);
    driver.on_pointer_button(x, y, PointerButton::Primary, false);
}

fn drain_rx(rx: &mpsc::Receiver<ShellAction>) -> Vec<ShellAction> {
    rx.try_iter().collect()
}

fn send_key(driver: &mut dyn PanelDriver, ev: KeyEvent, dispatcher: &ShellDispatcher) {
    driver.on_key(ev, true, false, dispatcher);
    let _ = driver
        .step_frame(FRAME, dispatcher)
        .expect("step after key");
}
