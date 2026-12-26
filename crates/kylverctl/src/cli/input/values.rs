// SPDX-License-Identifier: MIT

use std::ops::RangeInclusive;

use kylver_tokens::{
    MAX_ACCEL_SPEED, MAX_CURSOR_SIZE, MAX_REPEAT_DELAY_MS, MAX_REPEAT_RATE, MAX_SCROLL_FACTOR,
    MIN_ACCEL_SPEED, MIN_CURSOR_SIZE, MIN_REPEAT_DELAY_MS, MIN_REPEAT_RATE, MIN_SCROLL_FACTOR,
};

pub fn parse_cli_bool(raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "on" | "yes" | "1" => Ok(true),
        "false" | "off" | "no" | "0" => Ok(false),
        _ => Err(format!(
            "invalid boolean `{raw}` (expected `true` or `false`)"
        )),
    }
}

pub fn parse_accel_speed(raw: &str) -> Result<f64, String> {
    parse_input_factor(raw, "accel-speed", MIN_ACCEL_SPEED..=MAX_ACCEL_SPEED)
}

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

pub fn parse_cursor_size(raw: &str) -> Result<u32, String> {
    IntegerSetting {
        name: "cursor size",
        range: MIN_CURSOR_SIZE..=MAX_CURSOR_SIZE,
        unit: "px",
    }
    .parse(raw)
}

pub fn parse_repeat_delay(raw: &str) -> Result<i32, String> {
    IntegerSetting {
        name: "repeat-delay",
        range: MIN_REPEAT_DELAY_MS..=MAX_REPEAT_DELAY_MS,
        unit: "ms",
    }
    .parse(raw)
}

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
