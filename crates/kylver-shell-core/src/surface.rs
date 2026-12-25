// SPDX-License-Identifier: MIT

//! Declarative shell panel specs, reactive [`SurfaceContext`], [`ShellAction`] dispatch,
//! [`ShellComponent`], and [`PanelDriver`] abstractions for `kylver_shell_v1`.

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
    CAPTURE_HUD_SURFACE_ID, CAPTURE_OVERLAY_SURFACE_ID, HDR_POPOVER_SURFACE_ID, SurfacePlacement,
    SurfaceSpec, TOOLTIP_SURFACE_ID, bar_edge_span, base_bar_thickness,
};
pub use wire::{
    BarEdge, DpmsMode, KeyboardMode, PanelRole, SurfaceLayer, bar_edge_to_protocol, parse_bar_edge,
};

use crate::overlay_host::LogicalRect;
use crate::panel_runtime::PanelRuntimeError;

/// Default logical output width used before the first `wl_output` / `configure` event arrives.
pub const DEFAULT_OUTPUT_WIDTH: f32 = 1440.0;
/// Default logical output height used before the first `wl_output` / `configure` event arrives.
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

/// Live Wayland output descriptor tracked from `wl_output` globals and panel `configure` events.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutputInfo {
    /// Wayland registry global name for this `wl_output`.
    pub global_name: u32,
    /// Connector name reported by the compositor (e.g. `"DP-1"`, `"eDP-1"`).
    pub connector_name: String,
    /// Logical output width in Wayland points (accounting for scale and 90°/270° transforms).
    pub logical_width: f32,
    /// Logical output height in Wayland points (accounting for scale and 90°/270° transforms).
    pub logical_height: f32,
    /// Effective output scale factor (integer or fractional, always `> 0.0`).
    pub scale: f32,
    /// Refresh rate in millihertz (e.g. `120_000` for 120 Hz), or `0` if unknown.
    pub refresh_mhz: u32,
}

impl OutputInfo {
    /// Creates an [`OutputInfo`] with normalized finite dimensions and scale.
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

    /// Returns the output's logical `(width, height)` in points.
    #[must_use]
    pub const fn logical_size(&self) -> (f32, f32) {
        (self.logical_width, self.logical_height)
    }

    /// Returns the output's scale factor encoded in Wayland `1/120` fractional units.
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

/// Lifecycle notification emitted whenever the Wayland `wl_output` topology changes.
#[derive(Clone, Debug, PartialEq)]
pub enum OutputChangeEvent {
    /// A new Wayland output became available.
    Added(OutputInfo),
    /// An existing Wayland output changed geometry, scale, transform, or name.
    Updated(OutputInfo),
    /// A Wayland output was removed by the compositor.
    Removed {
        /// Registry global name of the removed output.
        global_name: u32,
        /// Connector name of the removed output.
        connector_name: String,
    },
}

/// Immutable reactive state snapshot and geometry context delivered to a shell panel.
#[derive(Clone, Debug)]
pub struct SurfaceContext {
    /// Stable panel identifier.
    pub panel_id: String,
    /// Shared immutable snapshot of all reactive shell services.
    pub snapshot: Arc<ShellSnapshot>,
    /// Assigned Wayland output info, if bound to a specific output.
    pub output: Option<OutputInfo>,
    /// Current logical panel viewport `(width, height)` in points.
    pub logical_size: (f32, f32),
    /// Active fractional or integer output scale factor.
    pub scale: f32,
    /// Whether this panel is currently visible.
    pub visible: bool,
    /// Identifier of the bar widget currently owning an active popup/panel, if any.
    pub active_popout_owner: Option<String>,
}

impl SurfaceContext {
    /// Creates a new [`SurfaceContext`] for `panel_id`.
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

    /// Returns `true` if `owner_id` currently owns an open popup or panel.
    #[must_use]
    pub fn is_popout_owner(&self, owner_id: &str) -> bool {
        self.active_popout_owner.as_deref() == Some(owner_id)
    }

    /// Returns the connector name of this panel's assigned output, if known.
    #[must_use]
    pub fn output_name(&self) -> Option<&str> {
        self.output.as_ref().map(|o| o.connector_name.as_str())
    }

