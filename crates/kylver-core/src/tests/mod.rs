use std::collections::BTreeMap;

use super::*;
use crate::reducer::spatial::find_window_in_direction;
use crate::state::{
    DRAG_ACTIVE_Z, FLOATING_BASE_Z, FULLSCREEN_Z, MAXIMIZED_TILED_Z, MIN_FLOATING_VISIBLE_X,
    MIN_FLOATING_VISIBLE_Y,
};

mod focus_workspace;
mod fullscreen;
mod grab_floating;
mod grab_tiled;
mod layout_engine;
mod maximize;
mod multi_output;
mod overview_basic;
mod overview_decorations;
mod overview_global;
mod session_lock;
mod stash;
mod tiling;

#[derive(Default)]
struct MockStatefulLayout {
    events: Vec<(u32, LayoutEvent)>,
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
        _input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        self.events.push((workspace, event.clone()));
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

fn make_output(id: u32, name: &str, x: f32, y: f32, w: f32, h: f32, ws: u32) -> OutputCoreState {
    OutputCoreState {
        id: OutputId(id),
        name: name.to_owned(),
        logical_rect: Rect::new(x, y, w, h),
        scale_120: 120,
        transform: 0,
        insets: OutputInsets::default(),
        active_workspace: ws,
        prev_workspace: ws,
        mirror_of: None,
        enabled: true,
    }
}
