// SPDX-License-Identifier: MIT

mod types;

pub use types::{
    InputRoute, KeyStepAction, SequenceHook, SequenceOutcome, SequenceRequest, SequenceStatus,
    SequenceStep,
};

use kylver_core::{OutputId, Rect, WindowId};
use kylver_protocol::automation::command::Modifier;
use kylver_protocol::ipc::SceneTarget;
use smithay::{
    backend::input::{Axis, AxisSource, ButtonState, KeyState, Keycode},
    input::{
        keyboard::{FilterResult, ModifiersState},
        pointer::{AxisFrame, ButtonEvent, MotionEvent},
    },
    reexports::wayland_server::{Resource, backend::ObjectId, protocol::wl_surface::WlSurface},
    utils::{Logical, Point, SERIAL_COUNTER},
};

use super::{HeadlessControl, HeadlessHandle, LoopData, click};
use crate::{
    focus::FocusTarget,
    state::{KylverState, window_geometry_offset},
};
use types::dedup_modifiers;

fn session_accessible(state: &KylverState) -> bool {
    if state.core.is_locked() {
        return false;
    }
    if state.capture_blocked() {
        return false;
    }
    state.core.is_dpms_on()
}

fn keyboard_clean(state: &KylverState, surface: &WlSurface) -> bool {
    let keyboard = &state.keyboard;
    if keyboard.current_focus() != Some(FocusTarget::Wayland(surface.clone())) {
        return false;
    }
    if keyboard.is_grabbed() {
        return false;
    }
    if !keyboard.pressed_keys().is_empty() {
        return false;
    }
    keyboard.modifier_state() == ModifiersState::default()
}

fn target_surface(state: &KylverState, window: WindowId) -> Result<WlSurface, &'static str> {
    let toplevel = state
        .windows
        .get(&window)
        .and_then(|w| w.as_wayland())
        .ok_or("missing_window")?;
    let surface = toplevel.wl_surface().clone();
    if !surface.is_alive() {
        return Err("surface_gone");
    }
    Ok(surface)
}

struct WindowTarget {
    surface_id: Option<ObjectId>,
    output_id: Option<OutputId>,
    content_rect: Option<[i32; 4]>,
}

struct PixelHit {
    target: FocusTarget,
    origin: Point<f64, Logical>,
    location: Point<f64, Logical>,
}

#[derive(Clone, Debug, PartialEq)]
struct Baseline {
    window: WindowId,
    route: InputRoute,
    revision: u64,
    output_epoch: u64,
    output_id: Option<OutputId>,
    surface_id: Option<ObjectId>,
    blocking_modal: Option<SceneTarget>,
    content_rect: Option<[i32; 4]>,
}

impl Baseline {
    fn capture(state: &KylverState, request: &SequenceRequest) -> Result<Self, &'static str> {
        if !session_accessible(state) {
            return Err("session_blocked");
        }
        if state.structural_revision != request.revision {
            return Err("stale_revision");
        }
        let window = WindowId(request.window);
        let target = if request.route == InputRoute::Window {
            Self::capture_window(state, window)?
        } else {
            WindowTarget {
                surface_id: None,
                output_id: None,
                content_rect: None,
            }
        };
        Ok(Self {
            window,
            route: request.route,
            revision: state.structural_revision,
            output_epoch: u64::from(state.output_management.serial()),
            output_id: target.output_id,
            surface_id: target.surface_id,
            blocking_modal: state.blocking_modal(),
            content_rect: target.content_rect,
        })
    }

    fn capture_window(state: &KylverState, window: WindowId) -> Result<WindowTarget, &'static str> {
        let surface = target_surface(state, window)?;
        if state.core.focused_window() != Some(window) {
            return Err("target_not_ready");
        }
        if !state.is_window_visible(window) {
            return Err("target_not_ready");
        }
        if !keyboard_clean(state, &surface) {
            return Err("target_not_ready");
        }
        Ok(WindowTarget {
            surface_id: Some(surface.id()),
            output_id: state.core.output_for_window(window),
            content_rect: window_content_bounds(state, window),
        })
    }

    fn verify(&self, state: &KylverState) -> Result<(), &'static str> {
        if !session_accessible(state) {
            return Err("session_blocked");
        }
        if u64::from(state.output_management.serial()) != self.output_epoch {
            return Err("output_epoch_changed");
        }
        if state.blocking_modal() != self.blocking_modal {
            return Err("modal_changed");
        }
        if self.route == InputRoute::Compositor {
            return Ok(());
        }
        self.verify_window(state)
    }

    fn verify_window(&self, state: &KylverState) -> Result<(), &'static str> {
        if state.structural_revision != self.revision {
            return Err("revision_changed");
        }
        if state.core.focused_window() != Some(self.window) {
            return Err("focus_lost");
        }
        if !state.is_window_visible(self.window) {
            return Err("focus_lost");
        }
        if state.core.output_for_window(self.window) != self.output_id {
            return Err("output_changed");
        }
        let surface = target_surface(state, self.window)?;
        if Some(surface.id()) != self.surface_id {
            return Err("surface_replaced");
        }
        if state.keyboard.current_focus() != Some(FocusTarget::Wayland(surface)) {
            return Err("keyboard_focus_lost");
        }
        if window_content_bounds(state, self.window) != self.content_rect {
            return Err("geometry_changed");
        }
        Ok(())
    }
}

