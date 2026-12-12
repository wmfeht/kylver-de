//! Pure Night Light configuration, scheduling, and smooth half-cosine twilight evaluation.

use serde::{Deserialize, Serialize};

use crate::astronomy::{DaylightKind, daylight_times};

/// Minimum supported color temperature in Kelvin (deep candlelight warmth).
pub const MIN_NIGHT_LIGHT_TEMP_K: u32 = 1700;
/// Maximum supported color temperature in Kelvin (neutral D65 daylight white point).
pub const MAX_NIGHT_LIGHT_TEMP_K: u32 = 6500;
/// Default daytime color temperature in Kelvin.
pub const DEFAULT_DAY_TEMP_K: u32 = 6500;
/// Default nighttime color temperature in Kelvin.
pub const DEFAULT_NIGHT_TEMP_K: u32 = 4000;
/// Default twilight transition duration in minutes.
pub const DEFAULT_TRANSITION_MINS: u16 = 30;

const SECS_PER_DAY: i64 = 86_400;

/// Clamps a color temperature in Kelvin into [`MIN_NIGHT_LIGHT_TEMP_K`]..=[`MAX_NIGHT_LIGHT_TEMP_K`].
#[must_use]
pub const fn clamp_kelvin(kelvin: u32) -> u32 {
    if kelvin < MIN_NIGHT_LIGHT_TEMP_K {
        MIN_NIGHT_LIGHT_TEMP_K
    } else if kelvin > MAX_NIGHT_LIGHT_TEMP_K {
        MAX_NIGHT_LIGHT_TEMP_K
    } else {
        kelvin
    }
}

/// Scheduling policy for compositor Night Light color temperature adjustment.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum NightLightMode {
    /// Night Light is inactive regardless of clock time.
    #[default]
    Off,
    /// Constant nighttime temperature whenever `enabled` is `true`.
    Manual,
    /// Fixed daily local-time window `[start_minute, end_minute)` in minutes since local midnight
    /// (`0..1440`), supporting midnight wrap-around (e.g. `21:00` to `07:00`).
    Schedule {
        /// Start time in minutes since local midnight (`0..1440`).
        start_minute: u16,
        /// End time in minutes since local midnight (`0..1440`).
        end_minute: u16,
    },
    /// Automatic solar schedule driven by [`crate::astronomy::daylight_times`] at the observer's
    /// geographic coordinates.
    AutoSolar {
        /// Observer latitude in degrees `[-90.0, 90.0]`.
        latitude_deg: f64,
        /// Observer longitude in degrees `[-180.0, 180.0]`.
        longitude_deg: f64,
    },
}

impl NightLightMode {
    /// Returns the canonical wire/display mode identifier.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Manual => "manual",
            Self::Schedule { .. } => "schedule",
            Self::AutoSolar { .. } => "auto-solar",
        }
    }
}

const fn default_day_temp_k() -> u32 {
    DEFAULT_DAY_TEMP_K
}

const fn default_night_temp_k() -> u32 {
    DEFAULT_NIGHT_TEMP_K
}

const fn default_transition_mins() -> u16 {
    DEFAULT_TRANSITION_MINS
}

/// Persistent configuration for compositor Night Light color temperature adjustment.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NightLightConfig {
    /// Master enable switch for Night Light.
    #[serde(default)]
    pub enabled: bool,
    /// Active scheduling mode.
    #[serde(default)]
    pub mode: NightLightMode,
    /// Daytime color temperature in Kelvin (clamped to `1700..=6500`; default `6500`).
    #[serde(default = "default_day_temp_k")]
    pub day_temp_k: u32,
    /// Nighttime color temperature in Kelvin (clamped to `1700..=6500`; default `4000`).
    #[serde(default = "default_night_temp_k")]
    pub night_temp_k: u32,
    /// Smooth twilight transition duration in minutes around each boundary (default `30`).
    #[serde(default = "default_transition_mins")]
    pub transition_mins: u16,
}

