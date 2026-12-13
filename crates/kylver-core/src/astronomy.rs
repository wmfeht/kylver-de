//! Pure-Rust solar ephemeris calculations (declination, subsolar coordinates, topocentric
//! altitude/azimuth, sunrise/sunset, civil twilight, and polar day/night classification) with
//! zero timezone-database dependencies so both `kylver-compositor` (Night Light) and
//! `kylver-services` (world clock / calendar) share one authoritative math implementation.

use serde::{Deserialize, Serialize};

const SECS_PER_DAY: f64 = 86_400.0;
const J2000_JD: f64 = 2_451_545.0;
const UNIX_EPOCH_JD: f64 = 2_440_587.5;
/// Official sunrise/sunset solar zenith angle accounting for atmospheric refraction (34') and
/// solar semidiameter (16').
const SUNRISE_ZENITH_DEG: f64 = 90.833;
/// Civil twilight zenith angle (sun 6° below horizon).
const CIVIL_TWILIGHT_ZENITH_DEG: f64 = 96.0;

/// Instantaneous solar coordinates and topocentric elevation/azimuth for an observer.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SolarPosition {
    /// Solar declination (subsolar latitude) in degrees `[-23.44, +23.44]`.
    pub declination_deg: f64,
    /// Subsolar longitude in degrees `[-180.0, 180.0]` for global day/night terminator rendering.
    pub subsolar_lon_deg: f64,
    /// Equation of time in minutes (`apparent_solar_time - mean_solar_time`).
    pub equation_of_time_min: f64,
    /// Solar elevation above the horizon in degrees `[-90.0, +90.0]`.
    pub altitude_deg: f64,
    /// Solar azimuth in degrees `[0.0, 360.0)` clockwise from true North.
    pub azimuth_deg: f64,
}

/// Classification of the 24-hour daylight regime at a latitude/date.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DaylightKind {
    /// Standard day with both sunrise and sunset crossings.
    Normal,
    /// Sun remains above the horizon for the entire 24-hour period (midnight sun).
    PolarDay,
    /// Sun remains below the horizon for the entire 24-hour period.
    PolarNight,
}

/// Daily solar noon, sunrise/sunset, and civil twilight timestamps for an observer location.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaylightTimes {
    /// Daylight regime classification for the observer's local solar day.
    pub kind: DaylightKind,
    /// UTC unix timestamp of solar noon for the observer's local solar day.
    pub solar_noon_unix: i64,
    /// UTC unix timestamp of sunrise (`None` during polar day or polar night).
    pub sunrise_unix: Option<i64>,
    /// UTC unix timestamp of sunset (`None` during polar day or polar night).
    pub sunset_unix: Option<i64>,
    /// UTC unix timestamp of civil dawn (sun 6° below horizon).
    pub civil_dawn_unix: Option<i64>,
    /// UTC unix timestamp of civil dusk (sun 6° below horizon).
    pub civil_dusk_unix: Option<i64>,
    /// Duration of daylight in seconds (`0` for polar night, `86_400` for polar day).
    pub daylight_secs: u32,
}

struct SolarEphemeris {
    ecliptic_lon_deg: f64,
    right_ascension_deg: f64,
    declination_rad: f64,
    equation_of_time_min: f64,
    gmst_deg: f64,
}

