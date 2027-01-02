// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use super::*;
use crate::reducer::spatial::find_window_in_direction;
use crate::state::{
    DRAG_ACTIVE_Z, FLOATING_BASE_Z, FULLSCREEN_Z, MAXIMIZED_TILED_Z, MIN_FLOATING_VISIBLE_X,
    MIN_FLOATING_VISIBLE_Y,
};

mod focus_history;
mod focus_workspace;
mod fullscreen;
mod grab_floating;
mod grab_fullscreen;
mod grab_tiled;
mod hotplug_focus;
mod input_actions;
mod layout_engine;
mod maximize;
mod maximize_focus;
mod minimize;
mod multi_output;
mod output_floating;
mod output_grabs;
mod overview_apps;
mod overview_basic;
mod overview_decorations;
mod overview_filter;
mod overview_global;
mod overview_guards;
mod overview_launch_recovery;
mod overview_layout;
mod overview_navigation;
mod overview_secondary_launch;
mod overview_selection;
mod overview_stash;
mod per_monitor_workspaces;
mod power;
mod power_overrides;
mod resize_edges;
mod session_lock;
mod size_hints;
mod spatial_navigation;
mod stash;
mod stash_restore;
mod tile_preview;
mod tiling;

fn window_sizes<const N: usize>(state: &CompositorState, ids: [WindowId; N]) -> [(f32, f32); N] {
    ids.map(|id| {
        let rect = state.window(id).expect("window").desired_pose.rect;
        (rect.width, rect.height)
    })
}

fn metadata(id: WindowId, app_id: &str, title: &str) -> Action {
    Action::WindowMetadataChanged {
        id,
        app_id: app_id.to_owned(),
        title: title.to_owned(),
    }
}

fn maximize_window(state: &mut CompositorState, id: WindowId) -> Vec<Effect> {
    reduce(
        state,
        Action::SetMaximized {
            id,
            maximized: true,
        },
    )
}

fn drag_edge(state: &mut CompositorState, window: WindowId, pointer: (f32, f32), to: (f32, f32)) {
    let _ = reduce(
        state,
        Action::BeginResize {
            window,
            pointer,
            edges: None,
        },
    );
    let _ = reduce(state, Action::UpdateGrab { pointer: to });
    let _ = reduce(state, Action::EndGrab);
}

fn assert_point(actual: (f32, f32), expected: (f32, f32)) {
    assert!(
        (actual.0 - expected.0).abs() < 0.01 && (actual.1 - expected.1).abs() < 0.01,
        "{actual:?} != {expected:?}"
    );
}

#[track_caller]
fn assert_no_configure(effects: &[Effect]) {
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::ConfigureWindow { .. })),
        "unexpected window reconfiguration: {effects:?}"
    );
}

fn add_windows<const N: usize>(state: &mut CompositorState) -> [WindowId; N] {
    std::array::from_fn(|_| {
        let id = state.allocate_window_id();
        let _ = reduce(state, Action::WindowAdded { id });
        id
    })
}

fn desktop<const N: usize>(size: Size) -> (CompositorState, [WindowId; N]) {
    let mut state = CompositorState::new(size);
    let ids = add_windows(&mut state);
    (state, ids)
}

fn select_in_overview(
    state: &mut CompositorState,
    id: WindowId,
    mode: CloseOverviewMode,
) -> Vec<Effect> {
    let _ = reduce(state, Action::OpenOverview);
    assert!(
        state.overview().items.contains(&id),
        "missing overview item {id:?}"
    );
    let _ = reduce(state, Action::OverviewSelectWindow(id));
    reduce(state, Action::CloseOverview { mode })
}

type EventHandler = Box<dyn Fn(&LayoutEvent, &LayoutInput) -> LayoutEffects>;

#[derive(Default)]
struct MockStatefulLayout {
    events: Vec<(u32, LayoutEvent)>,
    event_handler: Option<EventHandler>,
    commands: Vec<(u32, String, BTreeMap<String, LayoutValue>)>,
    next_effects: Option<LayoutEffects>,
    custom_overview_order: Option<Vec<WindowId>>,
}

impl LayoutEngine for MockStatefulLayout {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        MasterFallbackLayout.compute(input)
    }

    fn on_event(
        &mut self,
        workspace: u32,
        event: &LayoutEvent,
        input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        self.events.push((workspace, event.clone()));
        if let Some(handler) = &self.event_handler {
            return Ok(handler(event, input));
        }
        Ok(self.next_effects.take().unwrap_or_default())
    }

    fn on_command(
        &mut self,
        workspace: u32,
        command: &str,
        args: &BTreeMap<String, LayoutValue>,
        _input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        self.commands
            .push((workspace, command.to_owned(), args.clone()));
        Ok(self.next_effects.take().unwrap_or_default())
    }

    fn overview_order(&mut self, _workspace: u32, _input: &LayoutInput) -> Option<Vec<WindowId>> {
        self.custom_overview_order.clone()
    }
}

fn make_output(id: u32, name: &str, logical_rect: Rect, ws: u32) -> OutputCoreState {
    OutputCoreState {
        id: OutputId(id),
        name: name.to_owned(),
        logical_rect,
        scale_120: 120,
        transform: 0,
        insets: OutputInsets::default(),
        active_workspace: ws,
        prev_workspace: ws,
        mirror_of: None,
        enabled: true,
    }
}