impl Default for NightLightConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: NightLightMode::Off,
            day_temp_k: DEFAULT_DAY_TEMP_K,
            night_temp_k: DEFAULT_NIGHT_TEMP_K,
            transition_mins: DEFAULT_TRANSITION_MINS,
        }
    }
}

impl NightLightConfig {
    /// Returns a sanitized copy of this configuration with temperatures clamped to `1700..=6500` K
    /// and schedule/coordinate fields normalized to valid ranges.
    #[must_use]
    pub fn clamped(self) -> Self {
        let mode = match self.mode {
            NightLightMode::Off => NightLightMode::Off,
            NightLightMode::Manual => NightLightMode::Manual,
            NightLightMode::Schedule {
                start_minute,
                end_minute,
            } => NightLightMode::Schedule {
                start_minute: start_minute % 1440,
                end_minute: end_minute % 1440,
            },
            NightLightMode::AutoSolar {
                latitude_deg,
                longitude_deg,
            } => NightLightMode::AutoSolar {
                latitude_deg: if latitude_deg.is_finite() {
                    latitude_deg.clamp(-90.0, 90.0)
                } else {
                    0.0
                },
                longitude_deg: if longitude_deg.is_finite() {
                    longitude_deg.clamp(-180.0, 180.0)
                } else {
                    0.0
                },
            },
        };
        Self {
            enabled: self.enabled,
            mode,
            day_temp_k: clamp_kelvin(self.day_temp_k),
            night_temp_k: clamp_kelvin(self.night_temp_k),
            transition_mins: self.transition_mins,
        }
    }
}

/// Instantaneous result of evaluating [`NightLightConfig`] at a UTC timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NightLightEvaluation {
    /// Whether Night Light is actively warming the display (`progress > 0.0`).
    pub active: bool,
    /// Effective color temperature in Kelvin (`1700..=6500`).
    pub effective_kelvin: u32,
    /// Smooth blend factor in `[0.0, 1.0]` (`0.0` = full day, `1.0` = full night).
    pub progress: f32,
    /// Next UTC unix timestamp where the transition phase changes, if any.
    pub next_transition_unix: Option<i64>,
}

/// Smooth half-cosine easing in `[0.0, 1.0]`: `0.5 * (1.0 - cos(pi * t))`.
#[must_use]
fn half_cosine(t: f64) -> f64 {
    let u = t.clamp(0.0, 1.0);
    0.5 * (1.0 - (std::f64::consts::PI * u).cos())
}

fn build_evaluation(
    day_k: u32,
    night_k: u32,
    progress: f64,
    next_transition_unix: Option<i64>,
) -> NightLightEvaluation {
    let clamped_p = progress.clamp(0.0, 1.0);
    let interp = f64::from(day_k) + (f64::from(night_k) - f64::from(day_k)) * clamped_p;
    let effective_kelvin = clamp_kelvin(interp.round() as u32);
    NightLightEvaluation {
        active: clamped_p > 0.0,
        effective_kelvin,
        progress: clamped_p as f32,
        next_transition_unix,
    }
}

