// SPDX-License-Identifier: MIT

//! IANA timezone lookups (`chrono-tz`) and pure-Rust solar/lunar ephemeris for world-clock
//! and calendar services.

use std::fmt::Write as _;

use chrono::{DateTime, Offset, TimeZone, Utc};
use chrono_tz::{OffsetComponents, OffsetName, TZ_VARIANTS, Tz};
pub use kylver_core::astronomy::{
    DaylightKind, DaylightTimes, SolarPosition, daylight_times, solar_position, subsolar_point,
};
use serde::{Deserialize, Serialize};

const SECS_PER_DAY: f64 = 86_400.0;
const J2000_JD: f64 = 2_451_545.0;
const UNIX_EPOCH_JD: f64 = 2_440_587.5;
const SYNODIC_MONTH_DAYS: f64 = 29.530_588_853;

/// Resolved metadata and UTC offset for an IANA timezone at a specific instant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimezoneInfo {
    /// Canonical IANA timezone identifier (e.g. `"America/Chicago"`).
    pub name: String,
    /// Total UTC offset in seconds (positive east of Greenwich).
    pub utc_offset_secs: i32,
    /// Standard (non-DST) UTC offset in seconds.
    pub base_offset_secs: i32,
    /// Additional DST offset in seconds (`0` when standard time is active).
    pub dst_offset_secs: i32,
    /// Whether daylight saving time is active at the queried instant.
    pub is_dst: bool,
    /// Short zone abbreviation (e.g. `"CDT"`, `"JST"`, `"UTC"`).
    pub abbreviation: String,
}

/// Parses an IANA timezone identifier (exact match first, then ASCII case-insensitive fallback).
#[must_use]
pub fn parse_zone(iana: &str) -> Option<Tz> {
    let trimmed = iana.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(tz) = trimmed.parse::<Tz>() {
        return Some(tz);
    }
    TZ_VARIANTS
        .iter()
        .copied()
        .find(|tz| tz.name().eq_ignore_ascii_case(trimmed))
}

/// Returns all known IANA timezone identifiers from `chrono-tz`.
#[must_use]
pub fn list_zones() -> Vec<&'static str> {
    TZ_VARIANTS.iter().map(|tz| tz.name()).collect()
}

/// Looks up timezone offset and DST metadata for `iana` at UTC timestamp `unix_secs`.
#[must_use]
pub fn zone_info_at(iana: &str, unix_secs: i64) -> Option<TimezoneInfo> {
    let tz = parse_zone(iana)?;
    let utc = DateTime::<Utc>::from_timestamp(unix_secs, 0)?;
    Some(timezone_info(tz, utc))
}

fn timezone_info(tz: Tz, utc: DateTime<Utc>) -> TimezoneInfo {
    let local = utc.with_timezone(&tz);
    let offset = local.offset();
    let base_offset_secs = offset.base_utc_offset().num_seconds() as i32;
    let dst_offset_secs = offset.dst_offset().num_seconds() as i32;
    let utc_offset_secs = offset.fix().local_minus_utc();
    let abbreviation = offset.abbreviation().unwrap_or("").to_owned();

    TimezoneInfo {
        name: tz.name().to_owned(),
        utc_offset_secs,
        base_offset_secs,
        dst_offset_secs,
        is_dst: dst_offset_secs != 0,
        abbreviation,
    }
}

/// Returns the UTC offset in seconds for `iana` at `unix_secs`.
#[must_use]
pub fn zone_offset_secs(iana: &str, unix_secs: i64) -> Option<i32> {
    zone_info_at(iana, unix_secs).map(|info| info.utc_offset_secs)
}

/// Returns `target_offset - reference_offset` in seconds at `unix_secs`.
#[must_use]
pub fn relative_offset_secs(
    target_iana: &str,
    reference_iana: &str,
    unix_secs: i64,
) -> Option<i32> {
    let target = zone_offset_secs(target_iana, unix_secs)?;
    let reference = zone_offset_secs(reference_iana, unix_secs)?;
    Some(target - reference)
}

