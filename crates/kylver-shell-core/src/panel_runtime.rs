// SPDX-License-Identifier: MIT

use std::os::fd::BorrowedFd;

use kylver_protocol::ipc::broker::panel::PanelTree;
use kylver_protocol::shm_ring::{
    FrameCommitMeta, INSTANCE_BYTE_SIZE, PanelGlassSpec, RingLayout, ShmRingError, ShmRingWriter,
};
use kylver_services::ServiceSlice;
use rune::render::Instance;
use rune::text::ATLAS_SIZE;
use rune::{
    Cx, El, Env, FontSmoothing, GesturePhase, KeyEvent, KeyModifierState, Mods, Pick, Picked,
    PointerButton, Runtime, TouchPhase, Tx, WheelEvent,
};
use thiserror::Error;

use crate::surface::{
    ComponentHost, PanelDriver, PanelImeState, ShellComponent, ShellDispatcher, SurfaceContext,
    SurfaceSpec,
};

mod frame;
mod images;
mod ime;
mod observation;
mod surface_state;

pub(crate) use frame::trim_process_heap;
pub use frame::{COMPACT_ATLAS_HEIGHT, COMPACT_MAX_INSTANCES};
use images::SentImagePageState;
pub use observation::{ControlActionDecider, ControlTarget, PanelObservation, VerifiedControl};
use surface_state::{PanelSurface, Viewport};

const _: () = assert!(std::mem::size_of::<Instance>() == INSTANCE_BYTE_SIZE);

#[derive(Debug, Error)]
pub enum PanelRuntimeError {
    #[error("panel shm ring error: {0}")]
    ShmRing(#[from] ShmRingError),
    #[error("panel ring capacity overflow: {reason}")]
    CapacityOverflow { reason: &'static str },
}

pub struct CpuPanelRuntime<S: 'static> {
    panel_id: String,
    // Mounting multiple panels can otherwise exhaust a default thread stack.
    runtime: Box<Runtime<S>>,
    ring: ShmRingWriter,
    ring_needs_reattach: bool,
    next_slot: usize,
    frame_seq: u32,
    in_flight_seq: Option<u32>,
    last_hover: Option<Picked>,
    dirty: bool,
    wants_next_frame: bool,
    max_seen_row: u32,
    last_atlas_height: u32,
    last_atlas_resets: u64,
    force_full_atlas_resync: bool,
    last_image_pages: Vec<SentImagePageState>,
    force_full_image_resync: bool,
    last_committed_instances: Vec<u8>,
    last_committed_glass: Option<PanelGlassSpec>,
    last_committed_wants_next_frame: bool,
    force_commit: bool,
    viewport: Viewport,
}

impl<S: 'static> CpuPanelRuntime<S> {
    pub fn new(
        panel_id: impl Into<String>,
        state: S,
        view: fn(&S, &mut Cx<S>) -> El,
        logical_size: (f32, f32),
        scale: f32,
    ) -> Result<Self, PanelRuntimeError> {
        let layout = frame::compact_ring_layout()?;
        Self::with_ring_layout(panel_id, state, view, logical_size, scale, layout)
    }

    pub fn with_ring_layout(
        panel_id: impl Into<String>,
        state: S,
        view: fn(&S, &mut Cx<S>) -> El,
        logical_size: (f32, f32),
        scale: f32,
        layout: RingLayout,
    ) -> Result<Self, PanelRuntimeError> {
        if layout.atlas_width() != ATLAS_SIZE {
            return Err(PanelRuntimeError::ShmRing(
                ShmRingError::AtlasWidthMismatch {
                    expected: ATLAS_SIZE,
                    actual: layout.atlas_width(),
                },
            ));
        }

        let panel_id = panel_id.into();
        let viewport = Viewport::INITIAL.updated(logical_size, scale);
        let env = Env::new(true, viewport.scale);
        let mut runtime = Box::new(Runtime::new(state, view, viewport.logical_size, env));
        // Keep glyph rasterization 100% CPU-side (`rt.text.atlas.data`), zero GPU init, and
        // emit self-contained window-space instances compatible with the 128B memfd ring ABI.
        runtime.set_font_smoothing(FontSmoothing::Off);
        runtime.set_transparent(true);
        runtime.set_spatial_nodes_enabled(false);

        let ring = frame::create_ring(&panel_id, layout)?;
        let last_atlas_resets = runtime.text.atlas.resets();

        Ok(Self {
            panel_id,
            runtime,
            ring,
            ring_needs_reattach: true,
            next_slot: 0,
            frame_seq: 0,
            in_flight_seq: None,
            last_hover: None,
            dirty: true,
            wants_next_frame: false,
            max_seen_row: 0,
            last_atlas_height: 0,
            last_atlas_resets,
            force_full_atlas_resync: false,
            last_image_pages: Vec::new(),
            force_full_image_resync: false,
            last_committed_instances: Vec::new(),
            last_committed_glass: None,
            last_committed_wants_next_frame: false,
            force_commit: true,
            viewport,
        })
    }

