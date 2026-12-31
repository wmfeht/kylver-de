// SPDX-License-Identifier: MIT

use kylver_core::{Rect, WindowId};
use kylver_protocol::automation::ErrorCode;
#[cfg(test)]
use kylver_protocol::automation::command::{Event, Route, ScrollPx};
use kylver_protocol::automation::command::{KeyAction, Modifier};
use kylver_protocol::ipc::SceneTarget;
#[cfg(test)]
use smithay::backend::input::{Axis, AxisSource};
use smithay::backend::input::{ButtonState, KeyState, Keycode};
use smithay::input::keyboard::{FilterResult, Keysym, Layout, xkb};
#[cfg(test)]
use smithay::input::pointer::AxisFrame;
use smithay::input::pointer::{ButtonEvent, MotionEvent};
use smithay::reexports::wayland_server::{Resource, backend::ObjectId};
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use smithay::wayland::seat::WaylandFocus;

use super::{
    ActionError, InputPerformGrant, check_modal_unblocked, check_revision_and_epoch,
    check_session_accessible, validate_live_output, verify_content_frame, verify_window_identity,
};
#[cfg(test)]
use super::{ActionReply, ActionResult};
use crate::focus::FocusTarget;
use crate::state::KylverState;

pub(super) const BTN_LEFT: u32 = 0x110;
pub(super) const BTN_RIGHT: u32 = 0x111;
pub(super) const BTN_MIDDLE: u32 = 0x112;
const KEY_LEFTSHIFT: u32 = 42 + 8;
const KEY_LEFTCTRL: u32 = 29 + 8;
const KEY_LEFTALT: u32 = 56 + 8;
const KEY_LEFTMETA: u32 = 125 + 8;

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ipc::broker) struct InputPerformRequest {
    pub(in crate::ipc::broker) route: Option<Route>,
    pub(in crate::ipc::broker) events: Vec<Event>,
}

pub(in crate::ipc::broker) struct InputCtx<'a> {
    pub(in crate::ipc::broker) state: &'a mut KylverState,
    pub(in crate::ipc::broker) grant: &'a InputPerformGrant,
    pub(in crate::ipc::broker) tracker: &'a mut InputTracker,
    pub(in crate::ipc::broker) peer_alive: &'a dyn Fn() -> bool,
}

pub(super) struct WindowGeometry {
    pub(super) win_rect: Rect,
    out_rect: Rect,
    #[cfg(test)]
    scale: f64,
}

struct RawHit {
    target: FocusTarget,
    origin: Point<f64, Logical>,
    hit_window: Option<WindowId>,
    location: Point<f64, Logical>,
}

pub(super) struct HitPoint {
    target: FocusTarget,
    origin: Point<f64, Logical>,
    location: Point<f64, Logical>,
}

fn update_held<T: Copy + PartialEq>(list: &mut Vec<T>, item: T, pressed: bool) {
    if pressed {
        if !list.contains(&item) {
            list.push(item);
        }
    } else {
        list.retain(|&held| held != item);
    }
}

struct HeldSnapshot {
    keys: Vec<Keycode>,
    buttons: Vec<u32>,
    target_surface: Option<ObjectId>,
}

#[derive(Default)]
pub(in crate::ipc::broker) struct InputTracker {
    held_keys: Vec<Keycode>,
    held_buttons: Vec<u32>,
    last_pointer_pt: Option<Point<f64, Logical>>,
    target_surface: Option<ObjectId>,
}

impl InputTracker {
    pub(super) fn has_held(&self) -> bool {
        !self.held_keys.is_empty() || !self.held_buttons.is_empty()
    }

    pub(super) fn held_target(&self) -> Option<&ObjectId> {
        self.has_held().then_some(self.target_surface.as_ref())?
    }

    #[cfg(test)]
    pub(super) fn held_counts(&self) -> (usize, usize) {
        (self.held_keys.len(), self.held_buttons.len())
    }

