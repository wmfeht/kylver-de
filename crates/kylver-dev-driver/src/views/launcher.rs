// SPDX-License-Identifier: MIT

use std::sync::{Arc, mpsc};

use anyhow::{Context, Result, ensure};
use kylver_protocol::automation::ControlState;
use kylver_protocol::ipc::CompositorSnapshot;
#[cfg(debug_assertions)]
use kylver_protocol::ipc::broker::panel::PanelTree;
use kylver_services::{LauncherActionKind, ServiceHub};
use kylver_shell_core::{
    KeyboardMode, PanelDriver, RunePanelComponent, ShellAction, ShellDispatcher, SurfaceContext,
};
use kylver_shell_harness::fixtures::{FixtureProfile, apply_fixture, build_compositor_snapshot};
use kylver_shell_ui::start_menu::{
    QUERY_FIELD_KEY, START_MENU_ID, StartMenu, StartMenuState, row_element_key,
};
use rune::{Key, KeyEvent, Mods};
use serde_json::{Value, json};

use crate::scenario::LauncherPins;
use crate::views::ViewConfig;

const SIZE: (f32, f32) = (1440., 900.);

#[cfg(debug_assertions)]
fn launcher_projection(tree: &PanelTree) -> Result<PanelTree> {
    use kylver_protocol::automation::NameStatus;

    let mut tree = tree.clone();
    tree.restrict_to_launcher();
    ensure!(
        tree.nodes.iter().all(|row| row.role == "option"
            && row.name.is_none()
            && row.name_status == NameStatus::Missing
            && row.actions.is_empty()),
        "launcher exposed more than anonymous result rows"
    );
    Ok(tree)
}

fn inset_rect(outer: [i32; 4], insets: [i32; 4]) -> Option<[i32; 4]> {
    if insets.iter().any(|&v| v < 0) {
        return None;
    }
    let [x, y, w, h] = outer.map(i64::from);
    let [top, right, bottom, left] = insets.map(i64::from);
    let nx = i32::try_from(x + left).ok()?;
    let ny = i32::try_from(y + top).ok()?;
    let nw = i32::try_from((w - left - right).max(0)).ok()?;
    let nh = i32::try_from((h - top - bottom).max(0)).ok()?;
    Some([nx, ny, nw, nh])
}

fn output_logical_bounds(output: &kylver_protocol::ipc::OutputSummary) -> [i32; 4] {
    let scale = f64::from(output.scale_120.max(30)) / 120.;
    let width = (f64::from(output.width) / scale).round().max(1.) as i32;
    let height = (f64::from(output.height) / scale).round().max(1.) as i32;
    if output.transform % 2 == 1 {
        [output.x, output.y, height, width]
    } else {
        [output.x, output.y, width, height]
    }
}

fn output_geometry_valid(output: &kylver_protocol::ipc::OutputSummary) -> Option<bool> {
    let (insets, usable) = match (output.exclusive_zones, output.usable_bounds_logical) {
        (None, None) => return None,
        (Some(insets), Some(usable)) => (insets, usable),
        _ => return Some(false),
    };
    let outer = output_logical_bounds(output);
    Some(usable[2] > 0 && usable[3] > 0 && inset_rect(outer, insets) == Some(usable))
}

fn window_geometry_valid(window: &kylver_protocol::ipc::WindowSummary) -> Option<bool> {
    let (insets, content) = match (window.decoration_insets, window.content_bounds_logical) {
        (None, None) => return None,
        (Some(insets), Some(content)) => (insets, content),
        _ => return Some(false),
    };
    Some(content[2] > 0 && content[3] > 0 && inset_rect(window.geometry, insets) == Some(content))
}

fn fold_consistency(items: impl IntoIterator<Item = Option<bool>>) -> Option<bool> {
    let mut saw_any = false;
    let mut all_valid = true;
    for valid in items.into_iter().flatten() {
        saw_any = true;
        all_valid &= valid;
    }
    saw_any.then_some(all_valid)
}