    /// Returns the assigned output's logical `(width, height)`, falling back to the panel's own
    /// logical size or default monitor dimensions.
    #[must_use]
    pub fn output_size(&self) -> (f32, f32) {
        self.output.as_ref().map_or_else(
            || output_dimensions(self.logical_size),
            OutputInfo::logical_size,
        )
    }
}

/// Snapshot of a panel's active text-input (IME) eligibility, password security hint, and
/// surface-local caret rectangle.
///
/// Reported by [`PanelDriver::ime_state`] after each frame step so [`crate::ShellHost`] can
/// synchronize `zwp_text_input_v3` (`enable`/`disable`, `set_content_type`, and
/// `set_cursor_rectangle`) without sending redundant commits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PanelImeState {
    /// `true` when an editable text input (normal or secure) or `El::ime_cursor` holds focus.
    pub enabled: bool,
    /// `true` when the focused text input is a password or secret field
    /// (`ContentHint::SensitiveData` + `ContentPurpose::Password`).
    pub secure: bool,
    /// Surface-local logical caret rectangle `[x, y, width, height]` for candidate window
    /// placement, if known.
    pub cursor_rect: Option<[i32; 4]>,
}

/// Panel-local logical rectangle and corner radius passed to `kylver_shell_panel_v1.set_blur_rect`
/// (`v7`) to confine frosted-glass blur and drop shadow to a card inside a fullscreen overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PanelBlurRect {
    /// Left offset from the panel origin in logical pixels.
    pub x: i32,
    /// Top offset from the panel origin in logical pixels.
    pub y: i32,
    /// Rectangle width in logical pixels (`0` clears the custom blur rect).
    pub width: u32,
    /// Rectangle height in logical pixels (`0` clears the custom blur rect).
    pub height: u32,
    /// Corner radius in logical pixels.
    pub corner_radius_px: u32,
}