    fn take_held(&mut self) -> HeldSnapshot {
        self.last_pointer_pt = None;
        HeldSnapshot {
            keys: self.held_keys.drain(..).rev().collect(),
            buttons: self.held_buttons.drain(..).rev().collect(),
            target_surface: self.target_surface.take(),
        }
    }

    pub(super) fn release_all(&mut self, state: &mut KylverState) {
        let time_ms = state.elapsed_ms();
        let held = self.take_held();

        if state.core.is_locked() {
            if !held.keys.is_empty() {
                state.reset_keyboard_modifiers();
            }
            state.prepare_seat_for_locked_release(time_ms);
            return;
        }
        release_unlocked_inputs(state, &held, time_ms);
        state.prepare_seat_for_exclusive_overlay(time_ms);
    }
}

fn focus_matches_grant(target: Option<FocusTarget>, expected_surface: Option<&ObjectId>) -> bool {
    let Some(expected) = expected_surface else {
        return false;
    };
    target.and_then(|t| t.wl_surface().map(|s| s.id())).as_ref() == Some(expected)
}

fn release_unlocked_keys(state: &mut KylverState, keys: &[Keycode], time_ms: u32, forward: bool) {
    let keyboard = state.keyboard.clone();
    for &code in keys {
        let serial = SERIAL_COUNTER.next_serial();
        let _ = keyboard.input::<(), _>(
            state,
            code,
            KeyState::Released,
            serial,
            time_ms,
            |_, _, _| {
                if forward {
                    FilterResult::Forward
                } else {
                    FilterResult::Intercept(())
                }
            },
        );
    }
    state.modifiers = keyboard.modifier_state();
}

fn release_unlocked_inputs(state: &mut KylverState, held: &HeldSnapshot, time_ms: u32) {
    let shell_safe = !state.shell.protected_visible() && !state.has_exclusive_keyboard_overlay();
    let target = held.target_surface.as_ref();
    let keyboard_matches =
        shell_safe && focus_matches_grant(state.keyboard.current_focus(), target);
    let pointer_matches = shell_safe && focus_matches_grant(state.pointer.current_focus(), target);

    if !held.keys.is_empty() {
        release_unlocked_keys(state, &held.keys, time_ms, keyboard_matches);
    }
    if pointer_matches {
        for &button in &held.buttons {
            dispatch_pointer_event(state, time_ms, |pointer, state, serial, time| {
                pointer.button(
                    state,
                    &ButtonEvent {
                        button,
                        state: ButtonState::Released,
                        serial,
                        time,
                    },
                );
            });
        }
    }
}

const fn modifier_keycode(modifier: Modifier) -> Keycode {
    match modifier {
        Modifier::Ctrl => Keycode::new(KEY_LEFTCTRL),
        Modifier::Alt => Keycode::new(KEY_LEFTALT),
        Modifier::Shift => Keycode::new(KEY_LEFTSHIFT),
        Modifier::Super => Keycode::new(KEY_LEFTMETA),
    }
}

fn send_synthetic_key(ctx: &mut InputCtx<'_>, code: Keycode, transition: KeyState) {
    let keyboard = ctx.state.keyboard.clone();
    let serial = SERIAL_COUNTER.next_serial();
    let time_ms = ctx.state.elapsed_ms();
    // Forward directly through Smithay's keyboard handle so live global shortcuts never run.
    let _ = keyboard.input::<(), _>(ctx.state, code, transition, serial, time_ms, |_, _, _| {
        FilterResult::Forward
    });
    ctx.state.modifiers = keyboard.modifier_state();
    if transition == KeyState::Pressed {
        ctx.tracker.target_surface = Some(ctx.grant.surface_id.clone());
    }
    update_held(
        &mut ctx.tracker.held_keys,
        code,
        transition == KeyState::Pressed,
    );
}