fn solar_ephemeris(unix_secs: f64) -> SolarEphemeris {
    let unix_secs = if unix_secs.is_finite() {
        unix_secs
    } else {
        0.0
    };
    let jd = unix_secs / SECS_PER_DAY + UNIX_EPOCH_JD;
    let n = jd - J2000_JD;

    // Mean longitude and mean anomaly of the Sun (USNO / Meeus low-precision).
    let mean_lon = wrap_360(280.460 + 0.985_647_4 * n);
    let mean_anom_rad = wrap_360(357.528 + 0.985_600_3 * n).to_radians();

    let ecliptic_lon_deg =
        wrap_360(mean_lon + 1.915 * mean_anom_rad.sin() + 0.020 * (2.0 * mean_anom_rad).sin());
    let ecliptic_lon_rad = ecliptic_lon_deg.to_radians();

    let obliquity_rad = (23.439 - 0.000_000_4 * n).to_radians();

    let right_ascension_deg = wrap_360(
        (obliquity_rad.cos() * ecliptic_lon_rad.sin())
            .atan2(ecliptic_lon_rad.cos())
            .to_degrees(),
    );
    let declination_rad = (obliquity_rad.sin() * ecliptic_lon_rad.sin())
        .clamp(-1.0, 1.0)
        .asin();

    let gmst_deg = wrap_360(280.460_618_37 + 360.985_647_366_29 * n);
    let equation_of_time_min = 4.0 * wrap_180(mean_lon - right_ascension_deg);

    SolarEphemeris {
        ecliptic_lon_deg,
        right_ascension_deg,
        declination_rad,
        equation_of_time_min,
        gmst_deg,
    }
}

/// Returns the apparent geocentric ecliptic longitude of the Sun in degrees `[0.0, 360.0)`.
#[must_use]
pub fn solar_ecliptic_longitude_deg(unix_secs: i64) -> f64 {
    solar_ephemeris(unix_secs as f64).ecliptic_lon_deg
}

/// Returns the Earth subsolar `(latitude_deg, longitude_deg)` at `unix_secs`.
#[must_use]
pub fn subsolar_point(unix_secs: i64) -> (f64, f64) {
    let eph = solar_ephemeris(unix_secs as f64);
    (
        eph.declination_rad.to_degrees(),
        wrap_180(eph.right_ascension_deg - eph.gmst_deg),
    )
}

/// Computes instantaneous solar coordinates and observer elevation/azimuth at `(lat_deg, lon_deg)`.
#[must_use]
pub fn solar_position(unix_secs: i64, lat_deg: f64, lon_deg: f64) -> SolarPosition {
    let eph = solar_ephemeris(unix_secs as f64);
    let lat_rad = sanitize_lat_deg(lat_deg).to_radians();
    let lon_deg = sanitize_lon_deg(lon_deg);
    let hour_angle_rad = wrap_180(eph.gmst_deg + lon_deg - eph.right_ascension_deg).to_radians();

    let sin_alt = (lat_rad.sin() * eph.declination_rad.sin()
        + lat_rad.cos() * eph.declination_rad.cos() * hour_angle_rad.cos())
    .clamp(-1.0, 1.0);
    let altitude_deg = sin_alt.asin().to_degrees();

    let az_y = -eph.declination_rad.cos() * hour_angle_rad.sin();
    let az_x = eph.declination_rad.sin() * lat_rad.cos()
        - eph.declination_rad.cos() * lat_rad.sin() * hour_angle_rad.cos();
    let azimuth_deg = wrap_360(az_y.atan2(az_x).to_degrees());

    SolarPosition {
        declination_deg: eph.declination_rad.to_degrees(),
        subsolar_lon_deg: wrap_180(eph.right_ascension_deg - eph.gmst_deg),
        equation_of_time_min: eph.equation_of_time_min,
        altitude_deg,
        azimuth_deg,
    }
}

