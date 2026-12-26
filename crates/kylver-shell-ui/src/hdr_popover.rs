// SPDX-License-Identifier: MIT

//! Live keybind-triggered HDR controls overlay popover (`HdrPopoverSurface`, `panel_id = "hdr-popover"`).
//!
//! Custom [`PanelDriver`] wrapper around [`RunePanelComponent<HdrPopoverState>`] enforcing:
//! - Full-screen transparent click-outside backdrop (`alpha = 0`, zero dimming outside card)
//! - Card-only frosted glass via [`PanelDriver::blur_rect`] synced on every layout & frame commit
//! - Press + repeat-swallow + release `Space` A/B comparison (skipped when a text input is focused)
//! - Unconditional A/B bypass cleanup on `on_keyboard_leave` and `set_visible(false)`

mod adjust;
mod controls;
mod footer;
mod hdr_view;
mod output_view;
mod sdr_view;
mod state;
mod stepping;
#[cfg(test)]
mod tests;
mod view;

use std::os::fd::BorrowedFd;

use kylver_protocol::shm_ring::{FrameCommitMeta, PanelGlassSpec};
use kylver_services::ServiceSlice;
#[cfg(test)]
use kylver_shell_core::CpuPanelRuntime;
use kylver_shell_core::{
    HDR_POPOVER_SURFACE_ID, KeyboardMode, LogicalRect, PanelBlurRect, PanelDriver, PanelImeState,
    PanelRuntimeError, RunePanelComponent, ShellDispatcher, SurfaceContext, SurfaceSpec,
};
use rune::{Key, KeyEvent, KeyModifierState, Mods, PointerButton, TouchPhase};

pub use self::state::{
    HDR_POPOVER_BASE_RADIUS_PX, HDR_POPOVER_CARD_WIDTH, HDR_POPOVER_MARGIN_PX,
    HDR_POPOVER_TOP_OFFSET_PX, HdrControlRow, HdrDockSide, HdrPopoverState, HdrPopoverTab,
};

/// Reactive service slices that wake `HdrPopoverSurface` (theme & compositor snapshots).
pub const HDR_POPOVER_SLICES: &[ServiceSlice] = &[ServiceSlice::Theme, ServiceSlice::Compositor];

/// Custom [`PanelDriver`] hosting the live HDR overlay popover (`panel_id = "hdr-popover"`).
pub struct HdrPopoverSurface {
    inner: RunePanelComponent<HdrPopoverState>,
    dispatcher: ShellDispatcher,
    ab_space_held: bool,
}

impl HdrPopoverSurface {
    /// Creates a new hidden [`HdrPopoverSurface`] ready to mount on `ShellHost`.
    ///
    /// # Errors
    /// Returns [`PanelRuntimeError`] if creating the backing `memfd` ring fails.
    pub fn new(dispatcher: ShellDispatcher) -> Result<Self, PanelRuntimeError> {
        let spec = SurfaceSpec::hdr_popover();
        let mut inner =
            RunePanelComponent::new(spec, HdrPopoverState::default(), view::render_popover)?
                .with_interested_slices(HDR_POPOVER_SLICES)
                .with_on_snapshot_tx(|s, ctx, tx| s.apply_context(ctx, Some(tx)))
                .with_on_key(|s, event, tx| s.handle_key(event, tx))
                .with_on_action_drain(|s, disp| s.drain_actions(disp))
                .with_on_command(|s, action, args, disp| {
                    let res = s.handle_command(action, args);
                    s.drain_actions(disp);
                    res
                })
                .with_glass_fn(|s, _| crate::panel_glass_spec_from_look(&s.look))
                .with_keyboard_mode_fn(|_, _| KeyboardMode::Exclusive);

        let rt = inner.cpu_runtime_mut().runtime_mut();
        let _ = kylver_kit::fonts::register_shell_fonts_on_runtime(rt, None);

        Ok(Self {
            inner,
            dispatcher,
            ab_space_held: false,
        })
    }

    /// Returns the canonical panel identifier (`"hdr-popover"`).
    #[must_use]
    pub const fn panel_id() -> &'static str {
        HDR_POPOVER_SURFACE_ID
    }

    fn set_ab_compare(&mut self, bypass: bool) {
        let disp = self.dispatcher.clone();
        let _ = self.inner.cpu_runtime_mut().update_state(|state, _tx| {
            let changed = state.set_ab_bypass(bypass);
            state.drain_actions(&disp);
            changed
        });
    }

    #[cfg(test)]
    pub(crate) const fn cpu_runtime_mut(&mut self) -> &mut CpuPanelRuntime<HdrPopoverState> {
        self.inner.cpu_runtime_mut()
    }
}

