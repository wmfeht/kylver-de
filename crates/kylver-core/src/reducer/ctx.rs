// SPDX-License-Identifier: MIT

//! Shared mutable context threaded through pure reducer domain handlers.

use crate::effect::Effect;
use crate::geometry::WindowId;
use crate::layout_engine::LayoutEngine;
use crate::state::CompositorState;

/// Mutable accumulator passed to domain-specific reducer handlers during a single
/// [`crate::reduce_with_layout`] step.
pub(crate) struct ReduceCtx<'a, 'b> {
    pub(crate) state: &'a mut CompositorState,
    pub(crate) layout: &'a mut Option<&'b mut dyn LayoutEngine>,
    pub(crate) effects: Vec<Effect>,
    pub(crate) layout_dirty: bool,
    pub(crate) configure_dirty: bool,
    pub(crate) force_focus_event: bool,
    pub(crate) check_obstructing_visibility: bool,
    pub(crate) preserve_obstructing: bool,
    pub(crate) prev_focus: Option<WindowId>,
}

impl<'a, 'b> ReduceCtx<'a, 'b> {
    pub(crate) fn new(
        state: &'a mut CompositorState,
        layout: &'a mut Option<&'b mut dyn LayoutEngine>,
    ) -> Self {
        let prev_focus = state.focused;
        Self {
            state,
            layout,
            effects: Vec::new(),
            layout_dirty: false,
            configure_dirty: false,
            force_focus_event: false,
            check_obstructing_visibility: false,
            preserve_obstructing: false,
            prev_focus,
        }
    }
}
