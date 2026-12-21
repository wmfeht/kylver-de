// SPDX-License-Identifier: MIT

use std::sync::{Arc, mpsc};

use anyhow::{Context, Result, ensure};
use kylver_services::{LauncherActionKind, LauncherLayout, PinnedLayout, ServiceHub};
use kylver_shell_core::{
    KeyboardMode, PanelDriver, RunePanelComponent, ShellAction, ShellDispatcher, SurfaceContext,
};
use kylver_shell_harness::fixtures::{FixtureProfile, apply_fixture, build_compositor_snapshot};
use kylver_shell_ui::start_menu::{
    QUERY_FIELD_KEY, START_MENU_ID, StartMenu, StartMenuState, row_element_key,
};
use rune::{Key, KeyEvent, Mods};
use serde_json::{Value, json};

const SIZE: (f32, f32) = (1440., 900.);

struct Launcher {
    panel: RunePanelComponent<StartMenuState>,
    dispatcher: ShellDispatcher,
    effects: mpsc::Receiver<ShellAction>,
}

impl Launcher {
    fn new(hub: &ServiceHub) -> Result<Self> {
        let (tx, effects) = mpsc::channel();
        let mut panel = StartMenu::from_snapshot(&hub.snapshot()).into_rune_panel()?;
        panel.set_viewport(SIZE, 1.);
        panel.set_visible(true);
        panel.on_keyboard_enter();
        let mut launcher = Self {
            panel,
            dispatcher: ShellDispatcher::from_mpsc(tx),
            effects,
        };
        launcher.frame()?;
        ensure!(
            launcher
                .panel
                .cpu_runtime()
                .runtime()
                .find("startmenu-pinned-list")
                .is_some(),
            "List pins are missing"
        );
        Ok(launcher)
    }

    fn frame(&mut self) -> Result<()> {
        if let Some(commit) = self.panel.step_frame(1. / 60., &self.dispatcher)? {
            self.panel.on_frame_done(commit.slot_idx, commit.frame_seq);
        }
        Ok(())
    }

    fn key(&mut self, key: Key) -> Result<()> {
        self.panel.on_key(
            KeyEvent {
                key,
                mods: Mods::default(),
            },
            true,
            false,
            &self.dispatcher,
        );
        self.frame()
    }

    fn window(&self, index: usize) -> Result<u64> {
        let state = &self.panel.cpu_runtime().runtime().state;
        let row = state
            .search_rows
            .get(index)
            .context("missing window result")?;
        let LauncherActionKind::FocusWindow { window_id } = row.row.action_kind else {
            anyhow::bail!("search did not resolve a window")
        };
        Ok(window_id)
    }

    fn selected(&self) -> Result<u64> {
        self.window(self.panel.cpu_runtime().runtime().state.search_selected)
    }

    fn navigate(&mut self) -> Result<(u64, u64)> {
        for ch in "fjord".chars() {
            self.key(Key::Text(ch.to_string()))?;
        }
        let removed = self.window(0)?;
        let expected = self.window(1)?;
        let (x, y) = self
            .panel
            .cpu_runtime()
            .runtime()
            .find(&row_element_key(0))
            .context("first search row")?;
        self.panel.on_pointer_move(x, y);
        self.frame()?;
        ensure!(
            self.selected()? == removed,
            "pointer did not land on the first window"
        );
        self.key(Key::Down)?;
        ensure!(self.selected()? == expected, "keyboard navigation failed");
        self.panel.on_pointer_move(x + 1., y);
        self.frame()?;
        ensure!(
            self.selected()? == expected,
            "one pixel of pointer motion changed the selection"
        );
        Ok((removed, expected))
    }

    fn confirm(&mut self, hub: &ServiceHub, removed: u64, expected: u64) -> Result<Value> {
        let ctx = SurfaceContext::new(
            START_MENU_ID,
            Arc::new(hub.snapshot()),
            None,
            SIZE,
            1.,
            true,
        );
        self.panel.on_context(&ctx);
        self.frame()?;
        ensure!(
            self.window(0)? == expected,
            "window removal did not move target to first row"
        );
        let selected = self.selected()?;
        ensure!(
            selected == expected,
            "window removal changed selection to {selected}"
        );
        let rt = self.panel.cpu_runtime().runtime();
        let owner = rt
            .presented_focus_key()
            .context("launcher missing keyboard focus")?
            .to_owned();
        ensure!(
            rt.window_focused()
                && self.panel.keyboard_mode() == KeyboardMode::Exclusive
                && owner == QUERY_FIELD_KEY,
            "launcher lost keyboard ownership to {owner}"
        );
        self.key(Key::Enter)?;
        let focused: Vec<_> = self
            .effects
            .try_iter()
            .filter_map(|action| match action {
                ShellAction::FocusWindow(id) => Some(id),
                _ => None,
            })
            .collect();
        ensure!(
            focused == [expected],
            "unexpected focus actions: {focused:?}"
        );
        Ok(json!({
            "keyboard_owner": owner,
            "removed_window": removed,
            "selected_item": selected,
            "focus_window": focused[0],
        }))
    }
}

pub(super) fn check() -> Result<Value> {
    let hub = ServiceHub::offline();
    apply_fixture(&hub, FixtureProfile::Rich, SIZE, 1.);
    let mut config = hub.snapshot().config;
    config.launcher.layout = LauncherLayout::Omacast;
    config.launcher.pinned_layout = PinnedLayout::List;
    config.launcher.show_open_windows = true;
    hub.set_config(config);
    let mut compositor = build_compositor_snapshot(FixtureProfile::Rich, SIZE, 1.);
    for window in &mut compositor.windows {
        window.title = format!("Fjord {}", window.id);
    }
    hub.update_compositor_snapshot(compositor.clone());
    let mut launcher = Launcher::new(&hub)?;
    let (removed, expected) = launcher.navigate()?;
    compositor.windows.retain(|w| w.id != removed);
    hub.update_compositor_snapshot(compositor);
    launcher.confirm(&hub, removed, expected)
}
