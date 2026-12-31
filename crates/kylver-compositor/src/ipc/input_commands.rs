// SPDX-License-Identifier: MIT

use kylver_core::Action;
use kylver_protocol::ipc::{ControlResponse, InputCommand, KeyboardLayoutSnapshot};
use kylver_tokens::{
    CursorConfigOverride, InputConfigOverride, InputConfigSnapshot, KeyboardConfig,
    KeyboardConfigOverride, MAX_ACCEL_SPEED, MAX_CURSOR_SIZE, MAX_REPEAT_DELAY_MS, MAX_REPEAT_RATE,
    MAX_SCROLL_FACTOR, MIN_ACCEL_SPEED, MIN_CURSOR_SIZE, MIN_REPEAT_DELAY_MS, MIN_REPEAT_RATE,
    MIN_SCROLL_FACTOR,
};

use super::query_commands::snapshot;
use crate::state::KylverState;

pub(super) fn handle(state: &mut KylverState, command: InputCommand) -> ControlResponse {
    use InputCommand::*;
    match command {
        Status => input_status(state, "input-status"),
        Devices => devices(state),
        LayoutGet => keyboard_layout(state),
        LayoutNext => cycle(state, 1),
        LayoutPrev => cycle(state, -1),
        LayoutSet { target } => set_layout(state, &target),
        Reload => reload(state),
        KeyboardSet {
            layout,
            variant,
            model,
            options,
            repeat_delay,
            repeat_rate,
        } => keyboard(state, repeat_delay, repeat_rate, |kb| {
            kb.layout = layout;
            kb.variant = variant;
            kb.model = model;
            kb.options = options;
        }),
        TouchpadSet {
            tap,
            tap_button_map,
            natural_scroll,
            click_method,
            scroll_method,
            dwt,
            accel_speed,
            accel_profile,
            middle_emulation,
            left_handed,
            scroll_factor,
        } => Device::Touchpad.update(state, (accel_speed, scroll_factor), |ov| {
            let tp = ov.touchpad.get_or_insert_default();
            merge(&mut tp.tap, tap);
            merge(&mut tp.tap_button_map, tap_button_map);
            merge(&mut tp.natural_scroll, natural_scroll);
            merge(&mut tp.click_method, click_method);
            merge(&mut tp.scroll_method, scroll_method);
            merge(&mut tp.dwt, dwt);
            merge(&mut tp.accel_speed, accel_speed);
            merge(&mut tp.accel_profile, accel_profile);
            merge(&mut tp.middle_emulation, middle_emulation);
            merge(&mut tp.left_handed, left_handed);
            merge(&mut tp.scroll_factor, scroll_factor);
        }),
        PointerSet {
            accel_speed,
            accel_profile,
            natural_scroll,
            left_handed,
            middle_emulation,
            scroll_factor,
        } => Device::Pointer.update(state, (accel_speed, scroll_factor), |ov| {
            let ptr = ov.pointer.get_or_insert_default();
            merge(&mut ptr.accel_speed, accel_speed);
            merge(&mut ptr.accel_profile, accel_profile);
            merge(&mut ptr.natural_scroll, natural_scroll);
            merge(&mut ptr.left_handed, left_handed);
            merge(&mut ptr.middle_emulation, middle_emulation);
            merge(&mut ptr.scroll_factor, scroll_factor);
        }),
        CursorSet { theme, size } => cursor(state, theme, size),
        AppShortcutsList => snapshot(
            "app-shortcuts",
            "active app shortcuts",
            &state.hotkeys.summaries(),
        ),
        AppShortcutRevoke { id } => {
            if state.revoke_app_hotkey(id) {
                ControlResponse::ok(format!("Revoked app shortcut {id}"))
            } else {
                ControlResponse::err(format!("no active app shortcut with id {id}"))
            }
        }
    }
}

fn input_status(state: &KylverState, message: &str) -> ControlResponse {
    snapshot(
        message,
        "input status",
        &state.public_compositor_snapshot().input,
    )
}

