// SPDX-License-Identifier: MIT

//! Value parsers for the input settings shared by the device subcommands.

use std::ops::RangeInclusive;

use kylver_tokens::{
    MAX_ACCEL_SPEED, MAX_CURSOR_SIZE, MAX_REPEAT_DELAY_MS, MAX_REPEAT_RATE, MAX_SCROLL_FACTOR,
    MIN_ACCEL_SPEED, MIN_CURSOR_SIZE, MIN_REPEAT_DELAY_MS, MIN_REPEAT_RATE, MIN_SCROLL_FACTOR,
};

/// Parses a CLI boolean flag value (`true`/`false`, `on`/`off`, `yes`/`no`, `1`/`0`).
///
/// # Errors
/// Returns a human-readable validation error if `raw` is not a recognized boolean literal.
pub fn parse_cli_bool(raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "on" | "yes" | "1" => Ok(true),
        "false" | "off" | "no" | "0" => Ok(false),
        _ => Err(format!(
            "invalid boolean `{raw}` (expected `true` or `false`)"
        )),
    }
}

/// Parses and validates a pointer/touchpad acceleration speed in `-1.0..=1.0` (rejecting non-finite
/// values).
///
/// # Errors
/// Returns a human-readable validation error if `raw` is not a finite float in `-1.0..=1.0`.
pub fn parse_accel_speed(raw: &str) -> Result<f64, String> {
    parse_input_factor(raw, "accel-speed", MIN_ACCEL_SPEED..=MAX_ACCEL_SPEED)
}

/// Parses and validates a scroll speed multiplier in `0.1..=10.0` (rejecting non-finite values).
///
/// # Errors
/// Returns a human-readable validation error if `raw` is not a finite float in `0.1..=10.0`.
pub fn parse_scroll_factor(raw: &str) -> Result<f64, String> {
    parse_input_factor(raw, "scroll-factor", MIN_SCROLL_FACTOR..=MAX_SCROLL_FACTOR)
}

fn parse_input_factor(raw: &str, name: &str, range: RangeInclusive<f64>) -> Result<f64, String> {
    let (min, max) = (range.start(), range.end());
    let value: f64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid {name} `{raw}` (expected number in {min}..={max})"))?;
    if !value.is_finite() || !range.contains(&value) {
        return Err(format!(
            "{name} must be a finite number between {min} and {max}, got `{raw}`"
        ));
    }
    Ok(value)
}

/// Parses and validates a logical cursor pixel size in `16..=64`.
///
/// # Errors
/// Returns a human-readable validation error if `raw` is not an integer in `16..=64`.
pub fn parse_cursor_size(raw: &str) -> Result<u32, String> {
    IntegerSetting {
        name: "cursor size",
        range: MIN_CURSOR_SIZE..=MAX_CURSOR_SIZE,
        unit: "px",
    }
    .parse(raw)
}

/// Parses and validates a keyboard repeat delay in milliseconds (`100..=2000`).
///
/// # Errors
/// Returns a human-readable validation error if `raw` is not an integer in `100..=2000`.
pub fn parse_repeat_delay(raw: &str) -> Result<i32, String> {
    IntegerSetting {
        name: "repeat-delay",
        range: MIN_REPEAT_DELAY_MS..=MAX_REPEAT_DELAY_MS,
        unit: "ms",
    }
    .parse(raw)
}

/// Parses and validates a keyboard repeat rate in characters per second (`0..=200`).
///
/// # Errors
/// Returns a human-readable validation error if `raw` is not an integer in `0..=200`.
pub fn parse_repeat_rate(raw: &str) -> Result<i32, String> {
    IntegerSetting {
        name: "repeat-rate",
        range: MIN_REPEAT_RATE..=MAX_REPEAT_RATE,
        unit: "cps",
    }
    .parse(raw)
}

struct IntegerSetting<T> {
    name: &'static str,
    range: RangeInclusive<T>,
    unit: &'static str,
}

impl<T> IntegerSetting<T>
where
    T: std::str::FromStr + std::fmt::Display + Ord,
{
    fn parse(&self, raw: &str) -> Result<T, String> {
        let Self { name, range, unit } = self;
        let (min, max) = (range.start(), range.end());
        let value = raw
            .trim()
            .parse()
            .map_err(|_| format!("invalid {name} `{raw}` (expected integer in {min}..={max})"))?;
        if !range.contains(&value) {
            return Err(format!(
                "{name} must be between {min} and {max} {unit}, got {value}"
            ));
        }
        Ok(value)
    }
}