pub(super) fn dispatch_pointer_event(
    state: &mut KylverState,
    time_ms: u32,
    emit: impl FnOnce(
        &smithay::input::pointer::PointerHandle<KylverState>,
        &mut KylverState,
        smithay::utils::Serial,
        u32,
    ),
) {
    let pointer = state.pointer.clone();
    let serial = SERIAL_COUNTER.next_serial();
    emit(&pointer, state, serial, time_ms);
    pointer.frame(state);
}

pub(super) fn send_pointer_motion(ctx: &mut InputCtx<'_>, hit: HitPoint) {
    let time_ms = ctx.state.elapsed_ms();
    let location = hit.location;
    let focus = Some((hit.target, hit.origin));
    dispatch_pointer_event(ctx.state, time_ms, |pointer, state, serial, time| {
        pointer.motion(
            state,
            focus,
            &MotionEvent {
                location,
                serial,
                time,
            },
        );
    });
    ctx.tracker.last_pointer_pt = Some(location);
}

pub(super) fn send_pointer_button(ctx: &mut InputCtx<'_>, button: u32, transition: ButtonState) {
    let time_ms = ctx.state.elapsed_ms();
    dispatch_pointer_event(ctx.state, time_ms, |pointer, state, serial, time| {
        pointer.button(
            state,
            &ButtonEvent {
                button,
                state: transition,
                serial,
                time,
            },
        );
    });
    if transition == ButtonState::Pressed {
        ctx.tracker.target_surface = Some(ctx.grant.surface_id.clone());
    }
    update_held(
        &mut ctx.tracker.held_buttons,
        button,
        transition == ButtonState::Pressed,
    );
}

#[cfg(test)]
fn send_pointer_wheel(state: &mut KylverState, steps: [i32; 2]) {
    let time_ms = state.elapsed_ms();
    let mut frame = AxisFrame::new(time_ms).source(AxisSource::Wheel);
    for (axis, delta) in [Axis::Horizontal, Axis::Vertical].into_iter().zip(steps) {
        if delta != 0 {
            frame = frame
                .value(axis, f64::from(delta) * 15.0)
                .v120(axis, delta * 120);
        }
    }
    dispatch_pointer_event(state, time_ms, |pointer, state, _, _| {
        pointer.axis(state, frame);
    });
}

pub(super) fn verify_common_precondition(ctx: &InputCtx<'_>) -> Result<(), ActionError> {
    if !(ctx.peer_alive)() {
        return Err(ActionError::new(
            ErrorCode::Interrupted,
            "client disconnected",
        ));
    }
    check_session_accessible(ctx.state)?;
    if ctx.state.has_exclusive_keyboard_overlay() {
        return Err(ActionError::new(
            ErrorCode::ProtectedSurface,
            "exclusive shell overlay owns seat focus",
        ));
    }
    if ctx.state.core.is_overview_active() {
        return Err(ActionError::new(ErrorCode::Blocked, "overview is active"));
    }
    check_revision_and_epoch(
        ctx.state,
        ctx.grant.structural_revision,
        ctx.grant.output_epoch,
    )?;
    validate_live_output(ctx.state, ctx.grant.output_id)?;
    let visible = ctx.state.core.is_window_visible(ctx.grant.window);
    if !visible || ctx.state.core.output_for_window(ctx.grant.window) != Some(ctx.grant.output_id) {
        return Err(ActionError::new(
            ErrorCode::StaleTarget,
            "authorized window is not visible on its granted output",
        ));
    }
    let surface = verify_window_identity(
        ctx.state,
        ctx.grant.window,
        &ctx.grant.surface_id,
        ctx.grant.kind,
    )?;
    verify_content_frame(&surface, ctx.grant.expected_content_seq)?;
    check_modal_unblocked(ctx.state, ctx.grant.window)?;
    Ok(())
}