    #[must_use]
    pub const fn runtime(&self) -> &Runtime<S> {
        &self.runtime
    }

    #[must_use]
    pub const fn runtime_mut(&mut self) -> &mut Runtime<S> {
        &mut self.runtime
    }

    #[must_use]
    pub fn font_smoothing(&self) -> FontSmoothing {
        self.runtime.font_smoothing()
    }

    #[must_use]
    pub fn instances(&self) -> &[Instance] {
        &self.runtime.instances
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub(super) fn mark_commit_required(&mut self) {
        self.force_commit = true;
        self.dirty = true;
    }

    pub fn force_full_atlas_resync(&mut self) {
        self.force_full_atlas_resync = true;
        self.force_full_image_resync = true;
        self.force_commit = true;
        self.dirty = true;
    }

    pub fn update_state(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> bool {
        let changed = self.runtime.update_if(f);
        if changed {
            self.dirty = true;
        }
        changed
    }

    fn apply_command(
        &mut self,
        command: impl FnOnce(&mut S, &mut Tx) -> Result<serde_json::Value, String>,
    ) -> Option<Result<serde_json::Value, String>> {
        let mut result = None;
        self.update_state(|state, tx| {
            let response = command(state, tx);
            let ok = response.is_ok();
            result = Some(response);
            ok
        });
        result
    }

    pub fn inspect_state<R>(&mut self, f: impl FnOnce(&mut S) -> R) -> R {
        let mut out = None;
        let _ = self.runtime.update_if(|state, _tx| {
            out = Some(f(state));
            false
        });
        out.expect("update_if closure always runs")
    }

    fn has_pointer_activity(&self) -> bool {
        self.runtime.pressing() || self.runtime.has_pending_input()
    }

    pub fn pointer_move(&mut self, x: f32, y: f32) {
        self.runtime.pointer_move(x, y);
        // Query live interactive hit targets first so `.inert()` decorative overlays (such as
        // `startmenu-panel-border`) never shadow hover transitions between buttons underneath,
        // falling back to general picking so non-interactive `.help(...)` nodes still wake Rune
        // while `can_elide_commit` suppresses GPU commits when nothing visually changes.
        let next_hover = self
            .runtime
            .element_at_with(x, y, Pick::new().interactive(true))
            .or_else(|| self.runtime.element_at(x, y));
        if next_hover != self.last_hover || self.has_pointer_activity() {
            self.last_hover = next_hover;
            self.dirty = true;
        }
    }

    pub fn pointer_button(&mut self, x: f32, y: f32, button: PointerButton, pressed: bool) {
        match (button, pressed) {
            (PointerButton::Primary, true) => self.runtime.pointer_down(x, y),
            (PointerButton::Primary, false) => self.runtime.pointer_up(x, y),
            (PointerButton::Secondary, true) => self.runtime.secondary_down(x, y),
            (PointerButton::Secondary, false) => self.runtime.secondary_up(x, y),
            (other, true) => self.runtime.button_down(x, y, other),
            (other, false) => self.runtime.button_up(x, y, other),
        }
        self.dirty = true;
    }

    pub fn pointer_scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        self.runtime.wheel_xy(x, y, dx, dy);
        self.dirty = true;
    }

    pub fn pointer_wheel(&mut self, event: WheelEvent) {
        if event.dx == 0.0 && event.dy == 0.0 && event.phase == GesturePhase::Moved {
            return;
        }
        self.runtime.wheel_event(event);
        self.dirty = true;
    }

    pub fn pointer_leave(&mut self) {
        self.runtime.pointer_leave();
        if self.last_hover.take().is_some() || self.has_pointer_activity() {
            self.dirty = true;
        }
    }

    pub fn set_keyboard_focus(&mut self, focused: bool) {
        self.runtime.window_focus(focused);
        self.dirty = true;
    }

    pub(super) fn cancel_inputs_on_hide(&mut self) {
        self.runtime.cancel_pointer();
        self.runtime.pointer_leave();
        self.runtime.window_focus(false);
        self.last_hover = None;
        self.dirty = true;
    }

    pub fn key_event(&mut self, event: KeyEvent, pressed: bool, repeat: bool) -> bool {
        let handled = if pressed {
            if repeat {
                self.runtime.repeat_key(event);
            } else {
                self.runtime.key(event);
            }
            true
        } else {
            self.runtime.key_up(event)
        };
        self.dirty = true;
        handled
    }

    pub fn set_modifiers(&mut self, mods: Mods, mod_state: KeyModifierState) {
        self.runtime
            .physical_input(rune::PhysicalInput::Modifiers(mods));
        self.runtime.set_key_modifier_state(mod_state);
    }

    pub fn touch(&mut self, id: i32, phase: TouchPhase, x: f32, y: f32, time_ms: u32) {
        let touch_id = u64::from(id.cast_unsigned());
        let time_secs = f64::from(time_ms) / 1000.0;
        self.runtime.touch(touch_id, phase, x, y, time_secs);
        self.dirty = true;
    }

    #[must_use]
    pub fn needs_frame(&self) -> bool {
        self.dirty
            || self.wants_next_frame
            || self.force_full_atlas_resync
            || self.force_full_image_resync
            || self.runtime.has_pending_input()
    }
}

type SnapshotHook<S> = Box<dyn FnMut(&mut S, &SurfaceContext, &mut Tx) -> bool>;
type ViewportHook<S> = Box<dyn FnMut(&mut S, (f32, f32), f32) -> bool>;
type CommandHook<S> = Box<
    dyn FnMut(
        &mut S,
        &str,
        &[String],
        &ShellDispatcher,
        &mut Tx,
    ) -> Result<serde_json::Value, String>,
>;
type ActionDrainHook<S> = Box<dyn FnMut(&mut S, &ShellDispatcher)>;
type LifecycleHook<S> = Box<dyn FnMut(&mut S)>;
type GlassHook<S> = Box<dyn Fn(&S, &SurfaceSpec) -> PanelGlassSpec>;
type KeyboardModeHook<S> = Box<dyn Fn(&S, &SurfaceSpec) -> crate::surface::KeyboardMode>;
type GeometryHook<S> =
    Box<dyn Fn(&S, &SurfaceSpec, (f32, f32), bool) -> crate::overlay_host::LogicalRect>;
type ExclusiveZoneHook<S> =
    Box<dyn Fn(&S, &SurfaceSpec, bool, bool) -> Option<(crate::surface::BarEdge, u32)>>;
type InputRegionHook<S> = Box<
    dyn Fn(&S, &SurfaceSpec, &[rune::ElementInfo]) -> Option<Vec<crate::overlay_host::LogicalRect>>,
>;
type BlurRectHook<S> =
    Box<dyn Fn(&S, &SurfaceSpec, &[rune::ElementInfo]) -> Option<crate::surface::PanelBlurRect>>;

pub struct RunePanelComponent<S: 'static> {
    surface: PanelSurface,
    runtime: CpuPanelRuntime<S>,
    hooks: PanelHooks<S>,
}