fn devices(state: &KylverState) -> ControlResponse {
    snapshot(
        "input-devices",
        "input devices",
        &state.public_compositor_snapshot().input.devices,
    )
}

fn keyboard_layout(state: &KylverState) -> ControlResponse {
    snapshot(
        "keyboard-layout",
        "keyboard layout",
        &state.public_compositor_snapshot().input.keyboard,
    )
}

fn set_layout(state: &mut KylverState, target: &str) -> ControlResponse {
    match state.set_keyboard_layout_by_target(target) {
        Ok(kb) => layout_changed(&kb),
        Err(err) => ControlResponse::err(err),
    }
}

fn reload(state: &mut KylverState) -> ControlResponse {
    match state.reload_input_config() {
        Ok(_) => input_status(state, "Input configuration reloaded"),
        Err(err) => ControlResponse::err(format!("failed to reload input.toml: {err}")),
    }
}

fn cycle(state: &mut KylverState, delta: i32) -> ControlResponse {
    state.dispatch(Action::CycleKeyboardLayout { delta });
    layout_changed(&state.public_compositor_snapshot().input.keyboard)
}

fn layout_changed(kb: &KeyboardLayoutSnapshot) -> ControlResponse {
    let msg = format!(
        "Active layout: {} [{}] (index {})",
        kb.active_name, kb.active_short_code, kb.active_index
    );

    snapshot(msg, "keyboard layout", kb)
}

fn merge<T>(field: &mut Option<T>, update: Option<T>) {
    if update.is_some() {
        *field = update;
    }
}

fn keyboard(
    state: &mut KylverState,
    repeat_delay: Option<i32>,
    repeat_rate: Option<i32>,
    configure: impl FnOnce(&mut KeyboardConfigOverride),
) -> ControlResponse {
    let mut patch = KeyboardConfigOverride {
        repeat_delay,
        repeat_rate,
        ..Default::default()
    };
    configure(&mut patch);
    if let Some(delay) = patch.repeat_delay
        && !(MIN_REPEAT_DELAY_MS..=MAX_REPEAT_DELAY_MS).contains(&delay)
    {
        return ControlResponse::err(format!(
            "repeat_delay {delay} out of range ({MIN_REPEAT_DELAY_MS}..={MAX_REPEAT_DELAY_MS})"
        ));
    }
    if let Some(rate) = patch.repeat_rate
        && !(MIN_REPEAT_RATE..=MAX_REPEAT_RATE).contains(&rate)
    {
        return ControlResponse::err(format!(
            "repeat_rate {rate} out of range ({MIN_REPEAT_RATE}..={MAX_REPEAT_RATE})"
        ));
    }

    // Validate and live-compile the proposed XKB configuration before persisting so an
    // invalid layout or model never corrupts `~/.config/kylver/input.toml`.
    let prev_keyboard = state.input_config().keyboard;

    let candidate = keyboard_candidate(prev_keyboard.clone(), &patch);
    if let Err(err) = state.apply_keyboard_config_live(&candidate) {
        return ControlResponse::err(err);
    }

    match state.update_input_override(|ov| {
        let kb = ov
            .keyboard
            .get_or_insert_with(KeyboardConfigOverride::default);
        merge(&mut kb.layout, patch.layout);
        merge(&mut kb.variant, patch.variant);
        merge(&mut kb.model, patch.model);
        merge(&mut kb.options, patch.options);
        merge(&mut kb.repeat_delay, patch.repeat_delay);
        merge(&mut kb.repeat_rate, patch.repeat_rate);
    }) {
        Ok(_) => {
            let kb = state.public_compositor_snapshot().input.keyboard;

            snapshot("Keyboard settings updated", "keyboard layout", &kb)
        }
        Err(err) => {
            // Roll back live XKB state so live and persisted configs never drift.
            let _ = state.apply_keyboard_config_live(&prev_keyboard);
            ControlResponse::err(format!("failed to persist input.toml: {err}"))
        }
    }
}