/// Formats `unix_secs` in `iana` using a `chrono::strftime` format string.
///
/// Returns `None` if `iana` is unknown, `unix_secs` is out of range, or `fmt` contains invalid
/// strftime specifiers.
#[must_use]
pub fn format_in_zone(iana: &str, unix_secs: i64, fmt: &str) -> Option<String> {
    let tz = parse_zone(iana)?;
    let utc = DateTime::<Utc>::from_timestamp(unix_secs, 0)?;
    let local = tz.from_utc_datetime(&utc.naive_utc());
    let mut out = String::new();
    write!(out, "{}", local.format(fmt)).ok()?;
    Some(out)
}

/// Canonical eight-phase lunar classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LunarPhaseName {
    /// New moon (phase ≈ 0.0).
    NewMoon,
    /// Waxing crescent (phase ≈ 0.125).
    WaxingCrescent,
    /// First quarter (phase ≈ 0.25).
    FirstQuarter,
    /// Waxing gibbous (phase ≈ 0.375).
    WaxingGibbous,
    /// Full moon (phase ≈ 0.5).
    FullMoon,
    /// Waning gibbous (phase ≈ 0.625).
    WaningGibbous,
    /// Last quarter (phase ≈ 0.75).
    LastQuarter,
    /// Waning crescent (phase ≈ 0.875).
    WaningCrescent,
}

/// Lunar phase, illumination, and cycle age at a UTC instant.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct LunarPhase {
    /// Normalized synodic cycle fraction in `[0.0, 1.0)` (`0.0` = new moon, `0.5` = full moon).
    pub phase: f64,
    /// Illuminated fraction of the lunar disc in `[0.0, 1.0]`.
    pub illumination: f64,
    /// Age of the lunar cycle in days `[0.0, 29.5306)`.
    pub age_days: f64,
    /// Named phase bucket.
    pub name: LunarPhaseName,
}

/// Computes the lunar phase, illuminated fraction, age, and named bucket at `unix_secs`.
#[must_use]
pub fn lunar_phase(unix_secs: i64) -> LunarPhase {
    let solar_ecliptic_lon_deg = kylver_core::astronomy::solar_ecliptic_longitude_deg(unix_secs);
    let moon_lon_deg = lunar_ecliptic_longitude_deg(unix_secs);
    phase_from_elongation(wrap_360(moon_lon_deg - solar_ecliptic_lon_deg))
}

fn lunar_ecliptic_longitude_deg(unix_secs: i64) -> f64 {
    let jd = (unix_secs as f64) / SECS_PER_DAY + UNIX_EPOCH_JD;
    let n = jd - J2000_JD;

    // Meeus low-precision geocentric ecliptic longitude of the Moon.
    let moon_mean_lon = wrap_360(218.316 + 13.176_396 * n);
    let moon_mean_anom = wrap_360(134.963 + 13.064_993 * n).to_radians();
    wrap_360(moon_mean_lon + 6.289 * moon_mean_anom.sin())
}

fn phase_from_elongation(elongation_deg: f64) -> LunarPhase {
    let phase = elongation_deg / 360.0;
    let illumination = (0.5 * (1.0 - elongation_deg.to_radians().cos())).clamp(0.0, 1.0);
    let age_days = phase * SYNODIC_MONTH_DAYS;

    let name = classify_lunar_phase(phase);

    LunarPhase {
        phase,
        illumination,
        age_days,
        name,
    }
}

fn classify_lunar_phase(phase: f64) -> LunarPhaseName {
    let phase = if phase.is_finite() { phase } else { 0.0 };
    let bucket = ((phase * 8.0 + 0.5).floor() as i32).rem_euclid(8);
    match bucket {
        0 => LunarPhaseName::NewMoon,
        1 => LunarPhaseName::WaxingCrescent,
        2 => LunarPhaseName::FirstQuarter,
        3 => LunarPhaseName::WaxingGibbous,
        4 => LunarPhaseName::FullMoon,
        5 => LunarPhaseName::WaningGibbous,
        6 => LunarPhaseName::LastQuarter,
        _ => LunarPhaseName::WaningCrescent,
    }
}