struct PanelHooks<S> {
    on_snapshot: Option<SnapshotHook<S>>,
    on_viewport: Option<ViewportHook<S>>,
    on_command: Option<CommandHook<S>>,
    on_action_drain: Option<ActionDrainHook<S>>,
    on_show: Option<LifecycleHook<S>>,
    on_hide: Option<LifecycleHook<S>>,
    glass_fn: Option<GlassHook<S>>,
    keyboard_mode_fn: Option<KeyboardModeHook<S>>,
    geometry_fn: Option<GeometryHook<S>>,
    exclusive_zone_fn: Option<ExclusiveZoneHook<S>>,
    input_region_fn: Option<InputRegionHook<S>>,
    blur_rect_fn: Option<BlurRectHook<S>>,
}

impl<S: 'static> RunePanelComponent<S> {
    pub fn new(
        spec: SurfaceSpec,
        initial_state: S,
        view_fn: fn(&S, &mut Cx<S>) -> El,
    ) -> Result<Self, PanelRuntimeError> {
        let initial_rect = spec.resolve_geometry(
            (
                crate::surface::DEFAULT_OUTPUT_WIDTH,
                crate::surface::DEFAULT_OUTPUT_HEIGHT,
            ),
            false,
        );
        let surface = PanelSurface::new(spec, &ServiceSlice::ALL);
        let runtime = CpuPanelRuntime::new(
            surface.spec.panel_id.clone(),
            initial_state,
            view_fn,
            (initial_rect.width, initial_rect.height),
            1.0,
        )?;
        Ok(Self {
            surface,
            runtime,
            hooks: PanelHooks {
                on_snapshot: None,
                on_viewport: None,
                on_command: None,
                on_action_drain: None,
                on_show: None,
                on_hide: None,
                glass_fn: None,
                keyboard_mode_fn: None,
                geometry_fn: None,
                exclusive_zone_fn: None,
                input_region_fn: None,
                blur_rect_fn: None,
            },
        })
    }

    #[must_use]
    pub const fn with_interested_slices(mut self, slices: &'static [ServiceSlice]) -> Self {
        self.surface.interested_slices = slices;
        self
    }

    #[must_use]
    pub fn with_on_snapshot(
        mut self,
        mut hook: impl FnMut(&mut S, &SurfaceContext) -> bool + 'static,
    ) -> Self {
        self.hooks.on_snapshot = Some(Box::new(move |state, ctx, _tx| hook(state, ctx)));
        self
    }

    #[must_use]
    pub fn with_on_snapshot_tx(
        mut self,
        hook: impl FnMut(&mut S, &SurfaceContext, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.hooks.on_snapshot = Some(Box::new(hook));
        self
    }

    #[must_use]
    pub fn with_on_viewport(
        mut self,
        hook: impl FnMut(&mut S, (f32, f32), f32) -> bool + 'static,
    ) -> Self {
        self.hooks.on_viewport = Some(Box::new(hook));
        self
    }

    #[must_use]
    pub fn with_on_key(mut self, handler: fn(&mut S, &KeyEvent, &mut Tx) -> bool) -> Self {
        self.runtime.runtime_mut().on_key = Some(handler);
        self
    }

    #[must_use]
    pub fn with_on_command(
        mut self,
        mut hook: impl FnMut(
            &mut S,
            &str,
            &[String],
            &ShellDispatcher,
        ) -> Result<serde_json::Value, String>
        + 'static,
    ) -> Self {
        self.hooks.on_command = Some(Box::new(move |state, action, args, dispatcher, _tx| {
            hook(state, action, args, dispatcher)
        }));
        self
    }

    #[must_use]
    pub fn with_on_command_tx(
        mut self,
        hook: impl FnMut(
            &mut S,
            &str,
            &[String],
            &ShellDispatcher,
            &mut Tx,
        ) -> Result<serde_json::Value, String>
        + 'static,
    ) -> Self {
        self.hooks.on_command = Some(Box::new(hook));
        self
    }

    #[must_use]
    pub fn with_on_action_drain(
        mut self,
        hook: impl FnMut(&mut S, &ShellDispatcher) + 'static,
    ) -> Self {
        self.hooks.on_action_drain = Some(Box::new(hook));
        self
    }

    #[must_use]
    pub fn with_on_show(mut self, hook: impl FnMut(&mut S) + 'static) -> Self {
        self.hooks.on_show = Some(Box::new(hook));
        self
    }

    #[must_use]
    pub fn with_on_hide(mut self, hook: impl FnMut(&mut S) + 'static) -> Self {
        self.hooks.on_hide = Some(Box::new(hook));
        self
    }

    #[must_use]
    pub fn with_glass_fn(
        mut self,
        hook: impl Fn(&S, &SurfaceSpec) -> PanelGlassSpec + 'static,
    ) -> Self {
        self.hooks.glass_fn = Some(Box::new(hook));
        self
    }

    #[must_use]
    pub fn with_keyboard_mode_fn(
        mut self,
        hook: impl Fn(&S, &SurfaceSpec) -> crate::surface::KeyboardMode + 'static,
    ) -> Self {
        self.hooks.keyboard_mode_fn = Some(Box::new(hook));
        self
    }

    #[must_use]
    pub fn with_geometry_fn(
        mut self,
        hook: impl Fn(&S, &SurfaceSpec, (f32, f32), bool) -> crate::overlay_host::LogicalRect + 'static,
    ) -> Self {
        self.hooks.geometry_fn = Some(Box::new(hook));
        self
    }

    #[must_use]
    pub fn with_exclusive_zone_fn(
        mut self,
        hook: impl Fn(&S, &SurfaceSpec, bool, bool) -> Option<(crate::surface::BarEdge, u32)> + 'static,
    ) -> Self {
        self.hooks.exclusive_zone_fn = Some(Box::new(hook));
        self
    }

    #[must_use]
    pub fn with_input_region_fn(
        mut self,
        hook: impl Fn(
            &S,
            &SurfaceSpec,
            &[rune::ElementInfo],
        ) -> Option<Vec<crate::overlay_host::LogicalRect>>
        + 'static,
    ) -> Self {
        self.hooks.input_region_fn = Some(Box::new(hook));
        self
    }

    #[must_use]
    pub fn with_blur_rect_fn(
        mut self,
        hook: impl Fn(&S, &SurfaceSpec, &[rune::ElementInfo]) -> Option<crate::surface::PanelBlurRect>
        + 'static,
    ) -> Self {
        self.hooks.blur_rect_fn = Some(Box::new(hook));
        self
    }

    #[must_use]
    pub const fn cpu_runtime(&self) -> &CpuPanelRuntime<S> {
        &self.runtime
    }

    #[must_use]
    pub const fn cpu_runtime_mut(&mut self) -> &mut CpuPanelRuntime<S> {
        &mut self.runtime
    }

    fn drain_actions(&mut self, dispatcher: &ShellDispatcher) {
        if let Some(drain) = &mut self.hooks.on_action_drain {
            self.runtime.inspect_state(|state| drain(state, dispatcher));
        }
    }
}

