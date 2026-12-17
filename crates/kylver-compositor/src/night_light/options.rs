// SPDX-License-Identifier: MIT

//! Validate Night Light IPC patches before changing live or persisted state.

use kylver_core::{
    MAX_NIGHT_LIGHT_TEMP_K, MIN_NIGHT_LIGHT_TEMP_K, NightLightConfig, NightLightMode,
};

use super::{MAX_TRANSITION_MINS, NightLightManager};

pub(super) struct ModeOptions<'a> {
    pub(super) mode: Option<&'a str>,
    pub(super) start_minute: Option<u16>,
    pub(super) end_minute: Option<u16>,
    pub(super) latitude_deg: Option<f64>,
    pub(super) longitude_deg: Option<f64>,
}

fn validated_temperature(temp: u32) -> Result<u32, String> {
    if !(MIN_NIGHT_LIGHT_TEMP_K..=MAX_NIGHT_LIGHT_TEMP_K).contains(&temp) {
        return Err(format!(
            "temperature {temp}K out of range (expected {MIN_NIGHT_LIGHT_TEMP_K}..={MAX_NIGHT_LIGHT_TEMP_K})"
        ));
    }
    Ok(temp)
}

fn valid_coordinate(value: f64, limit: f64) -> bool {
    value.is_finite() && (-limit..=limit).contains(&value)
}

impl ModeOptions<'_> {
    fn validate_schedule(&self) -> Result<(), String> {
        if let Some(start) = self.start_minute
            && start >= 1440
        {
            return Err(format!(
                "schedule start minute {start} out of range (expected 0..1440)"
            ));
        }
        if let Some(end) = self.end_minute
            && end >= 1440
        {
            return Err(format!(
                "schedule end minute {end} out of range (expected 0..1440)"
            ));
        }
        Ok(())
    }

    fn validate_coordinates(&self) -> Result<(), String> {
        if let Some(lat) = self.latitude_deg
            && !valid_coordinate(lat, 90.0)
        {
            return Err(format!(
                "latitude {lat} out of range (expected -90.0..=90.0)"
            ));
        }
        if let Some(lon) = self.longitude_deg
            && !valid_coordinate(lon, 180.0)
        {
            return Err(format!(
                "longitude {lon} out of range (expected -180.0..=180.0)"
            ));
        }
        Ok(())
    }
}

impl NightLightManager {
    pub(super) fn validate_and_build_set_config(
        &self,
        temperature_k: Option<u32>,
        transition_mins: Option<u16>,
        options: ModeOptions<'_>,
    ) -> Result<NightLightConfig, String> {
        let mut next = self.config;
        if let Some(temp) = temperature_k {
            next.night_temp_k = validated_temperature(temp)?;
        }
        if let Some(mins) = transition_mins {
            if mins > MAX_TRANSITION_MINS {
                return Err(format!(
                    "transition duration {mins} minutes exceeds maximum ({MAX_TRANSITION_MINS})"
                ));
            }
            next.transition_mins = mins;
        }
        options.validate_schedule()?;
        options.validate_coordinates()?;
        self.apply_mode_options(&mut next, &options)?;
        Ok(next.clamped())
    }

    fn apply_mode_options(
        &self,
        next: &mut NightLightConfig,
        options: &ModeOptions<'_>,
    ) -> Result<(), String> {
        let explicit_mode = options.mode.map(str::trim).filter(|s| !s.is_empty());
        let has_schedule_args = options.start_minute.is_some() || options.end_minute.is_some();
        let has_solar_args = options.latitude_deg.is_some() || options.longitude_deg.is_some();

        if has_schedule_args && has_solar_args {
            return Err(
                "cannot combine schedule (--start/--end) and solar (--lat/--lon) options"
                    .to_owned(),
            );
        }

        // Inferred modes preserve the current enabled flag.
        if let Some(mode_str) = explicit_mode {
            next.mode = self.explicit_mode(mode_str, options)?;
            next.enabled = !matches!(next.mode, NightLightMode::Off);
        } else if has_schedule_args {
            next.mode = self.schedule_mode(options.start_minute, options.end_minute);
        } else if has_solar_args {
            next.mode = self.solar_mode(options).ok_or_else(|| {
                "both --lat and --lon are required when setting solar coordinates for the first time".to_owned()
            })?;
        }
        Ok(())
    }

    fn explicit_mode(
        &self,
        mode_str: &str,
        options: &ModeOptions<'_>,
    ) -> Result<NightLightMode, String> {
        match mode_str.to_ascii_lowercase().as_str() {
            "off" => Ok(NightLightMode::Off),
            "manual" => Ok(NightLightMode::Manual),
            "schedule" => Ok(self.schedule_mode(options.start_minute, options.end_minute)),
            "auto-solar" | "solar" => self.solar_mode(options).ok_or_else(|| {
                "auto-solar mode requires both --lat and --lon coordinates".to_owned()
            }),
            other => Err(format!(
                "invalid night-light mode `{other}` (expected off, manual, schedule, or solar)"
            )),
        }
    }

    pub(super) fn schedule_mode(
        &self,
        start_minute: Option<u16>,
        end_minute: Option<u16>,
    ) -> NightLightMode {
        let (cur_start, cur_end) = match self.config.mode {
            NightLightMode::Schedule {
                start_minute,
                end_minute,
            } => (start_minute, end_minute),
            _ => self.last_schedule,
        };
        NightLightMode::Schedule {
            start_minute: start_minute.unwrap_or(cur_start),
            end_minute: end_minute.unwrap_or(cur_end),
        }
    }

    fn solar_mode(&self, options: &ModeOptions<'_>) -> Option<NightLightMode> {
        let existing = match self.config.mode {
            NightLightMode::AutoSolar {
                latitude_deg,
                longitude_deg,
            } => Some((latitude_deg, longitude_deg)),
            _ => self.last_solar,
        };
        let (lat, lon) = match (options.latitude_deg, options.longitude_deg, existing) {
            (Some(lat), Some(lon), _) => (lat, lon),
            (Some(lat), None, Some((_, lon))) => (lat, lon),
            (None, Some(lon), Some((lat, _))) => (lat, lon),
            (None, None, Some(coords)) => coords,
            _ => return None,
        };
        Some(NightLightMode::AutoSolar {
            latitude_deg: lat,
            longitude_deg: lon,
        })
    }
}