fn geometry_consistency(compositor: &CompositorSnapshot) -> (Option<bool>, Option<bool>) {
    let exclusive_ok = fold_consistency(compositor.outputs.iter().map(output_geometry_valid));
    let decoration_ok = fold_consistency(compositor.windows.iter().map(window_geometry_valid));
    (decoration_ok, exclusive_ok)
}

fn rect_contained_in(bounds: [f32; 4], container: [f32; 4]) -> bool {
    let [x, y, w, h] = bounds;
    let [ux, uy, uw, uh] = container;
    w > 0.0
        && h > 0.0
        && uw > 0.0
        && uh > 0.0
        && x >= ux
        && y >= uy
        && x + w <= ux + uw
        && y + h <= uy + uh
}

fn row_targets_contained(
    bounds_list: impl IntoIterator<Item = Option<[f32; 4]>>,
    container: [f32; 4],
) -> bool {
    bounds_list
        .into_iter()
        .all(|entry| entry.is_some_and(|bounds| rect_contained_in(bounds, container)))
}

pub(crate) struct LauncherSnapshot {
    pub(crate) pins: LauncherPins,
    pub(crate) rows: usize,
    pub(crate) selected_index: usize,
    pub(crate) selected_window: Option<u64>,
    pub(crate) removed_window: Option<u64>,
    pub(crate) focused_windows: Vec<u64>,
    pub(crate) selection_preserved: bool,
    pub(crate) focus_emitted_selected: bool,
    pub(crate) removed_not_focused: bool,
    pub(crate) decoration_insets_consistent: Option<bool>,
    pub(crate) exclusive_zones_consistent: Option<bool>,
    pub(crate) hit_targets_valid: bool,
}

pub(crate) struct LauncherView {
    hub: ServiceHub,
    compositor: CompositorSnapshot,
    pins: LauncherPins,
    size: (f32, f32),
    scale: f32,
    panel: RunePanelComponent<StartMenuState>,
    dispatcher: ShellDispatcher,
    effects_rx: mpsc::Receiver<ShellAction>,
    effects: Vec<Value>,
    focused_windows: Vec<u64>,
    target_window: Option<u64>,
    removed_window: Option<u64>,
}

impl LauncherView {
    pub(crate) fn open(pins: LauncherPins, cfg: ViewConfig<'_>) -> Result<Self> {
        ensure!(
            pins != LauncherPins::Grid,
            "launcher_pins \"grid\" is unsupported after list layout consolidation"
        );
        let hub = ServiceHub::offline();
        apply_fixture(&hub, cfg.fixture, cfg.size, cfg.scale);
        if let Some(preset) = cfg.theme {
            hub.apply_theme_preset(preset)
                .map_err(|err| anyhow::anyhow!("failed to apply theme `{preset}`: {err}"))?;
        }
        let mut config = hub.snapshot().config;
        config.launcher.show_open_windows = true;
        hub.set_config(config);
        let mut compositor = build_compositor_snapshot(cfg.fixture, cfg.size, cfg.scale);
        for window in &mut compositor.windows {
            window.title = format!("Fjord {}", window.id);
        }
        hub.update_compositor_snapshot(compositor.clone());
        Self::from_hub(hub, compositor, pins, cfg)
    }