fn window_content_bounds(state: &KylverState, window: WindowId) -> Option<[i32; 4]> {
    let pose = state.visual_pose(window)?;
    let content = crate::ssd_input::window_content_insets(
        state,
        window,
        kylver_ssd::SsdNegotiationPolicy::default(),
    )
    .content_rect(pose.rect);
    Some([
        content.x.round() as i32,
        content.y.round() as i32,
        content.width.max(0.0).round() as i32,
        content.height.max(0.0).round() as i32,
    ])
}

fn window_pixel_point(state: &KylverState, window: WindowId, point: [u32; 2]) -> Option<PixelHit> {
    let pose = state.visual_pose(window)?;
    let root = state.windows.get(&window)?.as_wayland()?.wl_surface();
    let geo = window_geometry_offset(root);
    let content: Rect = crate::ssd_input::window_content_insets(
        state,
        window,
        kylver_ssd::SsdNegotiationPolicy::default(),
    )
    .content_rect(pose.rect);
    let (dx, dy) = state.resize_anchor_offset_for_window(window, content);
    let origin: Point<f64, Logical> = (
        f64::from((content.x + dx).round()) - f64::from(geo.x),
        f64::from((content.y + dy).round()) - f64::from(geo.y),
    )
        .into();
    let offset: Point<f64, Logical> = (f64::from(point[0]) + 0.5, f64::from(point[1]) + 0.5).into();
    let location = origin + offset;
    let in_x = (f64::from(content.x)..f64::from(content.x + content.width)).contains(&location.x);
    let in_y = (f64::from(content.y)..f64::from(content.y + content.height)).contains(&location.y);
    (in_x && in_y).then(|| PixelHit {
        target: FocusTarget::Wayland(root.clone()),
        origin,
        location,
    })
}

fn update_held(list: &mut Vec<u32>, code: u32, pressed: bool) {
    if pressed {
        if !list.contains(&code) {
            list.push(code);
        }
    } else {
        list.retain(|&item| item != code);
    }
}

struct KeyCommand<'a> {
    key: u32,
    modifiers: &'a [Modifier],
    action: KeyStepAction,
}

impl HeadlessHandle {
    pub fn send_input_sequence(&self, request: SequenceRequest) -> anyhow::Result<SequenceOutcome> {
        self.request(
            |reply| HeadlessControl::Sequence { request, reply },
            "headless compositor exited during input sequence",
        )
    }

    pub fn set_window_modal(&self, dialog: WindowId, parent: WindowId) -> anyhow::Result<bool> {
        self.request(
            |reply| HeadlessControl::SetWindowModal {
                dialog,
                parent,
                reply,
            },
            "headless compositor exited while setting modal state",
        )
    }

    pub fn set_session_locked(&self, locked: bool) -> anyhow::Result<bool> {
        self.request(
            |reply| HeadlessControl::SetSessionLocked { locked, reply },
            "headless compositor exited while setting lock state",
        )
    }
}

struct SequenceRunner<'a> {
    loop_data: &'a mut LoopData,
    baseline: Baseline,
    held_keys: Vec<u32>,
    held_buttons: Vec<u32>,
    partial_events: usize,
}