/// Computes sunrise, sunset, solar noon, civil twilight, and daylight duration for the local
/// solar day containing `unix_secs` at `(lat_deg, lon_deg)`.
#[must_use]
pub fn daylight_times(unix_secs: i64, lat_deg: f64, lon_deg: f64) -> DaylightTimes {
    let lat_rad = sanitize_lat_deg(lat_deg).to_radians();
    let lon_clamped = sanitize_lon_deg(lon_deg);

    // Anchor to the observer's local solar day so longitudes far from UTC compute the right day.
    let approx_local_solar_secs = unix_secs as f64 + lon_clamped * 240.0;
    let solar_day_index = (approx_local_solar_secs / SECS_PER_DAY).floor();
    let utc_day_start = solar_day_index * SECS_PER_DAY;

    // Two-pass refinement of solar noon using the equation of time.
    let mut noon_utc = utc_day_start + 43_200.0 - lon_clamped * 240.0;
    for _ in 0..2 {
        let eph = solar_ephemeris(noon_utc);
        noon_utc = utc_day_start + 43_200.0 - lon_clamped * 240.0 - eph.equation_of_time_min * 60.0;
    }

    let noon_eph = solar_ephemeris(noon_utc);
    let solar_noon_unix = noon_utc.round() as i64;

    let (kind, sunrise_unix, sunset_unix, daylight_secs) =
        match hour_angle_secs_for_zenith(lat_rad, noon_eph.declination_rad, SUNRISE_ZENITH_DEG) {
            ZenithCrossing::Crosses(half_day_secs) => {
                // Refine sunrise/sunset with declination at the actual crossing times.
                let rise_eph = solar_ephemeris(noon_utc - half_day_secs);
                let set_eph = solar_ephemeris(noon_utc + half_day_secs);
                let rise_ha = match hour_angle_secs_for_zenith(
                    lat_rad,
                    rise_eph.declination_rad,
                    SUNRISE_ZENITH_DEG,
                ) {
                    ZenithCrossing::Crosses(s) => s,
                    _ => half_day_secs,
                };
                let set_ha = match hour_angle_secs_for_zenith(
                    lat_rad,
                    set_eph.declination_rad,
                    SUNRISE_ZENITH_DEG,
                ) {
                    ZenithCrossing::Crosses(s) => s,
                    _ => half_day_secs,
                };
                let rise_noon = utc_day_start + 43_200.0
                    - lon_clamped * 240.0
                    - rise_eph.equation_of_time_min * 60.0;
                let set_noon = utc_day_start + 43_200.0
                    - lon_clamped * 240.0
                    - set_eph.equation_of_time_min * 60.0;
                let rise = (rise_noon - rise_ha).round() as i64;
                let set = (set_noon + set_ha).round() as i64;
                let duration = set.saturating_sub(rise).clamp(0, 86_400) as u32;
                (DaylightKind::Normal, Some(rise), Some(set), duration)
            }
            ZenithCrossing::AlwaysAbove => (DaylightKind::PolarDay, None, None, 86_400),
            ZenithCrossing::AlwaysBelow => (DaylightKind::PolarNight, None, None, 0),
        };

    let (civil_dawn_unix, civil_dusk_unix) = match hour_angle_secs_for_zenith(
        lat_rad,
        noon_eph.declination_rad,
        CIVIL_TWILIGHT_ZENITH_DEG,
    ) {
        ZenithCrossing::Crosses(ha_secs) => (
            Some((noon_utc - ha_secs).round() as i64),
            Some((noon_utc + ha_secs).round() as i64),
        ),
        ZenithCrossing::AlwaysAbove | ZenithCrossing::AlwaysBelow => (None, None),
    };

    DaylightTimes {
        kind,
        solar_noon_unix,
        sunrise_unix,
        sunset_unix,
        civil_dawn_unix,
        civil_dusk_unix,
        daylight_secs,
    }
}

enum ZenithCrossing {
    Crosses(f64),
    AlwaysAbove,
    AlwaysBelow,
}

fn hour_angle_secs_for_zenith(lat_rad: f64, dec_rad: f64, zenith_deg: f64) -> ZenithCrossing {
    if !lat_rad.is_finite() || !dec_rad.is_finite() || !zenith_deg.is_finite() {
        return ZenithCrossing::AlwaysBelow;
    }

    let denom = lat_rad.cos() * dec_rad.cos();
    let cos_z = zenith_deg.to_radians().cos();
    let numerator = cos_z - lat_rad.sin() * dec_rad.sin();

    if denom.abs() < 1e-12 {
        return if numerator <= 0.0 {
            ZenithCrossing::AlwaysAbove
        } else {
            ZenithCrossing::AlwaysBelow
        };
    }

    let cos_ha = numerator / denom;
    if cos_ha < -1.0 {
        ZenithCrossing::AlwaysAbove
    } else if cos_ha > 1.0 {
        ZenithCrossing::AlwaysBelow
    } else {
        let ha_deg = cos_ha.clamp(-1.0, 1.0).acos().to_degrees();
        ZenithCrossing::Crosses(ha_deg * 240.0)
    }
}