    fn from_hub(
        hub: ServiceHub,
        compositor: CompositorSnapshot,
        pins: LauncherPins,
        cfg: ViewConfig<'_>,
    ) -> Result<Self> {
        ensure!(
            pins != LauncherPins::Grid,
            "launcher_pins \"grid\" is unsupported after list layout consolidation"
        );
        let (tx, effects_rx) = mpsc::channel();
        let mut panel = StartMenu::from_snapshot(&hub.snapshot()).into_rune_panel()?;
        panel.set_viewport(cfg.size, cfg.scale);
        panel.set_visible(true);
        panel.on_keyboard_enter();
        let mut view = Self {
            hub,
            compositor,
            pins,
            size: cfg.size,
            scale: cfg.scale,
            panel,
            dispatcher: ShellDispatcher::from_mpsc(tx),
            effects_rx,
            effects: Vec::new(),
            focused_windows: Vec::new(),
            target_window: None,
            removed_window: None,
        };
        view.step(16)?;
        let expected_key = kylver_shell_ui::start_menu::SHELF_CONTAINER_KEY;
        ensure!(
            view.panel
                .cpu_runtime()
                .runtime()
                .find(expected_key)
                .is_some()
                || view
                    .panel
                    .cpu_runtime()
                    .runtime()
                    .find("startmenu-pinned-empty")
                    .is_some(),
            "{pins:?} pins container `{expected_key}` is missing"
        );
        Ok(view)
    }

    fn drain_effects(&mut self) {
        while let Ok(action) = self.effects_rx.try_recv() {
            if let ShellAction::FocusWindow(id) = action {
                self.focused_windows.push(id);
            }
            if self.effects.len() >= 256 {
                self.effects.remove(0);
            }
            self.effects.push(json!(format!("{action:?}")));
        }
    }

    pub(crate) fn step(&mut self, elapsed_ms: u64) -> Result<()> {
        self.drain_effects();
        if let Some(commit) = self
            .panel
            .step_frame(elapsed_ms as f64 / 1000., &self.dispatcher)?
        {
            self.panel.on_frame_done(commit.slot_idx, commit.frame_seq);
        }
        self.drain_effects();
        Ok(())
    }

    pub(crate) fn send_key(&mut self, event: KeyEvent) -> Result<()> {
        let moving = matches!(event.key, Key::Down | Key::Up);
        self.panel.on_key(event, true, false, &self.dispatcher);
        self.step(16)?;
        if moving {
            self.target_window = self.selected_window().ok();
        }
        Ok(())
    }

    pub(crate) fn refresh(&mut self) -> Result<()> {
        let ctx = SurfaceContext::new(
            START_MENU_ID,
            Arc::new(self.hub.snapshot()),
            None,
            self.size,
            self.scale,
            true,
        );
        self.panel.on_context(&ctx);
        self.step(16)
    }