fn verify_keyboard_owner(ctx: &InputCtx<'_>) -> Result<(), ActionError> {
    if ctx.state.core.focused_window() != Some(ctx.grant.window) {
        return Err(ActionError::new(
            ErrorCode::Blocked,
            "authorized window is not focused",
        ));
    }
    let expected = SceneTarget::Window {
        window_id: ctx.grant.window.0,
    };
    if ctx.state.keyboard_owner() != Some(expected) {
        return Err(ActionError::new(
            ErrorCode::Blocked,
            "authorized window does not own keyboard focus",
        ));
    }
    let focus_surface_id = ctx
        .state
        .keyboard
        .current_focus()
        .and_then(|target| target.wl_surface().map(|s| s.id()));
    if focus_surface_id.as_ref() != Some(&ctx.grant.surface_id) {
        return Err(ActionError::new(
            ErrorCode::StaleTarget,
            "keyboard focus surface does not match grant",
        ));
    }
    Ok(())
}

pub(super) fn window_geometry(
    state: &KylverState,
    window: WindowId,
) -> Result<WindowGeometry, ActionError> {
    let pose = state
        .visual_pose(window)
        .ok_or_else(|| ActionError::new(ErrorCode::Blocked, "window has no visual pose"))?;
    let identity_transform = (pose.scale - 1.0).abs() <= 1e-4 && pose.rotation.abs() <= 1e-4;
    if pose.hidden || !identity_transform {
        return Err(ActionError::new(
            ErrorCode::Blocked,
            "window is hidden or transformed",
        ));
    }
    if pose.opacity <= 0.01 {
        return Err(ActionError::new(ErrorCode::Blocked, "window is not opaque"));
    }
    let output_id = state
        .core
        .output_for_window(window)
        .ok_or_else(|| ActionError::new(ErrorCode::StaleTarget, "window has no output"))?;
    let output = state
        .outputs
        .get(output_id)
        .ok_or_else(|| ActionError::new(ErrorCode::NotFound, "output not found"))?;
    if output.info.scale_120 == 0 {
        return Err(ActionError::new(
            ErrorCode::StaleTarget,
            "output has invalid scale",
        ));
    }
    let width = (pose.rect.width * pose.scale).max(0.0);
    let height = (pose.rect.height * pose.scale).max(0.0);
    let x = pose.rect.x + (pose.rect.width - width) * pose.anchor.x;
    let y = pose.rect.y + (pose.rect.height - height) * pose.anchor.y;
    Ok(WindowGeometry {
        win_rect: Rect::new(x, y, width, height),
        out_rect: output.logical_rect,
        #[cfg(test)]
        scale: f64::from(output.info.scale_120) / 120.0,
    })
}

#[cfg(test)]
fn map_and_hit_test_px(ctx: &InputCtx<'_>, px: [u32; 2]) -> Result<HitPoint, ActionError> {
    let geom = window_geometry(ctx.state, ctx.grant.window)?;
    let pt = Point::from((
        f64::from(geom.win_rect.x) + f64::from(px[0]) / geom.scale,
        f64::from(geom.win_rect.y) + f64::from(px[1]) / geom.scale,
    ));
    hit_test_logical_point(ctx.state, ctx.grant.window, &geom, pt)
}

pub(super) fn hit_test_logical_point(
    state: &KylverState,
    window: WindowId,
    geom: &WindowGeometry,
    pt: Point<f64, Logical>,
) -> Result<HitPoint, ActionError> {
    let lx = pt.x as f32;
    let ly = pt.y as f32;
    if !geom.win_rect.contains(lx, ly) || !geom.out_rect.contains(lx, ly) {
        return Err(ActionError::new(
            ErrorCode::Blocked,
            "target point is clipped outside window or output bounds",
        ));
    }
    let Some((target, origin, hit_window)) = state.surface_under_point_with_window(pt) else {
        return Err(ActionError::new(
            ErrorCode::Blocked,
            "target point is occluded or empty",
        ));
    };
    classify_hit(
        state,
        window,
        RawHit {
            target,
            origin,
            hit_window,
            location: pt,
        },
    )
}