impl PanelDriver for HdrPopoverSurface {
    fn spec(&self) -> &SurfaceSpec {
        self.inner.spec()
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        self.inner.interested_slices()
    }

    fn ring_fd(&self) -> BorrowedFd<'_> {
        self.inner.ring_fd()
    }

    fn ring_byte_size(&self) -> u32 {
        self.inner.ring_byte_size()
    }

    fn take_ring_reattach(&mut self) -> bool {
        self.inner.take_ring_reattach()
    }

    fn set_viewport(&mut self, logical_size: (f32, f32), scale: f32) {
        self.inner.set_viewport(logical_size, scale);
        let _ = self.inner.cpu_runtime_mut().update_state(|state, _tx| {
            state.set_viewport(logical_size);
            true
        });
    }

    fn compact_when_hidden(&mut self) -> bool {
        self.inner.compact_when_hidden()
    }

    fn set_visible(&mut self, visible: bool) {
        if !visible {
            self.ab_space_held = false;
            self.set_ab_compare(false);
        }
        self.inner.set_visible(visible);
    }

    fn is_visible(&self) -> bool {
        self.inner.is_visible()
    }

    fn on_context(&mut self, ctx: &SurfaceContext) {
        self.inner.on_context(ctx);
    }

    fn on_pointer_move(&mut self, x: f32, y: f32) {
        self.inner.on_pointer_move(x, y);
    }

    fn on_pointer_button(&mut self, x: f32, y: f32, button: PointerButton, pressed: bool) {
        self.inner.on_pointer_button(x, y, button, pressed);
    }

    fn on_pointer_scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        self.inner.on_pointer_scroll(x, y, dx, dy);
    }

    fn on_pointer_wheel(&mut self, event: rune::WheelEvent) {
        self.inner.on_pointer_wheel(event);
    }

    fn on_pointer_leave(&mut self) {
        self.inner.on_pointer_leave();
    }

    fn on_keyboard_enter(&mut self) {
        self.inner.on_keyboard_enter();
    }

    fn on_keyboard_leave(&mut self) {
        self.ab_space_held = false;
        self.set_ab_compare(false);
        self.inner.on_keyboard_leave();
    }

    fn on_key(
        &mut self,
        event: KeyEvent,
        pressed: bool,
        repeat: bool,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        // Intercept all Space events outside text inputs so holding Space engages live A/B
        // comparison without triggering 25 Hz XKB repeat clicks on focused controls.
        if matches!(&event.key, Key::Text(s) if s == " ") {
            if !self.ab_space_held && self.inner.ime_state().enabled {
                return self.inner.on_key(event, pressed, repeat, dispatcher);
            }
            if pressed && !repeat {
                self.ab_space_held = true;
                self.set_ab_compare(true);
            } else if !pressed {
                self.ab_space_held = false;
                self.set_ab_compare(false);
            }
            return true;
        }
        self.inner.on_key(event, pressed, repeat, dispatcher)
    }

    fn on_modifiers(&mut self, mods: Mods, mod_state: KeyModifierState) {
        self.inner.on_modifiers(mods, mod_state);
    }

    fn ime_state(&self) -> PanelImeState {
        self.inner.ime_state()
    }

    fn on_touch(&mut self, id: i32, phase: TouchPhase, x: f32, y: f32, time_ms: u32) {
        self.inner.on_touch(id, phase, x, y, time_ms);
    }

    fn on_command(
        &mut self,
        action: &str,
        args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        self.inner.on_command(action, args, dispatcher)
    }

    fn on_gpu_reset(&mut self) {
        self.inner.on_gpu_reset();
    }

    fn on_frame_done(&mut self, slot_idx: u32, frame_seq: u32) {
        self.inner.on_frame_done(slot_idx, frame_seq);
    }

    fn needs_frame(&self) -> bool {
        self.inner.needs_frame()
    }

    fn step_frame(
        &mut self,
        dt: f64,
        dispatcher: &ShellDispatcher,
    ) -> Result<Option<FrameCommitMeta>, PanelRuntimeError> {
        self.inner.step_frame(dt, dispatcher)
    }

    fn glass_spec(&self) -> PanelGlassSpec {
        self.inner.glass_spec()
    }

    fn keyboard_mode(&self) -> KeyboardMode {
        self.inner.keyboard_mode()
    }

    fn input_region(&self) -> Option<Vec<LogicalRect>> {
        None
    }

    fn blur_rect(&self) -> Option<PanelBlurRect> {
        if !self.is_visible() {
            return None;
        }
        Some(self.inner.cpu_runtime().runtime().state.blur_rect())
    }
}
