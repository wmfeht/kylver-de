// SPDX-License-Identifier: MIT

use kylver_shell_core::{
    BarAnchorRegistry, BarEdge, BarSection, LUAU_PANEL_SURFACE_ID, LogicalRect, PopupCardSpec,
};

mod button;
mod panel;
mod registry;
mod summary;

pub use button::{OverflowButtonCtx, render_overflow_button};
pub use panel::{
    OverflowActivateCtx, OverflowKeyCtx, OverflowPanelCtx, activate_overflow_menu_item,
    handle_overflow_panel_key, render_overflow_panel,
};
pub use registry::{
    BarOverflowRegistry, OverflowActionKind, OverflowItem, OverflowMenuEffect, OverflowMenuInput,
    OverflowMenuState, reduce_overflow_menu,
};
pub use summary::{OverflowItemContext, overflow_item_from_node};

pub const BAR_OVERFLOW_OWNER_ID: &str = "kylver.bar-overflow";
pub const BAR_OVERFLOW_BUTTON_KEY: &str = "bar-overflow-btn";

#[derive(Clone)]
pub(super) struct OverflowTarget {
    pub(super) monitor_name: String,
    pub(super) monitor_gid: Option<u32>,
    pub(super) output_size: (f32, f32),
    pub(super) bar_edge: BarEdge,
    pub(super) bar_thickness: f32,
}

impl OverflowTarget {
    pub(super) fn card_spec(
        &self,
        owner_id: &str,
        (size, clearance): ((f32, f32), f32),
        anchors: &BarAnchorRegistry,
    ) -> PopupCardSpec {
        let anchor_rect = anchors
            .get(
                Some(&self.monitor_name),
                self.monitor_gid,
                BAR_OVERFLOW_OWNER_ID,
            )
            .map_or_else(LogicalRect::default, |entry| entry.rect);
        PopupCardSpec {
            owner_id: owner_id.to_owned(),
            panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
            section: BarSection::Right,
            anchor_rect,
            size,
            max_height: None,
            bar_edge: self.bar_edge,
            bar_thickness: clearance,
            gaps_out: 8.0,
            monitor_size: self.output_size,
            monitor_global_id: self.monitor_gid,
            outside_click_dismiss: true,
        }
    }
}