fn classify_hit(
    state: &KylverState,
    window: WindowId,
    raw: RawHit,
) -> Result<HitPoint, ActionError> {
    if matches!(raw.target, FocusTarget::LockSurface(_)) {
        return Err(ActionError::new(
            ErrorCode::SessionLocked,
            "target point hits lock surface",
        ));
    }
    if let FocusTarget::ShellPanel(ref surf) = raw.target {
        let protected = state
            .shell
            .panel_for_surface(surf)
            .is_some_and(|p| p.protection.blocked());
        if protected {
            return Err(ActionError::new(
                ErrorCode::ProtectedSurface,
                "target point hits protected panel",
            ));
        }
        return Err(ActionError::new(
            ErrorCode::Blocked,
            "target point is occluded by shell panel",
        ));
    }
    if matches!(raw.target, FocusTarget::LayerSurface(_)) {
        return Err(ActionError::new(
            ErrorCode::Blocked,
            "target point is occluded by layer surface",
        ));
    }
    if raw.hit_window != Some(window) {
        return Err(ActionError::new(
            ErrorCode::Blocked,
            "target point is occluded by another window",
        ));
    }
    Ok(HitPoint {
        target: raw.target,
        origin: raw.origin,
        location: raw.location,
    })
}

fn unshifted_ascii_for_char(ch: char) -> (char, bool) {
    match ch {
        'A'..='Z' => (ch.to_ascii_lowercase(), true),
        '!' => ('1', true),
        '@' => ('2', true),
        '#' => ('3', true),
        '$' => ('4', true),
        '%' => ('5', true),
        '^' => ('6', true),
        '&' => ('7', true),
        '*' => ('8', true),
        '(' => ('9', true),
        ')' => ('0', true),
        '_' => ('-', true),
        '+' => ('=', true),
        '{' => ('[', true),
        '}' => (']', true),
        '|' => ('\\', true),
        ':' => (';', true),
        '"' => ('\'', true),
        '<' => (',', true),
        '>' => ('.', true),
        '?' => ('/', true),
        '~' => ('`', true),
        _ => (ch, false),
    }
}

fn normalize_key_name(name: &str) -> &str {
    match name {
        "Enter" => "Return",
        "Backspace" => "BackSpace",
        "Space" => "space",
        "Esc" => "Escape",
        other => other,
    }
}

fn find_keycode_for_sym(state: &mut KylverState, sym: Keysym) -> Option<Keycode> {
    let keyboard = state.keyboard.clone();
    keyboard.with_xkb_state(state, |ctx| {
        let xkb = ctx.xkb().lock().unwrap_or_else(|e| e.into_inner());
        let layout: Layout = xkb.active_layout();
        for raw in 8..=255_u32 {
            let code = Keycode::new(raw);
            if xkb.raw_syms_for_key_in_layout(code, layout).contains(&sym) {
                return Some(code);
            }
        }
        None
    })
}

fn resolve_key(state: &mut KylverState, name: &str) -> Result<(Keycode, bool), ActionError> {
    let normalized = normalize_key_name(name);
    for flags in [xkb::KEYSYM_NO_FLAGS, xkb::KEYSYM_CASE_INSENSITIVE] {
        let sym = xkb::keysym_from_name(normalized, flags);
        if sym.raw() != xkb::keysyms::KEY_NoSymbol
            && let Some(code) = find_keycode_for_sym(state, sym)
        {
            return Ok((code, false));
        }
    }
    let mut chars = name.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        return resolve_char(state, ch);
    }
    Err(ActionError::new(
        ErrorCode::InvalidArgument,
        format!("unknown key `{name}`"),
    ))
}

