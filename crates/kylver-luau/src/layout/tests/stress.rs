// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_core::{
    Action, CompositorState, OutputCoreState, OutputId, SpringReconciler, reduce_with_layout,
};

use super::*;

const WINDOWS: u64 = 12;

// The reducer normally recovers from compute errors with the built-in layout.
// Fail at the actual master invocation instead, including on secondary outputs.
struct CheckedMaster<'a>(&'a mut LuauLayoutPlugin);

impl LayoutEngine for CheckedMaster<'_> {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        Ok(self
            .0
            .compute_poses(input)
            .expect("master without fallback"))
    }

    fn on_event(
        &mut self,
        workspace: u32,
        event: &LayoutEvent,
        input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        self.0.on_event(workspace, event, input)
    }
}

struct Desktop {
    plugin: LuauLayoutPlugin,
    state: CompositorState,
    springs: SpringReconciler,
}

impl Desktop {
    fn new() -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts/master");
        let plugin = LuauLayoutPlugin::load_dir_with_budget(&dir, Duration::from_secs(2))
            .expect("load bundled master");
        let mut desktop = Self {
            plugin,
            state: CompositorState::new(Size::new(1920, 1080)),
            springs: SpringReconciler::new(Default::default()),
        };
        for id in 1..=WINDOWS {
            desktop.dispatch(Action::WindowAdded { id: WindowId(id) });
        }
        assert_eq!(desktop.state.active_layout_id(), DEFAULT_MASTER_LAYOUT_ID);
        desktop
    }

    fn dispatch(&mut self, action: Action) {
        let mut master = CheckedMaster(&mut self.plugin);
        let _ = reduce_with_layout(&mut self.state, action, Some(&mut master));
        self.springs.reconcile(&self.state, 1.0 / 60.0);
    }

    fn stress(&mut self, start: u64) {
        let order = self.state.window_order().to_vec();
        for i in start..start + 120 {
            let id = WindowId(1 + i % WINDOWS);
            let transient = WindowId(WINDOWS + i + 1);
            self.dispatch(Action::ResizeMaster { delta: 0.05 });
            self.dispatch(Action::ToggleFloating { id });
            self.dispatch(Action::WindowAdded { id: transient });
            self.dispatch(Action::WindowRemoved { id: transient });
            self.dispatch(Action::ToggleFloating { id });
            self.dispatch(Action::ResizeMaster { delta: -0.05 });
            assert!(self.state.window(transient).is_none());
            assert!(self.springs.visual_pose(transient).is_none());
        }
        assert_eq!(self.state.window_order(), order);
        assert!(self.state.workspace_master_ratios().len() <= 1);
        assert!(self.state.workspace_layouts().len() <= 1);
        assert!(self.plugin.workspace_states.is_empty());
        assert!(self.plugin.pending_snapshots.is_empty());
        for win in self.state.layout_input().windows {
            assert!(!win.floating && win.floating_rect.is_some());
        }
    }

    fn focus_cycle(&mut self) {
        for id in 1..=WINDOWS {
            self.dispatch(Action::FocusNext);
            assert_eq!(self.state.focused_window(), Some(WindowId(id)));
        }
    }

    fn windows(&self) -> Vec<Table> {
        let input = self.state.layout_input();
        let (_, ctx) = self
            .plugin
            .cached_contexts
            .iter()
            .find(|(cached, _)| *cached == input)
            .expect("focus dispatch published current master input");
        ctx.get("windows").expect("window entries")
    }

    fn focus_work(&mut self) -> (usize, usize) {
        let before = self.windows();
        self.dispatch(Action::FocusNext);
        let after = self.windows();
        let mut entries = 0;
        let mut rects = 0;
        for (old, new) in before.iter().zip(&after) {
            let id = new.get::<u64>("id").expect("id");
            assert_eq!(new.get::<bool>("focused").expect("focus"), id == 1);
            assert_eq!(
                old.get::<bool>("focused").expect("old focus"),
                id == WINDOWS
            );
            entries += usize::from(old != new);
            let rect = |entry: &Table| entry.get::<Option<Table>>("floating_rect").expect("rect");
            rects += usize::from(rect(old) != rect(new));
        }
        (entries, rects)
    }

    fn measure(&mut self) -> (usize, usize) {
        self.dispatch(Action::FocusWindow {
            id: WindowId(WINDOWS),
        });
        for _ in 0..10 {
            self.focus_cycle();
        }
        let mut samples = [Duration::ZERO; 7];
        for sample in &mut samples {
            let start = Instant::now();
            for _ in 0..20 {
                self.focus_cycle();
            }
            *sample = start.elapsed();
        }
        samples.sort_unstable();
        // Sample with normal GC first. Only pause collection for the separate allocation
        // diagnostic; timings and allocator page counts are never equality assertions.
        let raw = self.plugin.lua.used_memory();
        self.plugin.lua.gc_collect().expect("collect");
        let live = self.plugin.lua.used_memory();
        assert!(raw < 4 * 1024 * 1024);
        assert!(live < 2 * 1024 * 1024);
        self.plugin.lua.gc_stop();
        for _ in 0..20 {
            self.focus_cycle();
        }
        self.plugin.lua.gc_restart();
        let allocated = self.plugin.lua.used_memory().saturating_sub(live);
        let work = self.focus_work();
        eprintln!(
            "240 focus median={:?} raw={raw} live={live} allocated/240={allocated} tables={work:?}",
            samples[3]
        );
        work
    }
}