fn keyboard_candidate(
    mut candidate: KeyboardConfig,
    patch: &KeyboardConfigOverride,
) -> KeyboardConfig {
    if let Some(ref v) = patch.layout {
        candidate.layout = v.trim().to_owned();
    }
    if let Some(ref v) = patch.variant {
        candidate.variant = v.trim().to_owned();
    }
    if let Some(ref v) = patch.model {
        candidate.model = v.trim().to_owned();
    }
    if let Some(ref v) = patch.options {
        candidate.options = v.trim().to_owned();
    }
    if let Some(v) = patch.repeat_delay {
        candidate.repeat_delay = v;
    }
    if let Some(v) = patch.repeat_rate {
        candidate.repeat_rate = v;
    }

    candidate
}

fn validate_motion(accel_speed: Option<f64>, scroll_factor: Option<f64>) -> Result<(), String> {
    validate_range("accel_speed", accel_speed, MIN_ACCEL_SPEED, MAX_ACCEL_SPEED)?;
    validate_range(
        "scroll_factor",
        scroll_factor,
        MIN_SCROLL_FACTOR,
        MAX_SCROLL_FACTOR,
    )
}

fn validate_range(name: &str, value: Option<f64>, min: f64, max: f64) -> Result<(), String> {
    if let Some(v) = value
        && !(min..=max).contains(&v)
    {
        return Err(format!("{name} {v} out of range ({min}..={max})"));
    }
    Ok(())
}

enum Device {
    Touchpad,
    Pointer,
}

impl Device {
    fn update(
        self,
        state: &mut KylverState,
        (speed, factor): (Option<f64>, Option<f64>),
        update: impl FnOnce(&mut InputConfigOverride),
    ) -> ControlResponse {
        if let Err(err) = validate_motion(speed, factor) {
            return ControlResponse::err(err);
        }
        match state.update_input_override(update) {
            Ok(snap) => match self {
                Self::Touchpad => touchpad_response(&snap),
                Self::Pointer => pointer_response(&snap),
            },
            Err(err) => ControlResponse::err(format!("failed to persist input.toml: {err}")),
        }
    }
}

fn touchpad_response(snap: &InputConfigSnapshot) -> ControlResponse {
    snapshot(
        "Touchpad settings updated",
        "touchpad config",
        &snap.config.touchpad,
    )
}

fn pointer_response(snap: &InputConfigSnapshot) -> ControlResponse {
    snapshot(
        "Pointer settings updated",
        "pointer config",
        &snap.config.pointer,
    )
}

fn cursor(state: &mut KylverState, theme: Option<String>, size: Option<u32>) -> ControlResponse {
    if let Some(ref raw_theme) = theme {
        let trimmed = raw_theme.trim();
        if !trimmed.is_empty() && !crate::xwayland::is_valid_cursor_theme(trimmed) {
            return ControlResponse::err(
                "invalid cursor theme name (must be <= 128 bytes and contain no control characters, '=', '/', '\\', or '.'/'..')",
            );
        }
    }
    if let Some(sz) = size
        && !(MIN_CURSOR_SIZE..=MAX_CURSOR_SIZE).contains(&sz)
    {
        return ControlResponse::err(format!(
            "cursor size {sz} out of range ({MIN_CURSOR_SIZE}..={MAX_CURSOR_SIZE})"
        ));
    }
    match state.update_input_override(|ov| {
        let cur = ov.cursor.get_or_insert_with(CursorConfigOverride::default);

        merge(&mut cur.theme, theme.map(|v| v.trim().to_owned()));
        merge(&mut cur.size, size);
    }) {
        Ok(_) => {
            let cursor = state.public_compositor_snapshot().input.cursor;

            snapshot("Cursor settings updated", "cursor snapshot", &cursor)
        }
        Err(err) => ControlResponse::err(format!("failed to persist input.toml: {err}")),
    }
}