    pub(crate) fn remove_preceding_result(&mut self) -> Result<()> {
        let selected_idx = self.panel.cpu_runtime().runtime().state.search_selected;
        ensure!(selected_idx > 0, "no preceding search result to remove");
        let selected = self.window(selected_idx)?;
        if let Some(old) = self.target_window {
            ensure!(
                old == selected,
                "selection drifted from window {old} to {selected} before removal"
            );
        } else {
            self.target_window = Some(selected);
        }
        let removed = self.window(selected_idx - 1)?;
        self.removed_window = Some(removed);
        self.compositor.windows.retain(|w| w.id != removed);
        self.hub.update_compositor_snapshot(self.compositor.clone());
        self.refresh()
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

    fn selected_window(&self) -> Result<u64> {
        self.window(self.panel.cpu_runtime().runtime().state.search_selected)
    }

    fn hit_target_container(&self) -> [f32; 4] {
        self.compositor
            .outputs
            .first()
            .and_then(|o| o.usable_bounds_logical)
            .map_or([0.0, 0.0, self.size.0, self.size.1], |r| {
                r.map(|v| v as f32)
            })
    }

    fn hit_targets_valid(&self, rows: usize) -> bool {
        if rows == 0 {
            return true;
        }
        let runtime = self.panel.cpu_runtime().runtime();
        let container = self.hit_target_container();
        row_targets_contained(
            (0..rows).map(|index| runtime.presented(&row_element_key(index)).map(|(b, _)| b)),
            container,
        )
    }

    pub(crate) fn state_snapshot(&self) -> LauncherSnapshot {
        let state = &self.panel.cpu_runtime().runtime().state;
        let current = self.selected_window().ok();
        let selection_preserved = self.target_window.is_some() && current == self.target_window;
        let focus_emitted_selected = self
            .target_window
            .is_some_and(|target| self.focused_windows == [target]);
        let removed_not_focused = self
            .removed_window
            .is_none_or(|removed| !self.focused_windows.contains(&removed));
        let (decoration_insets_consistent, exclusive_zones_consistent) =
            geometry_consistency(&self.compositor);
        let hit_targets_valid = self.hit_targets_valid(state.search_rows.len());
        LauncherSnapshot {
            pins: self.pins,
            rows: state.search_rows.len(),
            selected_index: state.search_selected,
            selected_window: current,
            removed_window: self.removed_window,
            focused_windows: self.focused_windows.clone(),
            selection_preserved,
            focus_emitted_selected,
            removed_not_focused,
            decoration_insets_consistent,
            exclusive_zones_consistent,
            hit_targets_valid,
        }
    }

    pub(crate) fn observation(&self) -> Value {
        let snap = self.state_snapshot();
        json!({
            "pins": snap.pins,
            "rows": snap.rows,
            "selected_index": snap.selected_index,
            "selected_window": self.selected_window().ok(),
            "target_window": self.target_window,
            "removed_window": self.removed_window,
            "focused_windows": self.focused_windows,
            "exclusive": self.keyboard_exclusive(),
            "decoration_insets_consistent": snap.decoration_insets_consistent,
            "exclusive_zones_consistent": snap.exclusive_zones_consistent,
            "hit_targets_valid": snap.hit_targets_valid,
        })
    }

    pub(crate) fn panel(&self) -> &RunePanelComponent<StartMenuState> {
        &self.panel
    }

    pub(crate) fn panel_mut(&mut self) -> &mut RunePanelComponent<StartMenuState> {
        &mut self.panel
    }

    pub(crate) fn keyboard_exclusive(&self) -> bool {
        self.panel.keyboard_mode() == KeyboardMode::Exclusive
    }

    pub(crate) fn effects(&self) -> Vec<Value> {
        self.effects.clone()
    }

    pub(crate) fn viewport_size(&self) -> (f32, f32) {
        self.size
    }

    pub(crate) fn scale(&self) -> f32 {
        self.scale
    }

    pub(crate) fn theme_preset(&self) -> String {
        self.hub.snapshot_arc().theme.active_preset.clone()
    }

    fn key(&mut self, key: Key) -> Result<()> {
        self.send_key(KeyEvent {
            key,
            mods: Mods::default(),
        })
    }

    fn check_rows(&mut self, count: usize, selected: usize) -> Result<()> {
        const SURFACE: u32 = 1;
        self.panel.observe_next_frame(SURFACE);
        self.step(16)?;
        let runtime = self.panel.cpu_runtime();
        let tree = self
            .panel
            .panel_tree(SURFACE, runtime.frame_seq())
            .context("missing committed launcher observation")?;
        #[cfg(debug_assertions)]
        let tree = launcher_projection(tree)?;
        let actual = tree
            .nodes
            .iter()
            .filter(|node| node.role == "option")
            .count();
        ensure!(
            actual == count,
            "expected {count} launcher rows, found {actual}"
        );
        let mut selection = tree
            .nodes
            .iter()
            .filter(|node| node.states.contains(&ControlState::Selected));
        let row = selection.next().context("launcher has no selected row")?;
        ensure!(selection.next().is_none(), "ambiguous launcher selection");
        let (bounds, _) = runtime
            .runtime()
            .presented(&row_element_key(selected))
            .context("selected row is missing")?;
        ensure!(
            row.bounds_logical == bounds.map(f64::from),
            "launcher selection bounds differ from the displayed row"
        );
        Ok(())
    }

    fn navigate(&mut self, windows: usize) -> Result<(u64, u64)> {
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
        self.step(16)?;
        ensure!(
            self.selected_window()? == removed,
            "pointer did not land on the first window"
        );
        self.key(Key::Down)?;
        ensure!(
            self.selected_window()? == expected,
            "keyboard navigation failed"
        );
        self.check_rows(windows, 1)?;
        self.panel.on_pointer_move(x + 1., y);
        self.check_rows(windows, 1)?;
        ensure!(
            self.selected_window()? == expected,
            "one pixel of pointer motion changed the selection"
        );
        Ok((removed, expected))
    }

    fn confirm(&mut self, removed: u64, expected: u64) -> Result<Value> {
        ensure!(
            self.window(0)? == expected,
            "window removal did not move target to first row"
        );
        let selected = self.selected_window()?;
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
            rt.window_focused() && self.keyboard_exclusive() && owner == QUERY_FIELD_KEY,
            "launcher lost keyboard ownership to {owner}"
        );
        let (decoration_insets_consistent, exclusive_zones_consistent) =
            geometry_consistency(&self.compositor);
        let hit_targets_valid =
            self.hit_targets_valid(self.panel.cpu_runtime().runtime().state.search_rows.len());
        ensure!(
            decoration_insets_consistent != Some(false)
                && exclusive_zones_consistent != Some(false)
                && hit_targets_valid,
            "launcher geometry or hit target mismatch (insets={decoration_insets_consistent:?}, exclusive={exclusive_zones_consistent:?}, hits={hit_targets_valid})"
        );
        self.key(Key::Enter)?;
        ensure!(
            self.focused_windows == [expected],
            "unexpected focus actions: {:?}",
            self.focused_windows
        );
        Ok(json!({
            "keyboard_owner": owner,
            "removed_window": removed,
            "selected_item": selected,
            "focus_window": self.focused_windows[0],
            "decoration_insets_consistent": decoration_insets_consistent,
            "exclusive_zones_consistent": exclusive_zones_consistent,
            "hit_targets_valid": hit_targets_valid,
        }))
    }
}

