// SPDX-License-Identifier: MIT

//! Pure Night Light configuration, scheduling, and smooth half-cosine twilight evaluation.

use serde::{Deserialize, Serialize};

use crate::astronomy::{DaylightKind, DaylightTimes, daylight_times};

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

struct Phase {
    progress: f64,
    next_transition_unix: Option<i64>,
}

impl Phase {
    fn day(next_transition_unix: Option<i64>) -> Self {
        Self {
            progress: 0.0,
            next_transition_unix,
        }
    }

    fn night(next_transition_unix: Option<i64>) -> Self {
        Self {
            progress: 1.0,
            next_transition_unix,
        }
    }
}

fn build_evaluation(cfg: &NightLightConfig, phase: Phase) -> NightLightEvaluation {
    let day_k = cfg.day_temp_k;
    let night_k = cfg.night_temp_k;
    let clamped_p = phase.progress.clamp(0.0, 1.0);
    let interp = f64::from(day_k) + (f64::from(night_k) - f64::from(day_k)) * clamped_p;
    let effective_kelvin = clamp_kelvin(interp.round() as u32);
    NightLightEvaluation {
        active: clamped_p > 0.0,
        effective_kelvin,
        progress: clamped_p as f32,
        next_transition_unix: phase.next_transition_unix,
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
    const OFF: NightLightEvaluation = NightLightEvaluation {
        active: false,
        effective_kelvin: DEFAULT_DAY_TEMP_K,
        progress: 0.0,
        next_transition_unix: None,
    };
    if !cfg.enabled {
        return OFF;
    }

    let phase = match cfg.mode {
        NightLightMode::Off => return OFF,
        NightLightMode::Manual => {
            return NightLightEvaluation {
                active: true,
                effective_kelvin: cfg.night_temp_k,
                progress: 1.0,
                next_transition_unix: None,
            };
        }
        NightLightMode::Schedule {
            start_minute,
            end_minute,
        } => LocalSchedule {
            start_minute,
            end_minute,
            local_utc_offset_secs,
        }
        .evaluate(unix_secs, &cfg),
        NightLightMode::AutoSolar {
            latitude_deg,
            longitude_deg,
        } => SolarSchedule {
            unix_secs,
            latitude_deg,
            longitude_deg,
        }
        .evaluate(&cfg),
    };
    build_evaluation(&cfg, phase)
}

struct LocalSchedule {
    start_minute: u16,
    end_minute: u16,
    local_utc_offset_secs: i32,
}

impl LocalSchedule {
    fn evaluate(&self, unix_secs: i64, cfg: &NightLightConfig) -> Phase {
        let start_s = i64::from(self.start_minute % 1440) * 60;
        let end_s = i64::from(self.end_minute % 1440) * 60;
        if start_s == end_s {
            return Phase::day(None);
        }

        let local_secs = unix_secs.saturating_add(i64::from(self.local_utc_offset_secs));
        let sec_of_day = local_secs.rem_euclid(SECS_PER_DAY);
        let night_duration = (end_s - start_s).rem_euclid(SECS_PER_DAY);
        let day_duration = SECS_PER_DAY - night_duration;
        let half = (i64::from(cfg.transition_mins) * 30)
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

        Phase {
            progress,
            next_transition_unix: Some(unix_secs.saturating_add(next_delta)),
        }
    }
}

struct SolarSchedule {
    unix_secs: i64,
    latitude_deg: f64,
    longitude_deg: f64,
}

impl SolarSchedule {
    fn evaluate(&self, cfg: &NightLightConfig) -> Phase {
        let today = daylight_times(self.unix_secs, self.latitude_deg, self.longitude_deg);
        let tomorrow = daylight_times(
            self.unix_secs.saturating_add(SECS_PER_DAY),
            self.latitude_deg,
            self.longitude_deg,
        );
        let raw_half = i64::from(cfg.transition_mins) * 30;
        let next = |crossing: Option<i64>| {
            crossing
                .map(|t| t.saturating_sub(raw_half))
                .filter(|&t| t > self.unix_secs)
        };
        match today.kind {
            DaylightKind::PolarDay => Phase::day(next(tomorrow.sunset_unix)),
            DaylightKind::PolarNight => Phase::night(next(tomorrow.sunrise_unix)),
            DaylightKind::Normal => self.normal_day(&today, &tomorrow, raw_half),
        }
    }

    fn normal_day(&self, today: &DaylightTimes, tomorrow: &DaylightTimes, raw_half: i64) -> Phase {
        let (Some(rise), Some(set)) = (today.sunrise_unix, today.sunset_unix) else {
            return Phase::day(None);
        };
        let daylight = SolarDayLength {
            day_len: (set - rise).max(0),
            raw_half,
        };
        let half = daylight.half();
        let now = self.unix_secs;
        let morning = SolarRamp { center: rise, half };
        let evening = SolarRamp { center: set, half };
        if let Some(phase) = morning.at(self, Twilight::Morning) {
            phase
        } else if self.is_daytime(&morning, &evening) {
            Phase::day(Some(evening.start()))
        } else if let Some(phase) = evening.at(self, Twilight::Evening) {
            phase
        } else if now >= evening.end() {
            self.after_sunset(tomorrow, daylight)
        } else {
            self.before_sunrise(daylight, morning)
        }
    }

    fn is_daytime(&self, morning: &SolarRamp, evening: &SolarRamp) -> bool {
        self.unix_secs >= morning.end() && self.unix_secs < evening.start()
    }

    fn after_sunset(&self, tomorrow: &DaylightTimes, today: SolarDayLength) -> Phase {
        let Some(rise) = tomorrow.sunrise_unix else {
            return Phase::night(None);
        };
        let daylight = SolarDayLength {
            day_len: tomorrow
                .sunset_unix
                .map_or(today.day_len, |set| (set - rise).max(0)),
            ..today
        };
        let morning = SolarRamp {
            center: rise,
            half: daylight.half(),
        };
        if let Some(phase) = morning.at(self, Twilight::Morning) {
            return phase;
        }
        Phase::night((morning.start() > self.unix_secs).then_some(morning.start()))
    }

    fn before_sunrise(&self, today: SolarDayLength, morning: SolarRamp) -> Phase {
        let yesterday = daylight_times(
            self.unix_secs.saturating_sub(SECS_PER_DAY),
            self.latitude_deg,
            self.longitude_deg,
        );
        if let Some(set) = yesterday.sunset_unix {
            let daylight = SolarDayLength {
                day_len: yesterday
                    .sunrise_unix
                    .map_or(today.day_len, |rise| (set - rise).max(0)),
                ..today
            };
            let evening = SolarRamp {
                center: set,
                half: daylight.half(),
            };
            if let Some(phase) = evening.at(self, Twilight::Evening) {
                return phase;
            }
        }
        Phase::night(Some(morning.start()))
    }
}

struct SolarDayLength {
    day_len: i64,
    raw_half: i64,
}

impl SolarDayLength {
    fn half(&self) -> i64 {
        let night_len = (SECS_PER_DAY - self.day_len).max(0);
        self.raw_half.min(self.day_len / 2).min(night_len / 2)
    }
}

enum Twilight {
    Morning,
    Evening,
}

struct SolarRamp {
    center: i64,
    half: i64,
}

impl SolarRamp {
    fn start(&self) -> i64 {
        self.center - self.half
    }

    fn end(&self) -> i64 {
        self.center + self.half
    }

    fn at(&self, schedule: &SolarSchedule, twilight: Twilight) -> Option<Phase> {
        let now = schedule.unix_secs;
        if self.half <= 0 || now < self.start() {
            return None;
        }
        if now >= self.end() {
            return None;
        }
        let t = (now - self.start()) as f64 / (2 * self.half) as f64;
        let progress = match twilight {
            Twilight::Morning => 1.0 - half_cosine(t),
            Twilight::Evening => half_cosine(t),
        };
        Some(Phase {
            progress,
            next_transition_unix: Some(self.end()),
        })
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
        assert_daylight(&ev, DEFAULT_DAY_TEMP_K);
        assert_eq!(ev.next_transition_unix, None);

        let disabled_manual = NightLightConfig {
            enabled: false,
            mode: NightLightMode::Manual,
            night_temp_k: 2700,
            ..NightLightConfig::default()
        };
        let ev2 = evaluate_night_light_kelvin(&disabled_manual, EQUINOX_2025_NOON, 0);
        assert_daylight(&ev2, DEFAULT_DAY_TEMP_K);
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

    fn assert_midpoint(ev: &NightLightEvaluation) {
        assert!(ev.active);
        assert!((ev.progress - 0.5).abs() < 1e-5);
        assert_eq!(ev.effective_kelvin, 5000);
    }

    fn assert_daylight(ev: &NightLightEvaluation, kelvin: u32) {
        assert!(!ev.active);
        assert_eq!(ev.effective_kelvin, kelvin);
        assert_eq!(ev.progress, 0.0);
    }

    fn assert_full_night(ev: &NightLightEvaluation, kelvin: u32) {
        assert!(ev.active);
        assert_eq!(ev.effective_kelvin, kelvin);
        assert_eq!(ev.progress, 1.0);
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
        assert_daylight(&noon, 6500);
        assert_eq!(noon.next_transition_unix, Some(day0 + 20 * 3600 + 45 * 60));

        // 20:45 -> exact start of evening ramp (progress 0.0).
        let ramp_start = evaluate_night_light_kelvin(&cfg, day0 + 20 * 3600 + 45 * 60, 0);
        assert!(!ramp_start.active);
        assert_eq!(ramp_start.effective_kelvin, 6500);

        // 21:00 -> exact midpoint of evening ramp (progress 0.5, 5000K).
        let ramp_mid = evaluate_night_light_kelvin(&cfg, day0 + 21 * 3600, 0);
        assert_midpoint(&ramp_mid);
        assert_eq!(
            ramp_mid.next_transition_unix,
            Some(day0 + 21 * 3600 + 15 * 60)
        );

        // 21:15 -> full night plateau.
        let night_start = evaluate_night_light_kelvin(&cfg, day0 + 21 * 3600 + 15 * 60, 0);
        assert_full_night(&night_start, 3500);

        // 00:30 (wrapped past midnight) -> full night plateau.
        let after_midnight = evaluate_night_light_kelvin(&cfg, day0 + 30 * 60, 0);
        assert_full_night(&after_midnight, 3500);

        // 07:00 -> exact midpoint of morning ramp-down (progress 0.5, 5000K).
        let morning_mid = evaluate_night_light_kelvin(&cfg, day0 + 7 * 3600, 0);
        assert_midpoint(&morning_mid);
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
        assert_midpoint(&sunset_ev);

        // 2 hours after sunset -> full night (3500K).
        let night_ev = evaluate_night_light_kelvin(&london_cfg, sunset + 7200, 0);
        assert_full_night(&night_ev, 3500);

        // Exact sunrise -> midpoint (0.5 -> 5000K).
        let sunrise_ev = evaluate_night_light_kelvin(&london_cfg, sunrise, 0);
        assert_midpoint(&sunrise_ev);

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
        assert_daylight(&polar_day, 6500);

        // Tromsø polar night (December solstice) -> stays full night warmth.
        let polar_night = evaluate_night_light_kelvin(&tromso_cfg, DEC_SOLSTICE_2025_NOON, 0);
        assert_full_night(&polar_night, 3500);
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
        assert_full_night(&pre_rise, 3600);
        assert_eq!(pre_rise.next_transition_unix, Some(sunrise));

        // Exact sunrise -> full day, next transition at exact sunset.
        let at_rise = evaluate_night_light_kelvin(&cfg, sunrise, 0);
        assert_daylight(&at_rise, 6500);
        assert_eq!(at_rise.next_transition_unix, Some(sunset));

        // 1s before sunset -> still full day.
        let pre_set = evaluate_night_light_kelvin(&cfg, sunset - 1, 0);
        assert!(!pre_set.active);
        assert_eq!(pre_set.effective_kelvin, 6500);
        assert_eq!(pre_set.next_transition_unix, Some(sunset));

        // Exact sunset -> full night.
        let at_set = evaluate_night_light_kelvin(&cfg, sunset, 0);
        assert_full_night(&at_set, 3600);
        assert!(at_set.next_transition_unix.is_some_and(|t| t > sunset));
    }
}