/// Evaluates the effective Night Light color temperature, smooth blend progress, and next
/// transition timestamp for `cfg` at UTC instant `unix_secs` and local UTC offset
/// `local_utc_offset_secs` (positive east of Greenwich).
#[must_use]
pub fn evaluate_night_light_kelvin(
    cfg: &NightLightConfig,
    unix_secs: i64,
    local_utc_offset_secs: i32,
) -> NightLightEvaluation {
    let cfg = cfg.clamped();
    if !cfg.enabled || matches!(cfg.mode, NightLightMode::Off) {
        return NightLightEvaluation {
            active: false,
            effective_kelvin: DEFAULT_DAY_TEMP_K,
            progress: 0.0,
            next_transition_unix: None,
        };
    }

    let day_k = cfg.day_temp_k;
    let night_k = cfg.night_temp_k;

    match cfg.mode {
        NightLightMode::Off => NightLightEvaluation {
            active: false,
            effective_kelvin: DEFAULT_DAY_TEMP_K,
            progress: 0.0,
            next_transition_unix: None,
        },
        NightLightMode::Manual => NightLightEvaluation {
            active: true,
            effective_kelvin: night_k,
            progress: 1.0,
            next_transition_unix: None,
        },
        NightLightMode::Schedule {
            start_minute,
            end_minute,
        } => evaluate_schedule(
            unix_secs,
            local_utc_offset_secs,
            start_minute,
            end_minute,
            cfg.transition_mins,
            day_k,
            night_k,
        ),
        NightLightMode::AutoSolar {
            latitude_deg,
            longitude_deg,
        } => evaluate_auto_solar(
            unix_secs,
            latitude_deg,
            longitude_deg,
            cfg.transition_mins,
            day_k,
            night_k,
        ),
    }
}

fn evaluate_schedule(
    unix_secs: i64,
    local_utc_offset_secs: i32,
    start_minute: u16,
    end_minute: u16,
    transition_mins: u16,
    day_k: u32,
    night_k: u32,
) -> NightLightEvaluation {
    let start_s = i64::from(start_minute % 1440) * 60;
    let end_s = i64::from(end_minute % 1440) * 60;
    if start_s == end_s {
        return build_evaluation(day_k, night_k, 0.0, None);
    }

    let local_secs = unix_secs.saturating_add(i64::from(local_utc_offset_secs));
    let sec_of_day = local_secs.rem_euclid(SECS_PER_DAY);
    let night_duration = (end_s - start_s).rem_euclid(SECS_PER_DAY);
    let day_duration = SECS_PER_DAY - night_duration;
    let half = (i64::from(transition_mins) * 30)
        .min(night_duration / 2)
        .min(day_duration / 2);

    let elapsed = (sec_of_day - start_s).rem_euclid(SECS_PER_DAY);

    let (progress, next_delta) = if half > 0 && elapsed < half {
        // Second half of evening ramp-up [start, start + half).
        let t = (elapsed + half) as f64 / (2 * half) as f64;
        (half_cosine(t), half - elapsed)
    } else if elapsed < night_duration - half {
        // Full night plateau [start + half, end - half).
        (1.0, (night_duration - half) - elapsed)
    } else if half > 0 && elapsed < night_duration + half {
        // Morning ramp-down [end - half, end + half).
        let t = (elapsed - (night_duration - half)) as f64 / (2 * half) as f64;
        (1.0 - half_cosine(t), (night_duration + half) - elapsed)
    } else if elapsed < SECS_PER_DAY - half {
        // Full day plateau [end + half, start - half).
        (0.0, (SECS_PER_DAY - half) - elapsed)
    } else {
        // First half of evening ramp-up [start - half, start).
        let t = (elapsed - (SECS_PER_DAY - half)) as f64 / (2 * half) as f64;
        (half_cosine(t), (SECS_PER_DAY + half) - elapsed)
    };

    build_evaluation(
        day_k,
        night_k,
        progress,
        Some(unix_secs.saturating_add(next_delta)),
    )
}