impl<S: 'static> PanelDriver for RunePanelComponent<S> {
    fn observe_next_frame(&mut self, wl_surface_id: u32) {
        let allowed = self.is_visible() && !self.is_protected();
        self.surface
            .observation
            .request(&mut self.runtime, wl_surface_id, allowed);
    }

    fn sanitized_a11y_tree(&self) -> Option<crate::a11y::SanitizedTree> {
        let allowed = self.is_visible() && !self.is_protected();
        allowed.then(|| crate::a11y::sanitize_runtime_tree(self.runtime.runtime()))
    }

    fn apply_a11y_action(
        &mut self,
        request: rune::rune_a11y::ActionRequest,
        keys: &std::collections::HashMap<rune::rune_a11y::NodeId, String>,
    ) -> bool {
        self.is_visible()
            && !self.is_protected()
            && crate::a11y::dispatch_action(&mut self.runtime, request, keys)
    }

    fn panel_tree(&self, wl_surface_id: u32, frame_seq: u32) -> Option<&PanelTree> {
        if !self.is_visible() || self.is_protected() {
            self.surface.observation.revoke_read();
            return None;
        }
        self.surface
            .observation
            .get(&self.runtime, wl_surface_id, frame_seq)
    }

    fn dispatch_verified_control(
        &mut self,
        target: ControlTarget,
        decide: &mut ControlActionDecider<'_>,
    ) -> Result<bool, kylver_protocol::automation::ErrorCode> {
        if !self.is_visible() {
            return Err(kylver_protocol::automation::ErrorCode::StaleTarget);
        }
        if self.is_protected() {
            return Err(kylver_protocol::automation::ErrorCode::ProtectedSurface);
        }
        self.surface
            .observation
            .verify_and_dispatch(&mut self.runtime, target, decide)
    }

    fn revoke_observation(&mut self) {
        self.surface.observation.revoke();
    }

    fn spec(&self) -> &SurfaceSpec {
        &self.surface.spec
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        self.surface.interested_slices
    }

    fn ring_fd(&self) -> BorrowedFd<'_> {
        self.runtime.ring_fd()
    }

    fn ring_byte_size(&self) -> u32 {
        self.runtime.ring_byte_size()
    }

    fn take_ring_reattach(&mut self) -> bool {
        self.runtime.take_ring_reattach()
    }

    fn set_viewport(&mut self, logical_size: (f32, f32), scale: f32) {
        self.runtime.set_viewport(logical_size, scale);
        let effective = self.runtime.viewport;
        if let Some(hook) = &mut self.hooks.on_viewport {
            let _ = self
                .runtime
                .update_state(|state, _tx| hook(state, effective.logical_size, effective.scale));
        }
    }

    fn compact_when_hidden(&mut self) -> bool {
        if self.surface.visible {
            return false;
        }
        self.runtime.compact_hidden_buffers().unwrap_or(false)
    }

    fn set_visible(&mut self, visible: bool) {
        if !self.surface.change_visibility(visible) {
            return;
        }
        if !visible {
            self.runtime.cancel_inputs_on_hide();
        }
        let hook = if visible {
            &mut self.hooks.on_show
        } else {
            &mut self.hooks.on_hide
        };
        if let Some(hook) = hook {
            self.runtime.update_state(|state, _tx| {
                hook(state);
                true
            });
        }
        if visible {
            self.runtime.mark_commit_required();
        }
    }

    fn is_visible(&self) -> bool {
        self.surface.visible
    }

    fn on_context(&mut self, ctx: &SurfaceContext) {
        if let Some(hook) = &mut self.hooks.on_snapshot {
            let _ = self.runtime.update_state(|state, tx| hook(state, ctx, tx));
        }
    }

    fn on_pointer_move(&mut self, x: f32, y: f32) {
        if !self.surface.visible {
            return;
        }
        self.runtime.pointer_move(x, y);
    }

    fn on_pointer_button(&mut self, x: f32, y: f32, button: PointerButton, pressed: bool) {
        if !self.surface.visible {
            return;
        }
        self.runtime.pointer_button(x, y, button, pressed);
    }

    fn on_pointer_scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        if !self.surface.visible {
            return;
        }
        self.runtime.pointer_scroll(x, y, dx, dy);
    }

    fn on_pointer_wheel(&mut self, event: WheelEvent) {
        if !self.surface.visible {
            return;
        }
        self.runtime.pointer_wheel(event);
    }

    fn on_pointer_leave(&mut self) {
        self.runtime.pointer_leave();
    }

    fn on_keyboard_enter(&mut self) {
        self.runtime.set_keyboard_focus(true);
    }

    fn on_keyboard_leave(&mut self) {
        self.runtime.set_keyboard_focus(false);
    }

    fn on_key(
        &mut self,
        event: KeyEvent,
        pressed: bool,
        repeat: bool,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        if !self.surface.visible && pressed {
            return false;
        }
        let handled = self.runtime.key_event(event, pressed, repeat);
        self.drain_actions(dispatcher);
        handled
    }

    fn on_modifiers(&mut self, mods: Mods, mod_state: KeyModifierState) {
        self.runtime.set_modifiers(mods, mod_state);
    }

    fn on_ime_focus(&mut self, entered: bool) {
        self.runtime.ime_focus(entered);
    }

    fn on_ime_preedit(&mut self, text: Option<String>, cursor_begin: i32, cursor_end: i32) {
        if !self.surface.visible {
            return;
        }
        self.runtime.ime_preedit(text, cursor_begin, cursor_end);
    }

    fn on_ime_commit(&mut self, text: String) {
        if !self.surface.visible {
            return;
        }
        self.runtime.ime_commit(text);
    }

    fn on_ime_delete_surrounding(&mut self, before_length: u32, after_length: u32) {
        if !self.surface.visible {
            return;
        }
        self.runtime
            .ime_delete_surrounding(before_length, after_length);
    }

    fn ime_state(&self) -> PanelImeState {
        self.runtime.ime_state()
    }

    fn on_touch(&mut self, id: i32, phase: TouchPhase, x: f32, y: f32, time_ms: u32) {
        if !self.surface.visible {
            return;
        }
        self.runtime.touch(id, phase, x, y, time_ms);
    }

    fn on_command(
        &mut self,
        action: &str,
        args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        let Some(hook) = &mut self.hooks.on_command else {
            return Err(format!(
                "panel `{}` does not handle command `{action}`",
                self.spec().panel_id
            ));
        };
        let result = self
            .runtime
            .apply_command(|state, tx| hook(state, action, args, dispatcher, tx));
        self.drain_actions(dispatcher);
        result.unwrap_or_else(|| Err("command hook did not run".to_owned()))
    }

    fn on_gpu_reset(&mut self) {
        self.runtime.force_full_atlas_resync();
    }

    fn on_frame_done(&mut self, slot_idx: u32, frame_seq: u32) {
        self.runtime.on_frame_done(slot_idx, frame_seq);
    }

    fn needs_frame(&self) -> bool {
        self.runtime.needs_frame()
    }

    fn require_next_commit(&mut self) {
        self.runtime.mark_commit_required();
    }

    fn step_frame(
        &mut self,
        dt: f64,
        dispatcher: &ShellDispatcher,
    ) -> Result<Option<FrameCommitMeta>, PanelRuntimeError> {
        let glass = self.glass_spec();
        let meta = self
            .surface
            .observation
            .step(&mut self.runtime, dt, glass)?;
        self.drain_actions(dispatcher);
        Ok(meta)
    }

    fn glass_spec(&self) -> PanelGlassSpec {
        match &self.hooks.glass_fn {
            Some(f) => f(&self.runtime.runtime().state, self.spec()),
            None => self.spec().glass_spec(),
        }
    }

    fn keyboard_mode(&self) -> crate::surface::KeyboardMode {
        match &self.hooks.keyboard_mode_fn {
            Some(f) => f(&self.runtime.runtime().state, self.spec()),
            None => self.spec().keyboard_mode,
        }
    }

    fn desired_geometry(
        &self,
        output_size: (f32, f32),
        floating: bool,
    ) -> crate::overlay_host::LogicalRect {
        match &self.hooks.geometry_fn {
            Some(f) => f(
                &self.runtime.runtime().state,
                self.spec(),
                output_size,
                floating,
            ),
            None => self.spec().resolve_geometry(output_size, floating),
        }
    }

    fn desired_exclusive_zone(&self, floating: bool) -> Option<(crate::surface::BarEdge, u32)> {
        match &self.hooks.exclusive_zone_fn {
            Some(f) => f(
                &self.runtime.runtime().state,
                self.spec(),
                self.is_visible(),
                floating,
            ),
            None => self
                .spec()
                .resolve_exclusive_zone(self.is_visible(), floating),
        }
    }

    fn input_region(&self) -> Option<Vec<crate::overlay_host::LogicalRect>> {
        let hook = self.hooks.input_region_fn.as_ref()?;
        let elements = self.runtime.runtime().elements();
        hook(&self.runtime.runtime().state, self.spec(), &elements)
    }

    fn blur_rect(&self) -> Option<crate::surface::PanelBlurRect> {
        let hook = self.hooks.blur_rect_fn.as_ref()?;
        let elements = self.runtime.runtime().elements();
        hook(&self.runtime.runtime().state, self.spec(), &elements)
    }
}