impl SequenceRunner<'_> {
    fn emit_key(&mut self, code: u32, pressed: bool) {
        let time = self.loop_data.input_time_ms();
        let state = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        let keycode = Keycode::new(code.saturating_add(8));
        if self.baseline.route == InputRoute::Compositor {
            self.loop_data.state.handle_key_event(keycode, state, time);
        } else {
            let keyboard = self.loop_data.state.keyboard.clone();
            keyboard.input::<(), _>(
                &mut self.loop_data.state,
                keycode,
                state,
                SERIAL_COUNTER.next_serial(),
                time,
                |_, _, _| FilterResult::Forward,
            );
        }
        update_held(&mut self.held_keys, code, pressed);
        self.partial_events += 1;
    }

    fn emit_button(&mut self, button: u32, pressed: bool) {
        let time = self.loop_data.input_time_ms();
        let state = if pressed {
            ButtonState::Pressed
        } else {
            ButtonState::Released
        };
        let pointer = self.loop_data.state.pointer.clone();
        pointer.button(
            &mut self.loop_data.state,
            &ButtonEvent {
                button,
                state,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(&mut self.loop_data.state);
        update_held(&mut self.held_buttons, button, pressed);
        self.partial_events += 1;
    }

    fn emit_motion(&mut self, point: [u32; 2]) -> Result<(), &'static str> {
        let hit = window_pixel_point(&self.loop_data.state, self.baseline.window, point)
            .ok_or("pointer_out_of_bounds")?;
        let time = self.loop_data.input_time_ms();
        let pointer = self.loop_data.state.pointer.clone();
        self.loop_data.state.pointer_location = hit.location;
        let focus = Some((hit.target, hit.origin));
        self.loop_data
            .state
            .record_pointer_motion_target(focus.as_ref(), hit.location);
        pointer.motion(
            &mut self.loop_data.state,
            focus,
            &MotionEvent {
                location: hit.location,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(&mut self.loop_data.state);
        self.partial_events += 1;
        Ok(())
    }

    fn emit_scroll(&mut self, point: [u32; 2], steps: [i32; 2]) -> Result<(), &'static str> {
        self.emit_motion(point)?;
        let time = self.loop_data.input_time_ms();
        let pointer = self.loop_data.state.pointer.clone();
        let mut frame = AxisFrame::new(time).source(AxisSource::Wheel);
        for (axis, delta) in [Axis::Horizontal, Axis::Vertical].into_iter().zip(steps) {
            if delta != 0 {
                frame = frame
                    .value(axis, f64::from(delta) * 15.)
                    .v120(axis, delta * 120);
            }
        }
        pointer.axis(&mut self.loop_data.state, frame);
        pointer.frame(&mut self.loop_data.state);
        self.partial_events += 1;
        Ok(())
    }

    fn press_unheld(&mut self, codes: &[u32]) -> Vec<u32> {
        let mut pushed = Vec::new();
        for &code in codes {
            if !self.held_keys.contains(&code) {
                self.emit_key(code, true);
                pushed.push(code);
            }
        }
        pushed
    }

    fn release_keys(&mut self, codes: &[u32]) {
        for &code in codes.iter().rev() {
            if self.held_keys.contains(&code) {
                self.emit_key(code, false);
            }
        }
    }

    fn release_all(&mut self) -> bool {
        let released = !self.held_buttons.is_empty() || !self.held_keys.is_empty();
        let buttons: Vec<u32> = self.held_buttons.drain(..).rev().collect();
        let keys: Vec<u32> = self.held_keys.drain(..).rev().collect();
        for button in buttons {
            self.emit_button(button, false);
        }
        for key in keys {
            self.emit_key(key, false);
        }
        released
    }

    fn apply_hook(&mut self, hook: SequenceHook) {
        let state = &mut self.loop_data.state;
        let window = self.baseline.window;
        match hook {
            SequenceHook::LockSession => state.dispatch(kylver_core::Action::LockSession),
            SequenceHook::RevokeFocus => {
                let keyboard = state.keyboard.clone();
                keyboard.set_focus(state, None, SERIAL_COUNTER.next_serial());
            }
            SequenceHook::MarkModal => {
                state.modal_windows.insert(window);
            }
            SequenceHook::ShiftWindow { dx, dy } => shift_window(state, window, dx, dy),
            SequenceHook::BumpRevision => state.bump_structure(),
        }
    }

    fn pointer_allowed(&self) -> Result<(), &'static str> {
        if self.baseline.route == InputRoute::Compositor {
            return Ok(());
        }
        if click::pointer_blocked(&self.loop_data.state) {
            return Err("pointer_blocked");
        }
        Ok(())
    }

    fn run_key(&mut self, cmd: KeyCommand<'_>) -> Result<(), &'static str> {
        let mods = dedup_modifiers(cmd.modifiers);
        match cmd.action {
            KeyStepAction::Down => {
                self.press_unheld(&mods);
                self.baseline.verify(&self.loop_data.state)?;
                self.emit_key(cmd.key, true);
            }
            KeyStepAction::Up => {
                self.emit_key(cmd.key, false);
                self.release_keys(&mods);
            }
            KeyStepAction::Tap => {
                let pushed = self.press_unheld(&mods);
                self.baseline.verify(&self.loop_data.state)?;
                self.emit_key(cmd.key, true);
                self.emit_key(cmd.key, false);
                self.release_keys(&pushed);
            }
        }
        Ok(())
    }

    fn execute_step(&mut self, step: &SequenceStep) -> Result<(), &'static str> {
        match step {
            SequenceStep::Key {
                key,
                modifiers,
                action,
                ..
            } => self.run_key(KeyCommand {
                key: *key,
                modifiers,
                action: *action,
            }),
            SequenceStep::PointerMotion { point, .. } => {
                self.pointer_allowed()?;
                self.emit_motion(*point)
            }
            SequenceStep::PointerButton {
                button, pressed, ..
            } => {
                if *pressed {
                    self.pointer_allowed()?;
                }
                self.emit_button(*button, *pressed);
                Ok(())
            }
            SequenceStep::PointerScroll { point, steps, .. } => {
                self.pointer_allowed()?;
                self.emit_scroll(*point, *steps)
            }
            SequenceStep::WaitMs { ms, .. } => self.wait_ms(*ms),
        }
    }

    fn wait_ms(&mut self, ms: u64) -> Result<(), &'static str> {
        if ms > 0 && self.loop_data.advance_animations(ms).is_none() {
            return Err("wait_unavailable");
        }
        Ok(())
    }

    fn finish_interrupted(&mut self, completed: usize, reason: &'static str) -> SequenceOutcome {
        let partial = self.partial_events;
        let released = self.release_all();
        SequenceOutcome::interrupted(completed, partial, released, reason)
    }
}