fn resolve_char(state: &mut KylverState, ch: char) -> Result<(Keycode, bool), ActionError> {
    let direct = xkb::utf32_to_keysym(ch as u32);
    if direct.raw() != xkb::keysyms::KEY_NoSymbol
        && let Some(code) = find_keycode_for_sym(state, direct)
    {
        return Ok((code, false));
    }
    let (base, shift) = unshifted_ascii_for_char(ch);
    let base_sym = xkb::utf32_to_keysym(base as u32);
    if base_sym.raw() != xkb::keysyms::KEY_NoSymbol
        && let Some(code) = find_keycode_for_sym(state, base_sym)
    {
        return Ok((code, shift));
    }
    Err(ActionError::new(
        ErrorCode::InvalidArgument,
        format!("unmappable character `{ch}`"),
    ))
}

fn collect_mod_codes(mods: &[Modifier], needs_shift: bool) -> Vec<Keycode> {
    let mut codes: Vec<Keycode> = mods.iter().copied().map(modifier_keycode).collect();
    if needs_shift && !codes.contains(&Keycode::new(KEY_LEFTSHIFT)) {
        codes.push(Keycode::new(KEY_LEFTSHIFT));
    }
    codes
}

fn press_missing_modifiers(ctx: &mut InputCtx<'_>, mod_codes: &[Keycode]) -> Vec<Keycode> {
    let mut pressed = Vec::new();
    for &mod_code in mod_codes {
        if !ctx.tracker.held_keys.contains(&mod_code) {
            send_synthetic_key(ctx, mod_code, KeyState::Pressed);
            pressed.push(mod_code);
        }
    }
    pressed
}

fn release_held_modifiers(ctx: &mut InputCtx<'_>, mod_codes: &[Keycode]) {
    for &mod_code in mod_codes.iter().rev() {
        if ctx.tracker.held_keys.contains(&mod_code) {
            send_synthetic_key(ctx, mod_code, KeyState::Released);
        }
    }
}

pub(super) fn deliver_key_event(
    ctx: &mut InputCtx<'_>,
    key: &str,
    mods: &[Modifier],
    action: Option<KeyAction>,
) -> Result<(), ActionError> {
    verify_keyboard_owner(ctx)?;
    let (code, needs_shift) = resolve_key(ctx.state, key)?;
    let mut mod_codes = collect_mod_codes(mods, needs_shift);
    mod_codes.retain(|&mod_code| mod_code != code);
    match action.unwrap_or(KeyAction::Press) {
        KeyAction::Down => {
            let _ = press_missing_modifiers(ctx, &mod_codes);
            send_synthetic_key(ctx, code, KeyState::Pressed);
        }
        KeyAction::Up => {
            if ctx.tracker.held_keys.contains(&code) {
                send_synthetic_key(ctx, code, KeyState::Released);
            }
            release_held_modifiers(ctx, &mod_codes);
        }
        KeyAction::Press => {
            let pressed = press_missing_modifiers(ctx, &mod_codes);
            send_synthetic_key(ctx, code, KeyState::Pressed);
            send_synthetic_key(ctx, code, KeyState::Released);
            release_held_modifiers(ctx, &pressed);
        }
    }
    Ok(())
}

pub(super) fn deliver_text_event(ctx: &mut InputCtx<'_>, text: &str) -> Result<(), ActionError> {
    if text.is_empty() || text.contains('\0') {
        return Err(ActionError::new(
            ErrorCode::InvalidArgument,
            "invalid text payload",
        ));
    }
    let shift_code = [Keycode::new(KEY_LEFTSHIFT)];
    for ch in text.chars() {
        verify_common_precondition(ctx)?;
        verify_keyboard_owner(ctx)?;
        let (code, shift) = resolve_char(ctx.state, ch)?;
        let pressed = if shift {
            press_missing_modifiers(ctx, &shift_code)
        } else {
            Vec::new()
        };
        send_synthetic_key(ctx, code, KeyState::Pressed);
        send_synthetic_key(ctx, code, KeyState::Released);
        release_held_modifiers(ctx, &pressed);
    }
    Ok(())
}