pub struct ComponentPanelDriver {
    surface: PanelSurface,
    runtime: CpuPanelRuntime<ComponentHost>,
    last_font_families: Option<(String, String)>,
}

impl ComponentPanelDriver {
    pub fn new(
        mut component: Box<dyn ShellComponent>,
        initial_ctx: SurfaceContext,
        dispatcher: ShellDispatcher,
    ) -> Result<Self, PanelRuntimeError> {
        let spec = component.spec();
        let interested_slices = component.interested_slices();
        let surface = PanelSurface::new(spec, interested_slices);
        let logical_size = initial_ctx.logical_size;
        let scale = initial_ctx.scale;
        component.on_context(&initial_ctx);
        let initial_fonts = component.font_families(&initial_ctx);
        let host = ComponentHost::new(component, initial_ctx, dispatcher);
        let mut runtime = CpuPanelRuntime::new(
            surface.spec.panel_id.clone(),
            host,
            |host, cx| host.component.view(&host.ctx, cx),
            logical_size,
            scale,
        )?;
        if let Some((sans, mono)) = &initial_fonts {
            runtime.runtime_mut().set_font_families(sans, mono);
        }
        runtime.runtime_mut().on_key =
            Some(|host, key, tx| host.component.on_key(&host.ctx, key, tx, &host.dispatcher));
        Ok(Self {
            surface,
            runtime,
            last_font_families: initial_fonts,
        })
    }