/// Object-safe runtime driver hosted by [`crate::ShellHost`] for each mounted shell panel.
///
/// Implemented automatically by [`crate::RunePanelComponent`] (for stateful concrete Rune
/// state types `S`) and [`crate::ComponentPanelDriver`] (for [`ShellComponent`] trait objects).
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

    /// Returns this panel's declarative [`SurfaceSpec`].
    fn spec(&self) -> &SurfaceSpec;

    /// Returns the reactive [`ServiceSlice`] domains that wake this panel on update.
    fn interested_slices(&self) -> &'static [ServiceSlice] {
        &ServiceSlice::ALL
    }

    /// Returns a borrowed `memfd` file descriptor for `kylver_shell_panel_v1.attach_ring`.
    fn ring_fd(&self) -> BorrowedFd<'_>;

    /// Returns the total byte length of the active `memfd` ring.
    fn ring_byte_size(&self) -> u32;

    /// Returns `true` (and resets the flag) if the backing `memfd` ring was recreated (e.g. grew
    /// to hold more instances) and must be re-attached via `attach_ring`.
    fn take_ring_reattach(&mut self) -> bool;

    /// Updates the panel's logical viewport `(width, height)` and fractional/integer scale.
    fn set_viewport(&mut self, logical_size: (f32, f32), scale: f32);

    /// Shrinks transient ring and instance buffers while hidden, returning `true` if memory was
    /// released or the ring needs re-attachment.
    fn compact_when_hidden(&mut self) -> bool {
        false
    }

    /// Updates panel visibility and invokes component show/hide hooks when visibility changes.
    fn set_visible(&mut self, visible: bool);

    /// Returns `true` when this panel is currently visible.
    fn is_visible(&self) -> bool;

    /// Applies an updated reactive [`SurfaceContext`].
    fn on_context(&mut self, ctx: &SurfaceContext);

    /// Forwards a panel-local pointer motion event into the CPU-only Rune runtime.
    fn on_pointer_move(&mut self, x: f32, y: f32);

    /// Forwards a panel-local pointer button press/release into the CPU-only Rune runtime.
    fn on_pointer_button(&mut self, x: f32, y: f32, button: PointerButton, pressed: bool);

    /// Forwards a panel-local scroll delta `(dx, dy)` (Rune sign convention) into the runtime.
    fn on_pointer_scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32);

    fn on_pointer_wheel(&mut self, event: WheelEvent) {
        self.on_pointer_scroll(event.x, event.y, event.dx, event.dy);
    }

    /// Notifies the runtime that the pointer left this panel surface.
    fn on_pointer_leave(&mut self);

    /// Notifies the runtime that this panel gained Wayland keyboard focus.
    fn on_keyboard_enter(&mut self);

    /// Notifies the runtime that this panel lost Wayland keyboard focus.
    fn on_keyboard_leave(&mut self);

    /// Forwards a translated keyboard press, auto-repeat, or release event.
    fn on_key(
        &mut self,
        event: KeyEvent,
        pressed: bool,
        repeat: bool,
        dispatcher: &ShellDispatcher,
    ) -> bool;

    /// Updates active keyboard modifiers and lock state.
    fn on_modifiers(&mut self, mods: Mods, mod_state: KeyModifierState);

    /// Notifies the runtime that Wayland `zwp_text_input_v3` IME focus entered (`true`) or left
    /// (`false`) this panel surface.
    fn on_ime_focus(&mut self, _entered: bool) {}

    /// Delivers a committed `zwp_text_input_v3` preedit composition string and byte cursor range
    /// (`cursor_begin`, `cursor_end`; negative hides the cursor).
    fn on_ime_preedit(&mut self, _text: Option<String>, _cursor_begin: i32, _cursor_end: i32) {}

    /// Delivers committed `zwp_text_input_v3` text into the focused text input.
    fn on_ime_commit(&mut self, _text: String) {}

    /// Requests deletion of `before_length` bytes before and `after_length` bytes after the caret
    /// during a `zwp_text_input_v3.done` transaction.
    fn on_ime_delete_surrounding(&mut self, _before_length: u32, _after_length: u32) {}

    /// Returns this panel's active [`PanelImeState`] for `zwp_text_input_v3` synchronization.
    fn ime_state(&self) -> PanelImeState {
        PanelImeState::default()
    }

    /// Forwards a panel-local `wl_touch` event (`id`, `phase`, `(x, y)`, `time_ms`) into the
    /// runtime.
    fn on_touch(&mut self, _id: i32, _phase: TouchPhase, _x: f32, _y: f32, _time_ms: u32) {}

    /// Handles a relayed `launcher_command`, `bar_command`, or `shell_command` IPC action.
    ///
    /// # Errors
    /// Returns a human-readable error message sent back via `shell_reply`.
    fn on_command(
        &mut self,
        action: &str,
        args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String>;

    /// Invalidates cached atlas tracking after a compositor `gpu_reset` so the next commit uploads
    /// all live `R8` glyph atlas rows (`0..max_seen_row`).
    fn on_gpu_reset(&mut self);

    /// Acknowledges compositor completion of `(slot_idx, frame_seq)`.
    fn on_frame_done(&mut self, slot_idx: u32, frame_seq: u32);

    /// Returns `true` when this panel is dirty, animating, or needs an atlas resync.
    fn needs_frame(&self) -> bool;

    /// Steps Rune by `dt` seconds when needed, writes 128-byte instances and dirty `R8` atlas rows
    /// into the alternating `memfd` ring slot, drains queued component actions, and returns
    /// `Ok(Some(meta))` when a new frame should be committed (or `Ok(None)` when idle).
    ///
    /// # Errors
    /// Returns [`PanelRuntimeError`] if `memfd` ring I/O or allocation fails.
    fn step_frame(
        &mut self,
        dt: f64,
        dispatcher: &ShellDispatcher,
    ) -> Result<Option<FrameCommitMeta>, PanelRuntimeError>;

    /// Returns the panel's current [`PanelGlassSpec`] (may vary dynamically with theme/config).
    fn glass_spec(&self) -> PanelGlassSpec {
        self.spec().glass_spec()
    }

    /// Returns the panel's current [`KeyboardMode`].
    fn keyboard_mode(&self) -> KeyboardMode {
        self.spec().keyboard_mode
    }

    /// Computes this panel's desired output-local logical rectangle on `output_size`.
    fn desired_geometry(&self, output_size: (f32, f32), floating: bool) -> LogicalRect {
        self.spec().resolve_geometry(output_size, floating)
    }

    /// Returns the visible panel's reservation `(edge, size_px)`, including a floating
    /// bar's outer margin. Pass `false` for the bar thickness alone.
    fn desired_exclusive_zone(&self, floating: bool) -> Option<(BarEdge, u32)> {
        self.spec()
            .resolve_exclusive_zone(self.is_visible(), floating)
    }

    /// Returns this panel's explicit `wl_surface` input region in surface-local logical
    /// coordinates (`None` = entire panel geometry accepts input; `Some(vec![])` = full
    /// click-through; `Some(rects)` = union of interactive rectangles).
    fn input_region(&self) -> Option<Vec<LogicalRect>> {
        None
    }

    /// Returns this panel's custom frosted-glass blur rectangle in panel-local logical
    /// coordinates (`None` clears any custom rect on `kylver_shell_panel_v1` v7+).
    fn blur_rect(&self) -> Option<PanelBlurRect> {
        None
    }
}

/// Rune state container hosted inside [`crate::ComponentPanelDriver`] for [`ShellComponent`]
/// implementations.
pub struct ComponentHost {
    /// Mounted shell component.
    pub component: Box<dyn ShellComponent>,
    /// Latest reactive surface context.
    pub ctx: SurfaceContext,
    /// Action dispatcher back to [`crate::ShellHost`].
    pub dispatcher: ShellDispatcher,
}

