// SPDX-License-Identifier: MIT

mod dispatch;
mod spec;
#[cfg(test)]
mod tests;
mod wire;

use std::os::fd::BorrowedFd;
use std::sync::Arc;

pub use dispatch::{ShellAction, ShellDispatcher};
use kylver_protocol::ipc::broker::panel::PanelTree;
use kylver_protocol::shm_ring::{FrameCommitMeta, PanelGlassSpec};
use kylver_services::{ServiceSlice, ShellSnapshot};
use rune::{Cx, El, KeyEvent, KeyModifierState, Mods, PointerButton, TouchPhase, Tx, WheelEvent};
use serde::{Deserialize, Serialize};
pub use spec::{
    CAPTURE_HUD_SURFACE_ID, CAPTURE_OVERLAY_SURFACE_ID, HDR_POPOVER_SURFACE_ID, OSD_HUD_SURFACE_ID,
    SurfacePlacement, SurfaceSpec, TOOLTIP_SURFACE_ID, bar_edge_span, base_bar_thickness,
};
pub use wire::{
    BarEdge, DpmsMode, KeyboardMode, PanelRole, SurfaceLayer, bar_edge_to_protocol, parse_bar_edge,
};

use crate::overlay_host::LogicalRect;
use crate::panel_runtime::PanelRuntimeError;

pub const DEFAULT_OUTPUT_WIDTH: f32 = 1440.0;
pub const DEFAULT_OUTPUT_HEIGHT: f32 = 900.0;

fn positive_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        fallback
    }
}

fn dimension_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() && value >= 1.0 {
        value
    } else {
        fallback
    }
}