    #[must_use]
    pub const fn cpu_runtime(&self) -> &CpuPanelRuntime<ComponentHost> {
        &self.runtime
    }

    #[must_use]
    pub const fn cpu_runtime_mut(&mut self) -> &mut CpuPanelRuntime<ComponentHost> {
        &mut self.runtime
    }

    // Production keeps `surface.visible` and `ctx.visible` in lockstep; tests and
    // dev-driver callers may construct drivers with `ctx.visible = true` directly.
    fn accepts_input(&self) -> bool {
        self.surface.visible || self.runtime.runtime().state.ctx.visible
    }
}

impl PanelDriver for ComponentPanelDriver {
    fn is_protected(&self) -> bool {
        self.runtime.runtime().state.component.is_protected()
    }

    fn sanitized_a11y_tree(&self) -> Option<crate::a11y::SanitizedTree> {
        let allowed = self.is_visible() && !self.is_protected();
        allowed.then(|| crate::a11y::sanitize_runtime_tree(self.runtime.runtime()))
    }

    fn apply_a11y_action(
        &mut self,
        request: rune::rune_a11y::ActionRequest,
        keys: &std::collections::HashMap<rune::rune_a11y::NodeId, String>,
    ) -> bool {
        self.is_visible()
            && !self.is_protected()
            && crate::a11y::dispatch_action(&mut self.runtime, request, keys)
    }