fn checked_context(plugin: &mut LuauLayoutPlugin, input: &LayoutInput) -> Table {
    let poses = plugin
        .compute_poses(input)
        .expect("master without fallback");
    assert_eq!(poses.len(), input.windows.len());
    assert!(input.windows.iter().all(|w| poses.contains_key(&w.id)));
    let (cached, ctx) = plugin.cached_contexts.back().expect("master input");
    assert_eq!(cached, input);
    ctx.clone()
}

#[test]
fn workspace_contexts_evict_least_recently_used_and_release_the_vm() {
    let Desktop {
        mut plugin, state, ..
    } = Desktop::new();
    let weak = plugin.lua.weak();
    let mut input = state.layout_input();
    let first = checked_context(&mut plugin, &input);
    input.workspace = 2;
    let second = checked_context(&mut plugin, &input);
    let limit = context::MAX_CACHED_CONTEXTS;
    for workspace in 3..=limit as u32 {
        input.workspace = workspace;
        checked_context(&mut plugin, &input);
    }
    input.workspace = 1;
    assert_eq!(first, checked_context(&mut plugin, &input));
    input.workspace = limit as u32 + 1;
    let latest = checked_context(&mut plugin, &input);
    assert_eq!(plugin.cached_contexts.len(), limit);
    assert!(!plugin.cached_contexts.iter().any(|(_, ctx)| *ctx == second));
    input.workspace = 1;
    assert_eq!(first, checked_context(&mut plugin, &input));
    plugin.drop_workspace(0);
    assert_eq!(plugin.cached_contexts.len(), limit - 1);
    assert_ne!(first, checked_context(&mut plugin, &input));
    input.workspace = limit as u32 + 1;
    assert_eq!(latest, checked_context(&mut plugin, &input));
    drop(plugin);
    assert!(weak.try_upgrade().is_none());
}

fn assert_snapshot(ctx: &Table, input: &LayoutInput) {
    let entries: Vec<Table> = ctx.get("windows").expect("windows");
    assert_eq!(entries.len(), input.windows.len());
    for (idx, (entry, win)) in entries.iter().zip(&input.windows).enumerate() {
        assert_eq!(entry.get::<u64>("id").expect("id"), win.id.0);
        assert_eq!(entry.get::<usize>("order").expect("order"), idx + 1);
        assert_eq!(entry.get::<i32>("min_width").expect("min"), win.min_width);
        assert_eq!(entry.get::<i32>("max_height").expect("max"), win.max_height);
        let size: Table = entry.get("committed").expect("committed");
        assert_eq!(
            size.get::<i32>("width").expect("width"),
            win.committed_size.width
        );
        let rect: Option<Table> = entry.get("floating_rect").expect("bounds");
        assert_eq!(
            rect.map(|r| r.get::<f32>("x").expect("x")),
            win.floating_rect.map(|r| r.x)
        );
    }
}

