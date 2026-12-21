// SPDX-License-Identifier: MIT

//! Initial numeric control ranges, increments and display units.

use crate::controls::{NumberFieldState, Range, SliderFieldState};
use kylver_services::ShellConfig;
use kylver_tokens::{MAX_WINDOW_GAP, SemanticTokens};

pub(super) fn window_gap(value: f64) -> SliderFieldState {
    SliderFieldState::new(
        value,
        Range::new(0.0, f64::from(MAX_WINDOW_GAP), 1.0).page(8.0),
        "px",
    )
}

pub(super) fn roundness(t: &SemanticTokens) -> NumberFieldState {
    let value = f64::from((t.roundness * 100.0).round());
    NumberFieldState::new(value, Range::new(0.0, 200.0, 10.0).page(20.0)).suffix("%")
}

pub(super) fn base_radius(t: &SemanticTokens) -> NumberFieldState {
    let value = f64::from(t.base_radius);
    NumberFieldState::new(value, Range::new(0.0, 16.0, 1.0).page(4.0)).suffix("px")
}

pub(super) fn hover_width(shell: &ShellConfig) -> SliderFieldState {
    let value = f64::from(shell.scrollbars.hover_width);
    SliderFieldState::new(value, Range::new(6.0, 24.0, 1.0).page(4.0), "px")
}

pub(super) fn percentage(value: f64) -> SliderFieldState {
    SliderFieldState::new(value, Range::new(0.0, 100.0, 1.0).page(10.0), "%")
}

pub(super) fn opacity_pct(opacity: f32) -> SliderFieldState {
    percentage(f64::from(((1.0 - opacity) * 100.0).round()))
}

pub(super) fn backdrop_blur(t: &SemanticTokens) -> SliderFieldState {
    let value = f64::from(t.transparency.backdrop_blur);
    SliderFieldState::new(value, Range::new(0.0, 64.0, 1.0).page(8.0), "px")
}

pub(super) fn unfocused_multiplier(t: &SemanticTokens) -> SliderFieldState {
    let value = f64::from(t.transparency.unfocused_multiplier);
    SliderFieldState::new(value, Range::new(0.0, 2.0, 0.05).page(0.25), "\u{00D7}")
}

pub(super) fn effect_blur(value: f64) -> SliderFieldState {
    SliderFieldState::new(value, Range::new(0.0, 48.0, 1.0).page(8.0), "px")
}

pub(super) fn effect_spread(value: f64) -> SliderFieldState {
    SliderFieldState::new(value, Range::new(-12.0, 24.0, 1.0).page(4.0), "px")
}

pub(super) fn shadow_offset(t: &SemanticTokens) -> SliderFieldState {
    let value = f64::from(t.effects.shadow_offset_y);
    SliderFieldState::new(value, Range::new(-24.0, 24.0, 1.0).page(4.0), "px")
}

pub(super) fn slide_gap(t: &SemanticTokens) -> SliderFieldState {
    let value = f64::from(t.motion.workspace_slide_gap);
    SliderFieldState::new(value, Range::new(0.0, 128.0, 4.0).page(16.0), "px")
}

pub(super) fn bar_scale(shell: &ShellConfig) -> SliderFieldState {
    let value = f64::from(shell.bar.bar_height_scale);
    SliderFieldState::new(value, Range::new(0.5, 2.0, 0.05).page(0.25), "\u{00D7}")
}