    fn observe_next_frame(&mut self, wl_surface_id: u32) {
        let allowed = self.is_visible() && !self.is_protected();
        self.surface
            .observation
            .request(&mut self.runtime, wl_surface_id, allowed);
    }

    fn panel_tree(&self, wl_surface_id: u32, frame_seq: u32) -> Option<&PanelTree> {
        if !self.is_visible() || self.is_protected() {
            self.surface.observation.revoke_read();
            return None;
        }
        self.surface
            .observation
            .get(&self.runtime, wl_surface_id, frame_seq)
    }

    fn dispatch_verified_control(
        &mut self,
        target: ControlTarget,
        decide: &mut ControlActionDecider<'_>,
    ) -> Result<bool, kylver_protocol::automation::ErrorCode> {
        if !self.is_visible() {
            return Err(kylver_protocol::automation::ErrorCode::StaleTarget);
        }
        if self.is_protected() {
            return Err(kylver_protocol::automation::ErrorCode::ProtectedSurface);
        }
        self.surface
            .observation
            .verify_and_dispatch(&mut self.runtime, target, decide)
    }

    fn revoke_observation(&mut self) {
        self.surface.observation.revoke();
    }

    fn spec(&self) -> &SurfaceSpec {
        &self.surface.spec
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        self.surface.interested_slices
    }