fn wrap_360(deg: f64) -> f64 {
    if !deg.is_finite() {
        return 0.0;
    }
    let wrapped = deg.rem_euclid(360.0);
    if wrapped >= 360.0 || wrapped == 0.0 {
        0.0
    } else {
        wrapped
    }
}
#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::*;

    fn assert_chicago_offsets(info: &TimezoneInfo, total: i32, dst: i32) {
        assert_eq!(info.utc_offset_secs, total);
        assert_eq!(info.base_offset_secs, -6 * 3600);
        assert_eq!(info.dst_offset_secs, dst);
    }

    #[test]
    fn lists_and_resolves_iana_timezones_with_dst_awareness() {
        let zones = list_zones();
        assert!(zones.len() > 400);
        for zone in [
            "America/Chicago",
            "America/Sao_Paulo",
            "Europe/London",
            "Asia/Dubai",
            "Asia/Tokyo",
        ] {
            assert!(zones.contains(&zone), "missing {zone}");
        }

        assert_eq!(
            parse_zone("america/chicago"),
            Some(chrono_tz::America::Chicago)
        );
        assert_eq!(parse_zone("Not/A_Zone"), None);
        assert_eq!(parse_zone(""), None);

        // Winter: 2025-01-15T12:00:00Z -> Chicago CST (UTC-6), Tokyo JST (UTC+9).
        let winter = Utc
            .with_ymd_and_hms(2025, 1, 15, 12, 0, 0)
            .single()
            .expect("winter")
            .timestamp();
        let chi_winter = zone_info_at("America/Chicago", winter).expect("chicago winter");
        assert_chicago_offsets(&chi_winter, -6 * 3600, 0);
        assert!(!chi_winter.is_dst);
        assert_eq!(chi_winter.abbreviation, "CST");

        // Summer: 2025-07-15T12:00:00Z -> Chicago CDT (UTC-5), DST active.
        let summer = Utc
            .with_ymd_and_hms(2025, 7, 15, 12, 0, 0)
            .single()
            .expect("summer")
            .timestamp();
        let chi_summer = zone_info_at("America/Chicago", summer).expect("chicago summer");
        assert_chicago_offsets(&chi_summer, -5 * 3600, 3600);
        assert!(chi_summer.is_dst);
        assert_eq!(chi_summer.abbreviation, "CDT");

        // Tokyo has no DST: +9h year-round; +14h relative to Chicago in summer.
        let tokyo = zone_info_at("Asia/Tokyo", summer).expect("tokyo");
        assert_eq!(tokyo.utc_offset_secs, 9 * 3600);
        assert!(!tokyo.is_dst);
        assert_eq!(
            relative_offset_secs("Asia/Tokyo", "America/Chicago", summer),
            Some(14 * 3600)
        );
        assert_tokyo_formatting(winter);
    }

    fn assert_tokyo_formatting(winter: i64) {
        assert_eq!(
            format_in_zone("Asia/Tokyo", winter, "%Y-%m-%d %H:%M"),
            Some("2025-01-15 21:00".to_owned())
        );
        // Malformed strftime specifiers return None instead of panicking.
        for fmt in ["%Q", "%", "%Y %#"] {
            assert_eq!(format_in_zone("Asia/Tokyo", winter, fmt), None);
        }
    }

    #[test]
    fn computes_solar_declination_subsolar_point_and_altitude() {
        let equinox_noon = Utc
            .with_ymd_and_hms(2025, 3, 20, 12, 0, 0)
            .single()
            .expect("equinox")
            .timestamp();
        let eq_pos = solar_position(equinox_noon, 0.0, 0.0);
        assert!(
            eq_pos.declination_deg.abs() < 0.5,
            "equinox declination should be near 0°, got {}",
            eq_pos.declination_deg
        );
        assert!(
            eq_pos.altitude_deg > 87.0,
            "equinox noon at (0,0) should be near zenith, got {}",
            eq_pos.altitude_deg
        );
        let (sub_lat, sub_lon) = subsolar_point(equinox_noon);
        assert!((sub_lat - eq_pos.declination_deg).abs() < 1e-9);
        assert!(
            sub_lon.abs() < 5.0,
            "subsolar lon at 12:00Z should be near 0°, got {sub_lon}"
        );

        let june_solstice = Utc
            .with_ymd_and_hms(2025, 6, 21, 12, 0, 0)
            .single()
            .expect("june solstice")
            .timestamp();
        let june_pos = solar_position(june_solstice, 51.5074, -0.1278);
        assert!((june_pos.declination_deg - 23.44).abs() < 0.2);
        assert!((june_pos.azimuth_deg - 180.0).abs() < 10.0);

        let dec_solstice = Utc
            .with_ymd_and_hms(2025, 12, 21, 12, 0, 0)
            .single()
            .expect("dec solstice")
            .timestamp();
        let dec_pos = solar_position(dec_solstice, 0.0, 0.0);
        assert!((dec_pos.declination_deg + 23.44).abs() < 0.2);
    }

    fn assert_no_sunrise_or_sunset(times: &DaylightTimes) {
        assert!(times.sunrise_unix.is_none());
        assert!(times.sunset_unix.is_none());
    }

    #[test]
    fn computes_daylight_times_for_mid_latitudes_and_polar_regimes() {
        let equinox = Utc
            .with_ymd_and_hms(2025, 3, 20, 12, 0, 0)
            .single()
            .expect("equinox")
            .timestamp();
        let london = daylight_times(equinox, 51.5074, -0.1278);
        assert_eq!(london.kind, DaylightKind::Normal);
        let sunrise = london.sunrise_unix.expect("sunrise");
        let sunset = london.sunset_unix.expect("sunset");
        let dawn = london.civil_dawn_unix.expect("dawn");
        let dusk = london.civil_dusk_unix.expect("dusk");
        assert!(dawn < sunrise);
        let noon = london.solar_noon_unix;
        assert!(sunrise < noon);
        assert!(noon < sunset);
        assert!(sunset < dusk);
        let equinox_day_length = 43_000..=44_500;
        assert!(equinox_day_length.contains(&london.daylight_secs));

        let tokyo = daylight_times(equinox, 35.6762, 139.6503);
        assert_eq!(tokyo.kind, DaylightKind::Normal);
        assert!(equinox_day_length.contains(&tokyo.daylight_secs));
        assert!((tokyo.solar_noon_unix - equinox).abs() < 12 * 3600);

        let june = Utc
            .with_ymd_and_hms(2025, 6, 21, 12, 0, 0)
            .single()
            .expect("june")
            .timestamp();
        let tromso_summer = daylight_times(june, 69.6492, 18.9553);
        assert_eq!(tromso_summer.kind, DaylightKind::PolarDay);
        assert_eq!(tromso_summer.daylight_secs, 86_400);
        assert_no_sunrise_or_sunset(&tromso_summer);

        let dec = Utc
            .with_ymd_and_hms(2025, 12, 21, 12, 0, 0)
            .single()
            .expect("dec")
            .timestamp();
        let tromso_winter = daylight_times(dec, 69.6492, 18.9553);
        assert_eq!(tromso_winter.kind, DaylightKind::PolarNight);
        assert_eq!(tromso_winter.daylight_secs, 0);
        assert_no_sunrise_or_sunset(&tromso_winter);
    }

    #[test]
    fn computes_lunar_phase_for_known_full_and_new_moons() {
        let full_ts = Utc
            .with_ymd_and_hms(2025, 1, 13, 22, 27, 0)
            .single()
            .expect("full moon")
            .timestamp();
        let full = lunar_phase(full_ts);
        assert_eq!(full.name, LunarPhaseName::FullMoon);
        assert!(full.illumination > 0.97);
        assert!((full.phase - 0.5).abs() < 0.04);

        let new_ts = Utc
            .with_ymd_and_hms(2025, 1, 29, 12, 36, 0)
            .single()
            .expect("new moon")
            .timestamp();
        let new_m = lunar_phase(new_ts);
        assert_eq!(new_m.name, LunarPhaseName::NewMoon);
        assert!(new_m.illumination < 0.03);

        let first_q = lunar_phase(new_ts + (7.4 * 86_400.0) as i64);
        assert_eq!(first_q.name, LunarPhaseName::FirstQuarter);
        assert!((first_q.illumination - 0.5).abs() < 0.12);
        assert!(first_q.age_days > 5.0 && first_q.age_days < 10.0);
    }

    fn assert_horizontal_coordinates(pos: &SolarPosition, lat: f64, lon: f64) {
        assert!(
            pos.altitude_deg.is_finite() && (-90.0..=90.0).contains(&pos.altitude_deg),
            "invalid altitude_deg {} for ({lat}, {lon})",
            pos.altitude_deg
        );
        assert!(
            pos.azimuth_deg.is_finite() && (0.0..360.0).contains(&pos.azimuth_deg),
            "invalid azimuth_deg {} for ({lat}, {lon})",
            pos.azimuth_deg
        );
    }

    #[test]
    fn solar_position_sanitizes_nonfinite_coordinates() {
        let equinox_noon = Utc
            .with_ymd_and_hms(2025, 3, 20, 12, 0, 0)
            .single()
            .expect("equinox")
            .timestamp();

        let nonfinite = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
        let coords = [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            0.0,
            51.5074,
            -90.0,
            90.0,
            -180.0,
            180.0,
            f64::MAX,
            f64::MIN,
        ];

        for &lat in &coords {
            for &lon in &coords {
                let pos = solar_position(equinox_noon, lat, lon);
                assert!(
                    pos.declination_deg.is_finite(),
                    "non-finite declination for ({lat}, {lon})"
                );
                assert!(
                    pos.subsolar_lon_deg.is_finite()
                        && (-180.0..=180.0).contains(&pos.subsolar_lon_deg),
                    "invalid subsolar_lon_deg {} for ({lat}, {lon})",
                    pos.subsolar_lon_deg
                );
                assert!(
                    pos.equation_of_time_min.is_finite(),
                    "non-finite equation_of_time_min for ({lat}, {lon})"
                );
                assert_horizontal_coordinates(&pos, lat, lon);
            }
        }

        let origin = solar_position(equinox_noon, 0.0, 0.0);
        let with_london_lon = solar_position(equinox_noon, 0.0, -0.1278);
        let with_london_lat = solar_position(equinox_noon, 51.5074, 0.0);

        for &bad in &nonfinite {
            assert_eq!(solar_position(equinox_noon, bad, bad), origin);
            assert_eq!(solar_position(equinox_noon, bad, -0.1278), with_london_lon);
            assert_eq!(solar_position(equinox_noon, 51.5074, bad), with_london_lat);
        }
    }

    #[test]
    fn daylight_times_sanitizes_nonfinite_coordinates() {
        let equinox = Utc
            .with_ymd_and_hms(2025, 3, 20, 12, 0, 0)
            .single()
            .expect("equinox")
            .timestamp();

        let origin = daylight_times(equinox, 0.0, 0.0);
        let with_tokyo_lon = daylight_times(equinox, 0.0, 139.6503);
        let with_tokyo_lat = daylight_times(equinox, 35.6762, 0.0);

        assert_eq!(origin.kind, DaylightKind::Normal);
        assert!(origin.sunrise_unix.is_some());
        assert!(origin.sunset_unix.is_some());

        for &bad in &[f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(daylight_times(equinox, bad, bad), origin);
            assert_eq!(daylight_times(equinox, bad, 139.6503), with_tokyo_lon);
            assert_eq!(daylight_times(equinox, 35.6762, bad), with_tokyo_lat);
        }
    }

    #[test]
    fn angle_wrappers_guard_nonfinite_and_range_bounds() {
        for &bad in &[f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(wrap_360(bad), 0.0);
        }

        for &edge in &[-1e-20, -0.0, 0.0, 180.0, -180.0, 360.0, f64::MAX, f64::MIN] {
            let w360 = wrap_360(edge);
            assert!(
                w360.is_finite() && (0.0..360.0).contains(&w360),
                "wrap_360({edge}) = {w360}"
            );
        }
    }
}