#[test]
fn retained_master_snapshots_survive_reorder_removal_hint_and_bounds_changes() {
    let Desktop {
        mut plugin, state, ..
    } = Desktop::new();
    let mut input = state.layout_input();
    input.windows[0].floating_rect = Some(Rect::new(93.0, 10.0, 400.0, 300.0));
    let mut retained = Vec::new();
    let mut capture = |input: &LayoutInput| {
        let ctx = checked_context(&mut plugin, input);
        assert_snapshot(&ctx, input);
        retained.push((ctx, input.clone()));
    };
    capture(&input);
    input.windows.swap(0, 2);
    capture(&input);
    input.windows.remove(1);
    capture(&input);
    input.windows[1].min_width = 300;
    input.windows[1].max_height = 450;
    capture(&input);
    input.windows[1].committed_size = Size::new(435, 321);
    capture(&input);
    input.windows[1].floating_rect = None;
    capture(&input);
    for (ctx, snapshot) in retained {
        assert_snapshot(&ctx, &snapshot);
    }
}

#[test]
fn master_focus_after_layout_stress_on_two_independent_outputs() {
    let mut desk = Desktop::new();
    let mut second = OutputCoreState::default_primary(Size::new(1280, 720));
    second.id = OutputId(2);
    second.name = "output-2".into();
    second.logical_rect.x = 1920.0;
    second.active_workspace = 2;
    desk.dispatch(Action::OutputAdded(second));
    desk.dispatch(Action::FocusOutput { id: OutputId(2) });
    for id in 1000..1004 {
        desk.dispatch(Action::WindowAddedOnWorkspace {
            id: WindowId(id),
            workspace: 2,
        });
    }
    desk.dispatch(Action::FocusOutput { id: OutputId(1) });
    assert_eq!(desk.state.active_workspaces().len(), 2);
    assert_eq!(desk.state.window_order().len(), WINDOWS as usize + 4);
    let secondary = desk
        .state
        .layout_input_for_key(kylver_core::WorkspaceKey::new(OutputId(2), 2));
    assert_eq!(secondary.windows.len(), 4);
    assert_eq!(secondary.layout_id, DEFAULT_MASTER_LAYOUT_ID);
    let retained = checked_context(&mut desk.plugin, &secondary);
    let fresh = desk.measure();
    desk.stress(0);
    let stressed = desk.measure();
    assert_eq!(stressed, (2, 0));
    assert_eq!(fresh, stressed);
    assert_eq!(desk.plugin.cached_contexts.len(), 2);
    assert_eq!(
        desk.state
            .layout_input_for_key(kylver_core::WorkspaceKey::new(OutputId(2), 2)),
        secondary
    );
    assert_eq!(retained, checked_context(&mut desk.plugin, &secondary));
}

#[test]
fn master_focus_after_layout_stress() {
    let mut desktop = Desktop::new();
    assert_eq!(desktop.state.window_order().len(), WINDOWS as usize);
    let fresh = desktop.measure();
    let mut stressed = Vec::new();
    for round in 0..3 {
        desktop.stress(round * 120);
        stressed.push(desktop.measure());
    }
    assert_eq!(stressed, [fresh; 3]);
    assert_eq!(
        fresh,
        (2, 0),
        "only old and new focus entries should change"
    );
}

#[test]
fn master_reuses_saved_bounds_without_freezing_focus_or_geometry() {
    let mut desk = Desktop::new();
    let (a, b) = (WindowId(1), WindowId(2));
    desk.dispatch(Action::ToggleFloating { id: a });
    desk.dispatch(Action::ToggleFloating { id: b });
    desk.dispatch(Action::FocusWindow { id: a });
    let poses = desk
        .plugin
        .compute_poses(&desk.state.layout_input())
        .expect("master");
    assert!(poses[&a].z_index > poses[&b].z_index);
    let rect = Rect::new(110.0, 150.0, 420.0, 360.0);
    desk.dispatch(Action::UpdateFloatingRect { id: a, rect });
    desk.dispatch(Action::FocusWindow { id: b });
    let poses = desk
        .plugin
        .compute_poses(&desk.state.layout_input())
        .expect("master");
    assert!(poses[&a].z_index < poses[&b].z_index);
    assert_eq!(poses[&a].rect, rect);
}