fn sanitize_lat_deg(lat_deg: f64) -> f64 {
    if lat_deg.is_finite() {
        lat_deg.clamp(-90.0, 90.0)
    } else {
        0.0
    }
}

fn sanitize_lon_deg(lon_deg: f64) -> f64 {
    wrap_180(lon_deg)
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

fn wrap_180(deg: f64) -> f64 {
    if !deg.is_finite() {
        return 0.0;
    }
    let wrapped = wrap_360(deg);
    if wrapped >= 180.0 {
        wrapped - 360.0
    } else {
        wrapped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixed UTC timestamps matching 2025 astronomical dates (no `chrono` dependency needed).
    const EQUINOX_2025_NOON: i64 = 1_742_472_000; // 2025-03-20T12:00:00Z
    const JUNE_SOLSTICE_2025_NOON: i64 = 1_750_507_200; // 2025-06-21T12:00:00Z
    const DEC_SOLSTICE_2025_NOON: i64 = 1_766_318_400; // 2025-12-21T12:00:00Z

    #[test]
    fn computes_solar_declination_subsolar_point_and_altitude() {
        let eq_pos = solar_position(EQUINOX_2025_NOON, 0.0, 0.0);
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
        let (sub_lat, sub_lon) = subsolar_point(EQUINOX_2025_NOON);
        assert!((sub_lat - eq_pos.declination_deg).abs() < 1e-9);
        assert!(
            sub_lon.abs() < 5.0,
            "subsolar lon at 12:00Z should be near 0°, got {sub_lon}"
        );

        let june_pos = solar_position(JUNE_SOLSTICE_2025_NOON, 51.5074, -0.1278);
        assert!((june_pos.declination_deg - 23.44).abs() < 0.2);
        assert!((june_pos.azimuth_deg - 180.0).abs() < 10.0);

        let dec_pos = solar_position(DEC_SOLSTICE_2025_NOON, 0.0, 0.0);
        assert!((dec_pos.declination_deg + 23.44).abs() < 0.2);
    }

    #[test]
    fn computes_daylight_times_for_mid_latitudes_and_polar_regimes() {
        let london = daylight_times(EQUINOX_2025_NOON, 51.5074, -0.1278);
        assert_eq!(london.kind, DaylightKind::Normal);
        let sunrise = london.sunrise_unix.expect("sunrise");
        let sunset = london.sunset_unix.expect("sunset");
        let dawn = london.civil_dawn_unix.expect("dawn");
        let dusk = london.civil_dusk_unix.expect("dusk");
        assert!(dawn < sunrise);
        assert!(sunrise < london.solar_noon_unix);
        assert!(london.solar_noon_unix < sunset);
        assert!(sunset < dusk);
        assert!((43_000..=44_500).contains(&london.daylight_secs));

        let tokyo = daylight_times(EQUINOX_2025_NOON, 35.6762, 139.6503);
        assert_eq!(tokyo.kind, DaylightKind::Normal);
        assert!((43_000..=44_500).contains(&tokyo.daylight_secs));
        assert!((tokyo.solar_noon_unix - EQUINOX_2025_NOON).abs() < 12 * 3600);

        let tromso_summer = daylight_times(JUNE_SOLSTICE_2025_NOON, 69.6492, 18.9553);
        assert_eq!(tromso_summer.kind, DaylightKind::PolarDay);
        assert_eq!(tromso_summer.daylight_secs, 86_400);
        assert!(tromso_summer.sunrise_unix.is_none());
        assert!(tromso_summer.sunset_unix.is_none());

        let tromso_winter = daylight_times(DEC_SOLSTICE_2025_NOON, 69.6492, 18.9553);
        assert_eq!(tromso_winter.kind, DaylightKind::PolarNight);
        assert_eq!(tromso_winter.daylight_secs, 0);
        assert!(tromso_winter.sunrise_unix.is_none());
        assert!(tromso_winter.sunset_unix.is_none());
    }
}