#[cfg(test)]
fn deliver_click_px(ctx: &mut InputCtx<'_>, px: [u32; 2]) -> Result<(), ActionError> {
    let hit = map_and_hit_test_px(ctx, px)?;
    send_pointer_motion(ctx, hit);
    send_pointer_button(ctx, BTN_LEFT, ButtonState::Pressed);
    send_pointer_button(ctx, BTN_LEFT, ButtonState::Released);
    Ok(())
}

#[cfg(test)]
fn deliver_wheel(ctx: &mut InputCtx<'_>, steps: [i32; 2]) -> Result<(), ActionError> {
    if !ScrollPx::valid_steps(steps) {
        return Err(ActionError::new(
            ErrorCode::InvalidArgument,
            "invalid wheel steps",
        ));
    }
    let geom = window_geometry(ctx.state, ctx.grant.window)?;
    let pt = ctx
        .tracker
        .last_pointer_pt
        .filter(|p| geom.win_rect.contains(p.x as f32, p.y as f32))
        .unwrap_or_else(|| {
            Point::from((
                f64::from(geom.win_rect.x + geom.win_rect.width * 0.5),
                f64::from(geom.win_rect.y + geom.win_rect.height * 0.5),
            ))
        });
    let hit = hit_test_logical_point(ctx.state, ctx.grant.window, &geom, pt)?;
    send_pointer_motion(ctx, hit);
    send_pointer_wheel(ctx.state, steps);
    Ok(())
}

#[cfg(test)]
fn deliver_drag_px(
    ctx: &mut InputCtx<'_>,
    start: [u32; 2],
    end: [u32; 2],
) -> Result<(), ActionError> {
    if start == end {
        return Err(ActionError::new(
            ErrorCode::InvalidArgument,
            "drag_px start and end must differ",
        ));
    }
    let start_hit = map_and_hit_test_px(ctx, start)?;
    let _ = map_and_hit_test_px(ctx, end)?;
    send_pointer_motion(ctx, start_hit);
    send_pointer_button(ctx, BTN_LEFT, ButtonState::Pressed);

    let mid = [start[0].midpoint(end[0]), start[1].midpoint(end[1])];
    for step in [mid, end] {
        verify_common_precondition(ctx)?;
        let hit = map_and_hit_test_px(ctx, step)?;
        send_pointer_motion(ctx, hit);
    }
    send_pointer_button(ctx, BTN_LEFT, ButtonState::Released);
    Ok(())
}

#[cfg(test)]
fn dispatch_single_event(ctx: &mut InputCtx<'_>, event: Event) -> Result<(), ActionError> {
    verify_common_precondition(ctx)?;
    match event {
        Event::Text { text } => deliver_text_event(ctx, &text),
        Event::Key { key, mods, action } => deliver_key_event(ctx, &key, &mods, action),
        Event::ClickPx { click_px } => deliver_click_px(ctx, click_px),
        Event::Wheel { wheel } => deliver_wheel(ctx, wheel),
        Event::DragPx {
            drag_px: [start, end],
        } => deliver_drag_px(ctx, start, end),
        _ => Err(ActionError::new(
            ErrorCode::Unsupported,
            "unsupported input event variant",
        )),
    }
}

#[cfg(test)]
pub(in crate::ipc::broker) fn execute_input_perform(
    ctx: &mut InputCtx<'_>,
    request: InputPerformRequest,
) -> ActionResult {
    if request.events.is_empty() {
        return Err(ActionError::new(
            ErrorCode::InvalidArgument,
            "events must not be empty",
        ));
    }
    let mut delivered = 0_usize;
    for event in request.events {
        dispatch_single_event(ctx, event)?;
        delivered += 1;
    }
    let mut reply = ActionReply::from_state(ctx.state);
    reply.window_id = Some(ctx.grant.window.0);
    reply.delivered_events = delivered;
    Ok(reply)
}