fn evaluate_auto_solar(
    unix_secs: i64,
    latitude_deg: f64,
    longitude_deg: f64,
    transition_mins: u16,
    day_k: u32,
    night_k: u32,
) -> NightLightEvaluation {
    let today = daylight_times(unix_secs, latitude_deg, longitude_deg);
    let tomorrow = daylight_times(
        unix_secs.saturating_add(SECS_PER_DAY),
        latitude_deg,
        longitude_deg,
    );
    let raw_half = i64::from(transition_mins) * 30;

    match today.kind {
        DaylightKind::PolarDay => {
            let next = tomorrow
                .sunset_unix
                .map(|ss| ss.saturating_sub(raw_half))
                .filter(|&t| t > unix_secs);
            build_evaluation(day_k, night_k, 0.0, next)
        }
        DaylightKind::PolarNight => {
            let next = tomorrow
                .sunrise_unix
                .map(|sr| sr.saturating_sub(raw_half))
                .filter(|&t| t > unix_secs);
            build_evaluation(day_k, night_k, 1.0, next)
        }
        DaylightKind::Normal => {
            let (Some(sr_today), Some(ss_today)) = (today.sunrise_unix, today.sunset_unix) else {
                return build_evaluation(day_k, night_k, 0.0, None);
            };
            let day_len = (ss_today - sr_today).max(0);
            let night_len = (SECS_PER_DAY - day_len).max(0);
            let half = raw_half.min(day_len / 2).min(night_len / 2);

            if half > 0 && unix_secs >= sr_today - half && unix_secs < sr_today + half {
                // Morning ramp-down centered on sunrise.
                let t = (unix_secs - (sr_today - half)) as f64 / (2 * half) as f64;
                build_evaluation(day_k, night_k, 1.0 - half_cosine(t), Some(sr_today + half))
            } else if unix_secs >= sr_today + half && unix_secs < ss_today - half {
                // Daytime plateau.
                build_evaluation(day_k, night_k, 0.0, Some(ss_today - half))
            } else if half > 0 && unix_secs >= ss_today - half && unix_secs < ss_today + half {
                // Evening ramp-up centered on sunset.
                let t = (unix_secs - (ss_today - half)) as f64 / (2 * half) as f64;
                build_evaluation(day_k, night_k, half_cosine(t), Some(ss_today + half))
            } else if unix_secs >= ss_today + half {
                // After today's sunset: check if already inside tomorrow's sunrise transition.
                if let Some(sr_tom) = tomorrow.sunrise_unix {
                    let tom_day = tomorrow
                        .sunset_unix
                        .map_or(day_len, |ss| (ss - sr_tom).max(0));
                    let tom_half = raw_half
                        .min(tom_day / 2)
                        .min((SECS_PER_DAY - tom_day).max(0) / 2);
                    if tom_half > 0
                        && unix_secs >= sr_tom - tom_half
                        && unix_secs < sr_tom + tom_half
                    {
                        let t = (unix_secs - (sr_tom - tom_half)) as f64 / (2 * tom_half) as f64;
                        return build_evaluation(
                            day_k,
                            night_k,
                            1.0 - half_cosine(t),
                            Some(sr_tom + tom_half),
                        );
                    }
                    let next = (sr_tom - tom_half > unix_secs).then_some(sr_tom - tom_half);
                    return build_evaluation(day_k, night_k, 1.0, next);
                }
                build_evaluation(day_k, night_k, 1.0, None)
            } else {
                // Before today's sunrise: check if still inside yesterday's sunset transition.
                let yesterday = daylight_times(
                    unix_secs.saturating_sub(SECS_PER_DAY),
                    latitude_deg,
                    longitude_deg,
                );
                if let Some(ss_yest) = yesterday.sunset_unix {
                    let yest_day = yesterday
                        .sunrise_unix
                        .map_or(day_len, |sr| (ss_yest - sr).max(0));
                    let yest_half = raw_half
                        .min(yest_day / 2)
                        .min((SECS_PER_DAY - yest_day).max(0) / 2);
                    if yest_half > 0
                        && unix_secs >= ss_yest - yest_half
                        && unix_secs < ss_yest + yest_half
                    {
                        let t = (unix_secs - (ss_yest - yest_half)) as f64 / (2 * yest_half) as f64;
                        return build_evaluation(
                            day_k,
                            night_k,
                            half_cosine(t),
                            Some(ss_yest + yest_half),
                        );
                    }
                }
                build_evaluation(day_k, night_k, 1.0, Some(sr_today - half))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EQUINOX_2025_NOON: i64 = 1_742_472_000; // 2025-03-20T12:00:00Z
    const JUNE_SOLSTICE_2025_NOON: i64 = 1_750_507_200; // 2025-06-21T12:00:00Z
    const DEC_SOLSTICE_2025_NOON: i64 = 1_766_318_400; // 2025-12-21T12:00:00Z

    #[test]
    fn disabled_and_off_modes_always_return_neutral_daylight() {
        let off_cfg = NightLightConfig {
            enabled: true,
            mode: NightLightMode::Off,
            day_temp_k: 6000,
            night_temp_k: 3200,
            transition_mins: 30,
        };
        let ev = evaluate_night_light_kelvin(&off_cfg, EQUINOX_2025_NOON, 0);
        assert!(!ev.active);
        assert_eq!(ev.effective_kelvin, DEFAULT_DAY_TEMP_K);
        assert_eq!(ev.progress, 0.0);
        assert_eq!(ev.next_transition_unix, None);

        let disabled_manual = NightLightConfig {
            enabled: false,
            mode: NightLightMode::Manual,
            night_temp_k: 2700,
            ..NightLightConfig::default()
        };
        let ev2 = evaluate_night_light_kelvin(&disabled_manual, EQUINOX_2025_NOON, 0);
        assert!(!ev2.active);
        assert_eq!(ev2.effective_kelvin, DEFAULT_DAY_TEMP_K);
        assert_eq!(ev2.progress, 0.0);
    }

    #[test]
    fn manual_mode_clamps_temperature_bounds() {
        let too_cold = NightLightConfig {
            enabled: true,
            mode: NightLightMode::Manual,
            night_temp_k: 900,
            ..NightLightConfig::default()
        };
        let ev_low = evaluate_night_light_kelvin(&too_cold, EQUINOX_2025_NOON, 0);
        assert!(ev_low.active);
        assert_eq!(ev_low.effective_kelvin, MIN_NIGHT_LIGHT_TEMP_K);
        assert_eq!(ev_low.progress, 1.0);

        let too_high = NightLightConfig {
            enabled: true,
            mode: NightLightMode::Manual,
            night_temp_k: 9500,
            ..NightLightConfig::default()
        };
        let ev_high = evaluate_night_light_kelvin(&too_high, EQUINOX_2025_NOON, 0);
        assert!(ev_high.active);
        assert_eq!(ev_high.effective_kelvin, MAX_NIGHT_LIGHT_TEMP_K);
    }

    #[test]
    fn schedule_midnight_wrap_and_half_cosine_transition() {
        // Midnight-wrapping schedule: 21:00 (1260) to 07:00 (420), 30 min transition (±15 min).
        let cfg = NightLightConfig {
            enabled: true,
            mode: NightLightMode::Schedule {
                start_minute: 21 * 60,
                end_minute: 7 * 60,
            },
            day_temp_k: 6500,
            night_temp_k: 3500,
            transition_mins: 30,
        };
        // Anchor day: 2025-03-20T00:00:00Z (UTC offset 0).
        let day0 = EQUINOX_2025_NOON - 12 * 3600;

        // 12:00 -> full day.
        let noon = evaluate_night_light_kelvin(&cfg, day0 + 12 * 3600, 0);
        assert!(!noon.active);
        assert_eq!(noon.effective_kelvin, 6500);
        assert_eq!(noon.progress, 0.0);
        assert_eq!(noon.next_transition_unix, Some(day0 + 20 * 3600 + 45 * 60));

        // 20:45 -> exact start of evening ramp (progress 0.0).
        let ramp_start = evaluate_night_light_kelvin(&cfg, day0 + 20 * 3600 + 45 * 60, 0);
        assert!(!ramp_start.active);
        assert_eq!(ramp_start.effective_kelvin, 6500);

        // 21:00 -> exact midpoint of evening ramp (progress 0.5, 5000K).
        let ramp_mid = evaluate_night_light_kelvin(&cfg, day0 + 21 * 3600, 0);
        assert!(ramp_mid.active);
        assert!((ramp_mid.progress - 0.5).abs() < 1e-5);
        assert_eq!(ramp_mid.effective_kelvin, 5000);
        assert_eq!(
            ramp_mid.next_transition_unix,
            Some(day0 + 21 * 3600 + 15 * 60)
        );

        // 21:15 -> full night plateau.
        let night_start = evaluate_night_light_kelvin(&cfg, day0 + 21 * 3600 + 15 * 60, 0);
        assert!(night_start.active);
        assert_eq!(night_start.effective_kelvin, 3500);
        assert_eq!(night_start.progress, 1.0);

        // 00:30 (wrapped past midnight) -> full night plateau.
        let after_midnight = evaluate_night_light_kelvin(&cfg, day0 + 30 * 60, 0);
        assert!(after_midnight.active);
        assert_eq!(after_midnight.effective_kelvin, 3500);
        assert_eq!(after_midnight.progress, 1.0);

        // 07:00 -> exact midpoint of morning ramp-down (progress 0.5, 5000K).
        let morning_mid = evaluate_night_light_kelvin(&cfg, day0 + 7 * 3600, 0);
        assert!(morning_mid.active);
        assert!((morning_mid.progress - 0.5).abs() < 1e-5);
        assert_eq!(morning_mid.effective_kelvin, 5000);
        assert_eq!(
            morning_mid.next_transition_unix,
            Some(day0 + 7 * 3600 + 15 * 60)
        );

        // 07:15 -> back to full day.
        let morning_done = evaluate_night_light_kelvin(&cfg, day0 + 7 * 3600 + 15 * 60, 0);
        assert!(!morning_done.active);
        assert_eq!(morning_done.effective_kelvin, 6500);
    }

    #[test]
    fn schedule_respects_local_utc_offset() {
        let cfg = NightLightConfig {
            enabled: true,
            mode: NightLightMode::Schedule {
                start_minute: 22 * 60,
                end_minute: 6 * 60,
            },
            day_temp_k: 6500,
            night_temp_k: 4000,
            transition_mins: 0,
        };
        let utc_midnight = EQUINOX_2025_NOON - 12 * 3600;
        // At 00:00Z, in UTC-5 it is 19:00 local -> daytime.
        let ny = evaluate_night_light_kelvin(&cfg, utc_midnight, -5 * 3600);
        assert!(!ny.active);
        assert_eq!(ny.effective_kelvin, 6500);
        // At 00:00Z, in UTC+0 it is 00:00 local -> nighttime.
        let london = evaluate_night_light_kelvin(&cfg, utc_midnight, 0);
        assert!(london.active);
        assert_eq!(london.effective_kelvin, 4000);
    }

    #[test]
    fn auto_solar_tracks_sunrise_sunset_and_polar_regimes() {
        let london_cfg = NightLightConfig {
            enabled: true,
            mode: NightLightMode::AutoSolar {
                latitude_deg: 51.5074,
                longitude_deg: -0.1278,
            },
            day_temp_k: 6500,
            night_temp_k: 3500,
            transition_mins: 30,
        };
        let dl = daylight_times(EQUINOX_2025_NOON, 51.5074, -0.1278);
        let sunrise = dl.sunrise_unix.expect("sunrise");
        let sunset = dl.sunset_unix.expect("sunset");

        // Midday -> daytime.
        let noon_ev = evaluate_night_light_kelvin(&london_cfg, dl.solar_noon_unix, 0);
        assert!(!noon_ev.active);
        assert_eq!(noon_ev.effective_kelvin, 6500);

        // Exact sunset -> midpoint (0.5 -> 5000K).
        let sunset_ev = evaluate_night_light_kelvin(&london_cfg, sunset, 0);
        assert!(sunset_ev.active);
        assert!((sunset_ev.progress - 0.5).abs() < 1e-5);
        assert_eq!(sunset_ev.effective_kelvin, 5000);

        // 2 hours after sunset -> full night (3500K).
        let night_ev = evaluate_night_light_kelvin(&london_cfg, sunset + 7200, 0);
        assert!(night_ev.active);
        assert_eq!(night_ev.effective_kelvin, 3500);
        assert_eq!(night_ev.progress, 1.0);

        // Exact sunrise -> midpoint (0.5 -> 5000K).
        let sunrise_ev = evaluate_night_light_kelvin(&london_cfg, sunrise, 0);
        assert!(sunrise_ev.active);
        assert!((sunrise_ev.progress - 0.5).abs() < 1e-5);
        assert_eq!(sunrise_ev.effective_kelvin, 5000);

        // Tromsø polar day (June solstice) -> stays daytime.
        let tromso_cfg = NightLightConfig {
            enabled: true,
            mode: NightLightMode::AutoSolar {
                latitude_deg: 69.6492,
                longitude_deg: 18.9553,
            },
            day_temp_k: 6500,
            night_temp_k: 3500,
            transition_mins: 30,
        };
        let polar_day = evaluate_night_light_kelvin(&tromso_cfg, JUNE_SOLSTICE_2025_NOON, 0);
        assert!(!polar_day.active);
        assert_eq!(polar_day.effective_kelvin, 6500);
        assert_eq!(polar_day.progress, 0.0);

        // Tromsø polar night (December solstice) -> stays full night warmth.
        let polar_night = evaluate_night_light_kelvin(&tromso_cfg, DEC_SOLSTICE_2025_NOON, 0);
        assert!(polar_night.active);
        assert_eq!(polar_night.effective_kelvin, 3500);
        assert_eq!(polar_night.progress, 1.0);
    }

    #[test]
    fn auto_solar_zero_transition_acts_as_clean_step_function() {
        let cfg = NightLightConfig {
            enabled: true,
            mode: NightLightMode::AutoSolar {
                latitude_deg: 51.5074,
                longitude_deg: -0.1278,
            },
            day_temp_k: 6500,
            night_temp_k: 3600,
            transition_mins: 0,
        };
        let dl = daylight_times(EQUINOX_2025_NOON, 51.5074, -0.1278);
        let sunrise = dl.sunrise_unix.expect("sunrise");
        let sunset = dl.sunset_unix.expect("sunset");

        // 1s before sunrise -> full night, next transition at exact sunrise.
        let pre_rise = evaluate_night_light_kelvin(&cfg, sunrise - 1, 0);
        assert!(pre_rise.active);
        assert_eq!(pre_rise.effective_kelvin, 3600);
        assert_eq!(pre_rise.progress, 1.0);
        assert_eq!(pre_rise.next_transition_unix, Some(sunrise));

        // Exact sunrise -> full day, next transition at exact sunset.
        let at_rise = evaluate_night_light_kelvin(&cfg, sunrise, 0);
        assert!(!at_rise.active);
        assert_eq!(at_rise.effective_kelvin, 6500);
        assert_eq!(at_rise.progress, 0.0);
        assert_eq!(at_rise.next_transition_unix, Some(sunset));

        // 1s before sunset -> still full day.
        let pre_set = evaluate_night_light_kelvin(&cfg, sunset - 1, 0);
        assert!(!pre_set.active);
        assert_eq!(pre_set.effective_kelvin, 6500);
        assert_eq!(pre_set.next_transition_unix, Some(sunset));

        // Exact sunset -> full night.
        let at_set = evaluate_night_light_kelvin(&cfg, sunset, 0);
        assert!(at_set.active);
        assert_eq!(at_set.effective_kelvin, 3600);
        assert_eq!(at_set.progress, 1.0);
        assert!(at_set.next_transition_unix.is_some_and(|t| t > sunset));
    }
}