fn shift_window(state: &mut KylverState, window: WindowId, dx: i32, dy: i32) {
    let Some(pose) = state.visual_pose(window) else {
        state.bump_structure();
        return;
    };
    let rect = Rect::new(
        pose.rect.x + dx as f32,
        pose.rect.y + dy as f32,
        pose.rect.width,
        pose.rect.height,
    );
    state.dispatch(kylver_core::Action::SetFloatingRect { id: window, rect });
}

impl LoopData {
    pub(super) fn run_sequence(&mut self, request: SequenceRequest) -> SequenceOutcome {
        if let Err(reason) = request.validate() {
            return SequenceOutcome::blocked(reason);
        }
        let baseline = match Baseline::capture(&self.state, &request) {
            Ok(baseline) => baseline,
            Err(reason) => return SequenceOutcome::blocked(reason),
        };
        if request.dry_run {
            return SequenceOutcome::accepted(0, 0, false);
        }
        let mut runner = SequenceRunner {
            loop_data: self,
            baseline,
            held_keys: Vec::new(),
            held_buttons: Vec::new(),
            partial_events: 0,
        };
        let mut completed = 0;
        for step in &request.steps {
            if let Some(hook) = step.hook() {
                runner.apply_hook(hook);
            }
            if let Err(reason) = runner.baseline.verify(&runner.loop_data.state) {
                return runner.finish_interrupted(completed, reason);
            }
            if let Err(reason) = runner.execute_step(step) {
                return runner.finish_interrupted(completed, reason);
            }
            completed += 1;
        }
        let partial = runner.partial_events;
        let released = runner.release_all();
        SequenceOutcome::accepted(completed, partial, released)
    }

    pub(super) fn set_window_modal(&mut self, dialog: WindowId, parent: WindowId) -> bool {
        if dialog == parent {
            return false;
        }
        if self.state.core.window(dialog).is_none() || self.state.core.window(parent).is_none() {
            return false;
        }
        self.state.modal_windows.insert(dialog);
        self.state.headless_modal_parents.insert(dialog, parent);
        self.state.sync_core_modal_parents();
        self.state.bump_structure();
        true
    }

    pub(super) fn set_session_locked(&mut self, locked: bool) -> bool {
        let action = if locked {
            kylver_core::Action::LockSession
        } else {
            kylver_core::Action::SessionUnlocked
        };
        self.state.dispatch(action);
        self.state.core.is_locked() == locked
    }
}