fn output_dimensions((width, height): (f32, f32)) -> (f32, f32) {
    (
        dimension_or(width, DEFAULT_OUTPUT_WIDTH),
        dimension_or(height, DEFAULT_OUTPUT_HEIGHT),
    )
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutputInfo {
    pub global_name: u32,
    pub connector_name: String,
    pub logical_width: f32,
    pub logical_height: f32,
    pub scale: f32,
    pub refresh_mhz: u32,
}

impl OutputInfo {
    #[must_use]
    pub fn new(
        global_name: u32,
        connector_name: impl Into<String>,
        logical_width: f32,
        logical_height: f32,
        scale: f32,
        refresh_mhz: u32,
    ) -> Self {
        let name = connector_name.into();
        let connector_name = if name.trim().is_empty() {
            format!("wl-output-{global_name}")
        } else {
            name
        };
        Self {
            global_name,
            connector_name,
            logical_width: positive_or(logical_width, DEFAULT_OUTPUT_WIDTH),
            logical_height: positive_or(logical_height, DEFAULT_OUTPUT_HEIGHT),
            scale: positive_or(scale, 1.0),
            refresh_mhz,
        }
    }

    #[must_use]
    pub const fn logical_size(&self) -> (f32, f32) {
        (self.logical_width, self.logical_height)
    }

    #[must_use]
    pub fn scale_120(&self) -> u32 {
        let scaled = (self.scale * 120.0).round();
        if scaled.is_finite() && scaled >= 1.0 {
            scaled as u32
        } else {
            120
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum OutputChangeEvent {
    Added(OutputInfo),
    Updated(OutputInfo),
    Removed {
        global_name: u32,
        connector_name: String,
    },
}

#[derive(Clone, Debug)]
pub struct SurfaceContext {
    pub panel_id: String,
    pub snapshot: Arc<ShellSnapshot>,
    pub output: Option<OutputInfo>,
    pub logical_size: (f32, f32),
    pub scale: f32,
    pub visible: bool,
    pub active_popout_owner: Option<String>,
}

impl SurfaceContext {
    #[must_use]
    pub fn new(
        panel_id: impl Into<String>,
        snapshot: Arc<ShellSnapshot>,
        output: Option<OutputInfo>,
        logical_size: (f32, f32),
        scale: f32,
        visible: bool,
    ) -> Self {
        Self {
            panel_id: panel_id.into(),
            snapshot,
            output,
            logical_size,
            scale: positive_or(scale, 1.0),
            visible,
            active_popout_owner: None,
        }
    }

    #[must_use]
    pub fn is_popout_owner(&self, owner_id: &str) -> bool {
        self.active_popout_owner.as_deref() == Some(owner_id)
    }

    #[must_use]
    pub fn output_name(&self) -> Option<&str> {
        self.output.as_ref().map(|o| o.connector_name.as_str())
    }

    #[must_use]
    pub fn output_size(&self) -> (f32, f32) {
        self.output.as_ref().map_or_else(
            || output_dimensions(self.logical_size),
            OutputInfo::logical_size,
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PanelImeState {
    pub enabled: bool,
    pub secure: bool,
    pub cursor_rect: Option<[i32; 4]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PanelBlurRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub corner_radius_px: u32,
}

pub trait PanelDriver: 'static {
    fn observe_next_frame(&mut self, _wl_surface_id: u32) {}

    fn panel_tree(&self, _wl_surface_id: u32, _frame_seq: u32) -> Option<&PanelTree> {
        None
    }

    fn dispatch_verified_control(
        &mut self,
        _target: crate::panel_runtime::ControlTarget,
        _decide: &mut crate::panel_runtime::ControlActionDecider<'_>,
    ) -> Result<bool, kylver_protocol::automation::ErrorCode> {
        Err(kylver_protocol::automation::ErrorCode::Unsupported)
    }

    fn revoke_observation(&mut self) {}

    fn is_protected(&self) -> bool {
        false
    }

    fn sanitized_a11y_tree(&self) -> Option<crate::a11y::SanitizedTree> {
        None
    }

    fn apply_a11y_action(
        &mut self,
        _request: rune::rune_a11y::ActionRequest,
        _keys: &std::collections::HashMap<rune::rune_a11y::NodeId, String>,
    ) -> bool {
        false
    }

    fn spec(&self) -> &SurfaceSpec;

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        &ServiceSlice::ALL
    }

    fn ring_fd(&self) -> BorrowedFd<'_>;

    fn ring_byte_size(&self) -> u32;

    fn take_ring_reattach(&mut self) -> bool;

    fn set_viewport(&mut self, logical_size: (f32, f32), scale: f32);

    fn compact_when_hidden(&mut self) -> bool {
        false
    }

    fn set_visible(&mut self, visible: bool);

    fn is_visible(&self) -> bool;

    fn on_context(&mut self, ctx: &SurfaceContext);

    fn on_pointer_move(&mut self, x: f32, y: f32);

    fn on_pointer_button(&mut self, x: f32, y: f32, button: PointerButton, pressed: bool);

    fn on_pointer_scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32);

    fn on_pointer_wheel(&mut self, event: WheelEvent) {
        self.on_pointer_scroll(event.x, event.y, event.dx, event.dy);
    }

    fn on_pointer_leave(&mut self);

    fn on_keyboard_enter(&mut self);

    fn on_keyboard_leave(&mut self);

    fn on_key(
        &mut self,
        event: KeyEvent,
        pressed: bool,
        repeat: bool,
        dispatcher: &ShellDispatcher,
    ) -> bool;

    fn on_modifiers(&mut self, mods: Mods, mod_state: KeyModifierState);

    fn on_ime_focus(&mut self, _entered: bool) {}

    fn on_ime_preedit(&mut self, _text: Option<String>, _cursor_begin: i32, _cursor_end: i32) {}

    fn on_ime_commit(&mut self, _text: String) {}

    fn on_ime_delete_surrounding(&mut self, _before_length: u32, _after_length: u32) {}

    fn ime_state(&self) -> PanelImeState {
        PanelImeState::default()
    }

    fn on_touch(&mut self, _id: i32, _phase: TouchPhase, _x: f32, _y: f32, _time_ms: u32) {}

    fn on_command(
        &mut self,
        action: &str,
        args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String>;

    fn on_gpu_reset(&mut self);

    fn on_frame_done(&mut self, slot_idx: u32, frame_seq: u32);

    fn needs_frame(&self) -> bool;

    fn require_next_commit(&mut self);

    fn step_frame(
        &mut self,
        dt: f64,
        dispatcher: &ShellDispatcher,
    ) -> Result<Option<FrameCommitMeta>, PanelRuntimeError>;

    fn glass_spec(&self) -> PanelGlassSpec {
        self.spec().glass_spec()
    }

    fn keyboard_mode(&self) -> KeyboardMode {
        self.spec().keyboard_mode
    }

    fn desired_geometry(&self, output_size: (f32, f32), floating: bool) -> LogicalRect {
        self.spec().resolve_geometry(output_size, floating)
    }

    fn desired_exclusive_zone(&self, floating: bool) -> Option<(BarEdge, u32)> {
        self.spec()
            .resolve_exclusive_zone(self.is_visible(), floating)
    }

    fn input_region(&self) -> Option<Vec<LogicalRect>> {
        None
    }

    fn blur_rect(&self) -> Option<PanelBlurRect> {
        None
    }

    fn next_deadline(&self) -> Option<std::time::Instant> {
        None
    }

    fn on_timer(&mut self, _now: std::time::Instant, _dispatcher: &ShellDispatcher) {}

    fn preferred_visibility(&self) -> Option<bool> {
        None
    }

    fn preferred_output_name(&self) -> Option<String> {
        None
    }
}

pub struct ComponentHost {
    pub component: Box<dyn ShellComponent>,
    pub ctx: SurfaceContext,
    pub dispatcher: ShellDispatcher,
}

impl ComponentHost {
    #[must_use]
    pub fn new(
        component: Box<dyn ShellComponent>,
        ctx: SurfaceContext,
        dispatcher: ShellDispatcher,
    ) -> Self {
        Self {
            component,
            ctx,
            dispatcher,
        }
    }

    pub fn dispatch(&self, action: ShellAction) {
        self.dispatcher.dispatch(action);
    }
}

pub trait ShellComponent: 'static {
    fn is_protected(&self) -> bool {
        false
    }

    fn spec(&self) -> SurfaceSpec;

    fn view(&self, ctx: &SurfaceContext, cx: &mut Cx<ComponentHost>) -> El;

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        &ServiceSlice::ALL
    }

    fn on_show(&mut self) {}

    fn on_hide(&mut self) {}

    fn on_context(&mut self, _ctx: &SurfaceContext) {}

    fn on_context_with_tx(&mut self, ctx: &SurfaceContext, _tx: &mut Tx) {
        self.on_context(ctx);
    }

    fn glass_spec(&self, _ctx: &SurfaceContext) -> PanelGlassSpec {
        self.spec().glass_spec()
    }

    fn font_families(&self, _ctx: &SurfaceContext) -> Option<(String, String)> {
        None
    }

    fn on_key(
        &mut self,
        _ctx: &SurfaceContext,
        _key: &KeyEvent,
        _tx: &mut Tx,
        _dispatcher: &ShellDispatcher,
    ) -> bool {
        false
    }

    fn on_command(
        &mut self,
        action: &str,
        _args: &[String],
        _dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        Err(format!(
            "panel `{}` does not handle command `{action}`",
            self.spec().panel_id
        ))
    }

    fn has_custom_input_region(&self) -> bool {
        false
    }

    fn input_region(
        &self,
        _ctx: &SurfaceContext,
        _elements: &[rune::ElementInfo],
    ) -> Option<Vec<LogicalRect>> {
        None
    }

    fn has_custom_blur_rect(&self) -> bool {
        false
    }

    fn blur_rect(
        &self,
        _ctx: &SurfaceContext,
        _elements: &[rune::ElementInfo],
    ) -> Option<PanelBlurRect> {
        None
    }

    fn desired_geometry(
        &self,
        _ctx: &SurfaceContext,
        _output_size: (f32, f32),
        _floating: bool,
    ) -> Option<LogicalRect> {
        None
    }

    fn desired_exclusive_zone(
        &self,
        _ctx: &SurfaceContext,
        _visible: bool,
        _floating: bool,
    ) -> Option<Option<(BarEdge, u32)>> {
        None
    }

    fn next_deadline(&self) -> Option<std::time::Instant> {
        None
    }

    fn on_timer(&mut self, _now: std::time::Instant, _dispatcher: &ShellDispatcher) -> bool {
        false
    }

    fn preferred_visibility(&self) -> Option<bool> {
        None
    }

    fn preferred_output_name(&self) -> Option<&str> {
        None
    }
}