impl ComponentHost {
    /// Creates a new [`ComponentHost`].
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

    /// Emits a [`ShellAction`] through the host dispatcher.
    pub fn dispatch(&self, action: ShellAction) {
        self.dispatcher.dispatch(action);
    }
}

/// Modular desktop shell component rendered through a shared [`ComponentHost`] Rune state.
///
/// For components that benefit from owning a dedicated concrete Rune state type `S` (such as a
/// text-input-heavy launcher or rich status bar), see [`crate::RunePanelComponent`].
pub trait ShellComponent: 'static {
    fn protected_primary_button(&mut self, _key: Option<&str>, _pressed: bool) {}

    fn is_protected(&self) -> bool {
        false
    }

    /// Declares this component's panel role, layer, placement, and glass defaults.
    fn spec(&self) -> SurfaceSpec;

    /// Renders this component's Rune element tree from the latest [`SurfaceContext`].
    fn view(&self, ctx: &SurfaceContext, cx: &mut Cx<ComponentHost>) -> El;

    /// Returns the reactive [`ServiceSlice`] domains this component subscribes to.
    fn interested_slices(&self) -> &'static [ServiceSlice] {
        &ServiceSlice::ALL
    }

    /// Optional lifecycle hook invoked when this panel is shown.
    fn on_show(&mut self) {}

    /// Optional lifecycle hook invoked when this panel is hidden.
    fn on_hide(&mut self) {}

    /// Optional lifecycle hook invoked whenever the host pushes an initial or updated
    /// [`SurfaceContext`] to this component (even while hidden).
    fn on_context(&mut self, _ctx: &SurfaceContext) {}

    /// Optional lifecycle hook invoked with [`rune::Tx`] whenever the host pushes an updated
    /// [`SurfaceContext`] to this component. Defaults to calling [`Self::on_context`].
    fn on_context_with_tx(&mut self, ctx: &SurfaceContext, _tx: &mut Tx) {
        self.on_context(ctx);
    }

    /// Returns this component's dynamic [`PanelGlassSpec`] for `ctx`.
    ///
    /// Defaults to [`Self::spec`]'s static glass metadata; components inheriting theme
    /// transparency and frosted-glass tokens should override this method.
    fn glass_spec(&self, _ctx: &SurfaceContext) -> PanelGlassSpec {
        self.spec().glass_spec()
    }

    /// Optional `(sans, mono)` CSS font-family stack applied to the component's [`rune::Runtime`]
    /// on initialization and whenever theme typography updates.
    fn font_families(&self, _ctx: &SurfaceContext) -> Option<(String, String)> {
        None
    }

    /// Optional keyboard handler for focusable panels (`KeyboardMode::OnDemand` / `Exclusive`).
    fn on_key(
        &mut self,
        _ctx: &SurfaceContext,
        _key: &KeyEvent,
        _tx: &mut Tx,
        _dispatcher: &ShellDispatcher,
    ) -> bool {
        false
    }

    /// Optional IPC command handler (`kylverctl shell dispatch <panel_id> <action> [args...]`).
    ///
    /// # Errors
    /// Returns a human-readable error message when `action` is unsupported or invalid.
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

    /// Returns `true` when this component supplies an explicit `wl_surface` input region via
    /// [`Self::input_region`]. Defaults to `false` so standard panels skip element-tree inspection
    /// on frame commits.
    fn has_custom_input_region(&self) -> bool {
        false
    }

    /// Computes an explicit `wl_surface` input region in surface-local logical coordinates from
    /// the latest laid-out Rune `elements`.
    ///
    /// Return `None` to accept input across the full panel geometry (Wayland default),
    /// `Some(vec![])` for complete pass-through, or `Some(rects)` for bounded interactive regions.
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

    /// Computes live output-local surface geometry for `output_size` and `floating` mode.
    ///
    /// Defaults to `None` so standard components fall back to `self.spec().resolve_rect(...)`.
    fn desired_geometry(
        &self,
        _ctx: &SurfaceContext,
        _output_size: (f32, f32),
        _floating: bool,
    ) -> Option<LogicalRect> {
        None
    }

    /// Computes live exclusive zone reservation `(edge, thickness_px)`.
    ///
    /// Defaults to `None` to use [`SurfaceSpec::resolve_exclusive_zone`].
    /// Return `Some(None)` to explicitly release the reservation.
    fn desired_exclusive_zone(
        &self,
        _ctx: &SurfaceContext,
        _visible: bool,
        _floating: bool,
    ) -> Option<Option<(BarEdge, u32)>> {
        None
    }
}