fn check_windows(hub: &ServiceHub) -> Result<()> {
    let mut compositor = build_compositor_snapshot(FixtureProfile::Rich, SIZE, 1.);
    compositor.windows.truncate(2);
    hub.update_compositor_snapshot(compositor.clone());
    let cfg = ViewConfig {
        fixture: FixtureProfile::Rich,
        theme: None,
        size: SIZE,
        scale: 1.,
    };
    let mut browse =
        LauncherView::from_hub(hub.clone(), compositor.clone(), LauncherPins::List, cfg)?;
    browse
        .panel
        .on_command("show", &["windows".to_owned()], &browse.dispatcher)
        .map_err(anyhow::Error::msg)?;
    browse.check_rows(2, 0)?;
    compositor.windows.truncate(1);
    hub.update_compositor_snapshot(compositor);
    browse.refresh()?;
    browse.check_rows(1, 0)
}

pub(super) fn check() -> Result<Value> {
    let hub = ServiceHub::offline();
    apply_fixture(&hub, FixtureProfile::Rich, SIZE, 1.);
    let mut config = hub.snapshot().config;
    config.launcher.show_open_windows = true;
    hub.set_config(config);
    check_windows(&hub)?;
    let cfg = ViewConfig {
        fixture: FixtureProfile::Rich,
        theme: None,
        size: SIZE,
        scale: 1.,
    };
    let mut launcher = LauncherView::open(LauncherPins::List, cfg)?;
    let windows = launcher.compositor.windows.len();
    let (removed, expected) = launcher.navigate(windows)?;
    launcher.compositor.windows.retain(|w| w.id != removed);
    let remaining = launcher.compositor.windows.len();
    launcher
        .hub
        .update_compositor_snapshot(launcher.compositor.clone());
    launcher.refresh()?;
    launcher.check_rows(remaining, 0)?;
    launcher.confirm(removed, expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_preceding_result_rejects_drifted_target_window() {
        let cfg = ViewConfig {
            fixture: FixtureProfile::Rich,
            theme: None,
            size: SIZE,
            scale: 1.,
        };
        let mut launcher = LauncherView::open(LauncherPins::List, cfg).expect("open launcher");
        for ch in "fjord".chars() {
            launcher.key(Key::Text(ch.to_string())).expect("type query");
        }
        launcher.key(Key::Down).expect("move to second row");
        let selected = launcher.selected_window().expect("selected window");
        launcher.target_window = Some(selected + 999);
        let err = launcher
            .remove_preceding_result()
            .expect_err("drifted target must fail");
        assert!(err.to_string().contains("selection drifted"), "{err}");
    }

    #[test]
    fn geometry_consistency_reports_absent_valid_and_corrupted_metadata() {
        let mut comp = build_compositor_snapshot(FixtureProfile::Rich, SIZE, 1.);
        assert_eq!(geometry_consistency(&comp), (None, None));

        comp.outputs[0].exclusive_zones = Some([32, 0, 0, 0]);
        assert_eq!(geometry_consistency(&comp), (None, Some(false)));

        let outer = output_logical_bounds(&comp.outputs[0]);
        comp.outputs[0].usable_bounds_logical = inset_rect(outer, [32, 0, 0, 0]);
        let win_geom = comp.windows[0].geometry;
        comp.windows[0].decoration_insets = Some([28, 2, 2, 2]);
        comp.windows[0].content_bounds_logical = inset_rect(win_geom, [28, 2, 2, 2]);
        assert_eq!(geometry_consistency(&comp), (Some(true), Some(true)));

        let mut bad_usable = comp.clone();
        bad_usable.outputs[0].usable_bounds_logical = Some([0, 0, 1440, 900]);
        assert_eq!(geometry_consistency(&bad_usable), (Some(true), Some(false)));

        let mut bad_content = comp.clone();
        bad_content.windows[0].content_bounds_logical = Some(win_geom);
        assert_eq!(
            geometry_consistency(&bad_content),
            (Some(false), Some(true))
        );

        let mut neg_insets = comp.clone();
        neg_insets.outputs[0].exclusive_zones = Some([-1, 0, 0, 0]);
        neg_insets.windows[0].decoration_insets = Some([0, -2, 0, 0]);
        assert_eq!(
            geometry_consistency(&neg_insets),
            (Some(false), Some(false))
        );

        let mut half_window = comp.clone();
        half_window.windows[0].content_bounds_logical = None;
        assert_eq!(
            geometry_consistency(&half_window),
            (Some(false), Some(true))
        );

        assert_eq!(inset_rect([i32::MAX, 0, 10, 10], [0, 0, 0, 1]), None);
    }

    #[test]
    fn offline_launcher_does_not_synthesize_geometry_metadata() {
        let cfg = ViewConfig {
            fixture: FixtureProfile::Rich,
            theme: None,
            size: SIZE,
            scale: 1.,
        };
        let launcher = LauncherView::open(LauncherPins::List, cfg).expect("open launcher");
        let snap = launcher.state_snapshot();
        assert_eq!(snap.decoration_insets_consistent, None);
        assert_eq!(snap.exclusive_zones_consistent, None);
    }

    #[test]
    fn hit_target_containment_rejects_partially_overflowing_rows() {
        let container = [0.0, 32.0, 1440.0, 868.0];
        assert!(row_targets_contained(
            [Some([100.0, 64.0, 400.0, 40.0])],
            container
        ));
        assert!(!row_targets_contained(
            [Some([1240.0, 64.0, 400.0, 40.0])],
            container
        ));
        assert!(!row_targets_contained(
            [Some([100.0, 20.0, 400.0, 40.0])],
            container
        ));
        assert!(!row_targets_contained(
            [Some([-10.0, 64.0, 400.0, 40.0])],
            container
        ));
        assert!(!row_targets_contained(
            [Some([100.0, 880.0, 400.0, 40.0])],
            container
        ));
        assert!(!row_targets_contained(
            [Some([100.0, 64.0, 0.0, 40.0])],
            container
        ));
        assert!(!row_targets_contained([None], container));
    }
}
