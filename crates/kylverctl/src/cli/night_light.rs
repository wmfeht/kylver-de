// SPDX-License-Identifier: MIT

use clap::{Subcommand, ValueEnum};
use kylver_protocol::ipc::{ControlRequest, NightLightCommand};

pub const MIN_NIGHT_LIGHT_TEMP_K: u32 = 1700;

pub const MAX_NIGHT_LIGHT_TEMP_K: u32 = 6500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum NightLightModeArg {
    Off,
    Manual,
    Schedule,
    #[value(name = "solar", alias = "auto-solar")]
    Solar,
}

impl NightLightModeArg {
    #[must_use]
    pub const fn as_wire_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Manual => "manual",
            Self::Schedule => "schedule",
            Self::Solar => "auto-solar",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum NightLightSubcommand {
    #[command(alias = "get")]
    Status,

    On,

    Off,

    Toggle,

    #[command(arg_required_else_help = true)]
    Set {
        #[arg(long, alias = "temperature", value_name = "KELVIN", value_parser = parse_night_light_temp)]
        temp: Option<u32>,

        #[arg(long, value_enum)]
        mode: Option<NightLightModeArg>,

        #[arg(long, value_name = "HH:MM", value_parser = parse_hhmm_minute)]
        start: Option<u16>,

        #[arg(long, value_name = "HH:MM", value_parser = parse_hhmm_minute)]
        end: Option<u16>,

        #[arg(long, value_name = "DEG", allow_hyphen_values = true, value_parser = parse_latitude)]
        lat: Option<f64>,

        #[arg(long, value_name = "DEG", allow_hyphen_values = true, value_parser = parse_longitude)]
        lon: Option<f64>,

        #[arg(long, value_name = "MINS", value_parser = clap::value_parser!(u16).range(0..=720))]
        transition: Option<u16>,
    },
}

impl NightLightSubcommand {
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        let command = match self {
            Self::Status => NightLightCommand::Get,
            Self::On => NightLightCommand::On,
            Self::Off => NightLightCommand::Off,
            Self::Toggle => NightLightCommand::Toggle,
            Self::Set {
                temp,
                mode,
                start,
                end,
                lat,
                lon,
                transition,
            } => NightLightCommand::Set {
                temperature_k: *temp,
                mode: mode.map(|m| m.as_wire_str().to_owned()),
                start_minute: *start,
                end_minute: *end,
                latitude_deg: *lat,
                longitude_deg: *lon,
                transition_mins: *transition,
            },
        };
        ControlRequest::NightLight { command }
    }
}

pub fn parse_night_light_temp(raw: &str) -> Result<u32, String> {
    let trimmed = raw.trim();
    let numeric = trimmed
        .strip_suffix('K')
        .or_else(|| trimmed.strip_suffix('k'))
        .unwrap_or(trimmed)
        .trim();
    if numeric.is_empty() || !numeric.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "invalid color temperature `{raw}` (expected integer in {MIN_NIGHT_LIGHT_TEMP_K}..={MAX_NIGHT_LIGHT_TEMP_K})"
        ));
    }
    let kelvin: u32 = numeric.parse().map_err(|_| {
        format!(
            "invalid color temperature `{raw}` (expected integer in {MIN_NIGHT_LIGHT_TEMP_K}..={MAX_NIGHT_LIGHT_TEMP_K})"
        )
    })?;
    if !(MIN_NIGHT_LIGHT_TEMP_K..=MAX_NIGHT_LIGHT_TEMP_K).contains(&kelvin) {
        return Err(format!(
            "color temperature must be between {MIN_NIGHT_LIGHT_TEMP_K} and {MAX_NIGHT_LIGHT_TEMP_K} K, got {kelvin}K"
        ));
    }
    Ok(kelvin)
}

pub fn parse_hhmm_minute(raw: &str) -> Result<u16, String> {
    let (hh_str, mm_str) = raw
        .trim()
        .split_once(':')
        .filter(|(hh, mm)| valid_clock_fields(hh, mm))
        .ok_or_else(|| format!("invalid time `{raw}` (expected 24-hour HH:MM, e.g. 21:00)"))?;
    let hours: u16 = hh_str
        .parse()
        .map_err(|_| format!("invalid hour in `{raw}` (expected 00..=23)"))?;
    let mins: u16 = mm_str
        .parse()
        .map_err(|_| format!("invalid minute in `{raw}` (expected 00..=59)"))?;
    if hours >= 24 || mins >= 60 {
        return Err(format!(
            "time `{raw}` out of range (expected 00:00..=23:59)"
        ));
    }
    Ok(hours * 60 + mins)
}

fn valid_clock_fields(hours: &str, minutes: &str) -> bool {
    minutes.len() == 2
        && (1..=2).contains(&hours.len())
        && hours.bytes().all(|b| b.is_ascii_digit())
        && minutes.bytes().all(|b| b.is_ascii_digit())
}

fn parse_latitude(raw: &str) -> Result<f64, String> {
    parse_coordinate(raw, "latitude", 90.0)
}

fn parse_longitude(raw: &str) -> Result<f64, String> {
    parse_coordinate(raw, "longitude", 180.0)
}

fn parse_coordinate(raw: &str, name: &str, limit: f64) -> Result<f64, String> {
    let degrees: f64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid {name} `{raw}` (expected degrees in -{limit}..={limit})"))?;
    if !degrees.is_finite() || !(-limit..=limit).contains(&degrees) {
        return Err(format!(
            "{name} must be between -{limit:.1} and {limit:.1} degrees, got `{raw}`"
        ));
    }
    Ok(degrees)
}