    fn ring_fd(&self) -> BorrowedFd<'_> {
        self.runtime.ring_fd()
    }

    fn ring_byte_size(&self) -> u32 {
        self.runtime.ring_byte_size()
    }

    fn take_ring_reattach(&mut self) -> bool {
        self.runtime.take_ring_reattach()
    }

    fn set_viewport(&mut self, logical_size: (f32, f32), scale: f32) {
        self.runtime.set_viewport(logical_size, scale);
    }

    fn compact_when_hidden(&mut self) -> bool {
        if self.surface.visible {
            return false;
        }
        self.runtime.compact_hidden_buffers().unwrap_or(false)
    }

    fn set_visible(&mut self, visible: bool) {
        if !self.surface.change_visibility(visible) {
            return;
        }
        if !visible {
            self.runtime.cancel_inputs_on_hide();
        }
        let _ = self.runtime.update_state(|host, _tx| {
            host.ctx.visible = visible;
            if visible {
                host.component.on_show();
            } else {
                host.component.on_hide();
            }
            true
        });
        if visible {
            self.runtime.mark_commit_required();
        }
    }

    fn is_visible(&self) -> bool {
        self.surface.visible
    }

    fn on_context(&mut self, ctx: &SurfaceContext) {
        let next = ctx.clone();
        let last_fonts = &mut self.last_font_families;
        let _ = self.runtime.update_state(|host, tx| {
            host.ctx = next;
            host.component.on_context_with_tx(&host.ctx, tx);
            if let Some(families) = host.component.font_families(&host.ctx)
                && last_fonts.as_ref() != Some(&families)
            {
                tx.set_font_families(families.0.clone(), families.1.clone());
                *last_fonts = Some(families);
            }
            true
        });
    }

    fn on_pointer_move(&mut self, x: f32, y: f32) {
        if !self.accepts_input() {
            return;
        }
        self.runtime.pointer_move(x, y);
    }

    fn on_pointer_button(&mut self, x: f32, y: f32, button: PointerButton, pressed: bool) {
        if !self.accepts_input() {
            return;
        }
        self.runtime.pointer_button(x, y, button, pressed);
    }

    fn on_pointer_scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        if !self.accepts_input() {
            return;
        }
        self.runtime.pointer_scroll(x, y, dx, dy);
    }

    fn on_pointer_wheel(&mut self, event: WheelEvent) {
        if !self.accepts_input() {
            return;
        }
        self.runtime.pointer_wheel(event);
    }

    fn on_pointer_leave(&mut self) {
        self.runtime.pointer_leave();
    }

    fn on_keyboard_enter(&mut self) {
        self.runtime.set_keyboard_focus(true);
    }

    fn on_keyboard_leave(&mut self) {
        self.runtime.set_keyboard_focus(false);
    }

    fn on_key(
        &mut self,
        event: KeyEvent,
        pressed: bool,
        repeat: bool,
        _dispatcher: &ShellDispatcher,
    ) -> bool {
        if !self.accepts_input() && pressed {
            return false;
        }
        self.runtime.key_event(event, pressed, repeat)
    }

    fn on_modifiers(&mut self, mods: Mods, mod_state: KeyModifierState) {
        self.runtime.set_modifiers(mods, mod_state);
    }

    fn on_ime_focus(&mut self, entered: bool) {
        self.runtime.ime_focus(entered);
    }

    fn on_ime_preedit(&mut self, text: Option<String>, cursor_begin: i32, cursor_end: i32) {
        if !self.accepts_input() {
            return;
        }
        self.runtime.ime_preedit(text, cursor_begin, cursor_end);
    }

    fn on_ime_commit(&mut self, text: String) {
        if !self.accepts_input() {
            return;
        }
        self.runtime.ime_commit(text);
    }

    fn on_ime_delete_surrounding(&mut self, before_length: u32, after_length: u32) {
        if !self.accepts_input() {
            return;
        }
        self.runtime
            .ime_delete_surrounding(before_length, after_length);
    }

    fn ime_state(&self) -> PanelImeState {
        self.runtime.ime_state()
    }

    fn on_touch(&mut self, id: i32, phase: TouchPhase, x: f32, y: f32, time_ms: u32) {
        if !self.accepts_input() {
            return;
        }
        self.runtime.touch(id, phase, x, y, time_ms);
    }

    fn on_command(
        &mut self,
        action: &str,
        args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        self.runtime
            .apply_command(|host, _tx| host.component.on_command(action, args, dispatcher))
            .unwrap_or_else(|| Err("command hook did not run".to_owned()))
    }

    fn on_gpu_reset(&mut self) {
        self.runtime.force_full_atlas_resync();
    }

    fn on_frame_done(&mut self, slot_idx: u32, frame_seq: u32) {
        self.runtime.on_frame_done(slot_idx, frame_seq);
    }

    fn needs_frame(&self) -> bool {
        self.runtime.needs_frame()
    }

    fn require_next_commit(&mut self) {
        self.runtime.mark_commit_required();
    }

    fn step_frame(
        &mut self,
        dt: f64,
        _dispatcher: &ShellDispatcher,
    ) -> Result<Option<FrameCommitMeta>, PanelRuntimeError> {
        let glass = self.glass_spec();
        if self.is_protected() {
            self.surface.observation.revoke();
        }
        let frame = self.surface.observation.step(&mut self.runtime, dt, glass);
        if self.is_protected() {
            self.surface.observation.revoke();
        }
        frame
    }

    fn glass_spec(&self) -> PanelGlassSpec {
        let host = &self.runtime.runtime().state;
        host.component.glass_spec(&host.ctx)
    }

    fn input_region(&self) -> Option<Vec<crate::overlay_host::LogicalRect>> {
        let host = &self.runtime.runtime().state;
        if !host.component.has_custom_input_region() {
            return None;
        }
        let elements = self.runtime.runtime().elements();
        host.component.input_region(&host.ctx, &elements)
    }

    fn blur_rect(&self) -> Option<crate::surface::PanelBlurRect> {
        let host = &self.runtime.runtime().state;
        if !host.component.has_custom_blur_rect() {
            return None;
        }
        let elements = self.runtime.runtime().elements();
        host.component.blur_rect(&host.ctx, &elements)
    }

    fn desired_geometry(
        &self,
        output_size: (f32, f32),
        floating: bool,
    ) -> crate::overlay_host::LogicalRect {
        let host = &self.runtime.runtime().state;
        host.component
            .desired_geometry(&host.ctx, output_size, floating)
            .unwrap_or_else(|| self.spec().resolve_geometry(output_size, floating))
    }

    fn desired_exclusive_zone(&self, floating: bool) -> Option<(crate::surface::BarEdge, u32)> {
        let host = &self.runtime.runtime().state;
        let visible = self.is_visible();
        host.component
            .desired_exclusive_zone(&host.ctx, visible, floating)
            .unwrap_or_else(|| {
                if floating && !self.spec().placement.is_bar() {
                    return None;
                }
                self.spec().resolve_exclusive_zone(visible, floating)
            })
    }

    fn next_deadline(&self) -> Option<std::time::Instant> {
        self.runtime.runtime().state.component.next_deadline()
    }

    fn on_timer(&mut self, now: std::time::Instant, dispatcher: &ShellDispatcher) {
        let disp = dispatcher.clone();
        let _ = self
            .runtime
            .update_state(|host, _tx| host.component.on_timer(now, &disp));
    }

    fn preferred_visibility(&self) -> Option<bool> {
        self.runtime
            .runtime()
            .state
            .component
            .preferred_visibility()
    }

    fn preferred_output_name(&self) -> Option<String> {
        self.runtime
            .runtime()
            .state
            .component
            .preferred_output_name()
            .map(str::to_owned)
    }
}

#[cfg(test)]
mod tests;
