// SPDX-License-Identifier: MIT

//! Pure-Rust solar ephemeris calculations (declination, subsolar coordinates, topocentric
//! altitude/azimuth, sunrise/sunset, civil twilight, and polar day/night classification) with
//! zero timezone-database dependencies so both `kylver-compositor` (Night Light) and
//! `kylver-services` (world clock / calendar) share one authoritative math implementation.

use serde::{Deserialize, Serialize};

const SECS_PER_DAY: f64 = 86_400.0;
const J2000_JD: f64 = 2_451_545.0;
const UNIX_EPOCH_JD: f64 = 2_440_587.5;

enum Zenith {
    Sunrise,
    CivilTwilight,
}

impl Zenith {
    fn degrees(&self) -> f64 {
        match self {
            // Atmospheric refraction (34') and solar semidiameter (16').
            Self::Sunrise => 90.833,
            Self::CivilTwilight => 96.0,
        }
    }
}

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

/// Keep fractional seconds through solar noon and crossing refinement.
#[derive(Clone, Copy)]
struct SolarInstant(f64);

fn solar_ephemeris(SolarInstant(unix_secs): SolarInstant) -> SolarEphemeris {
    let unix_secs = if unix_secs.is_finite() {
        unix_secs
    } else {
        0.0
    };
    let jd = unix_secs / SECS_PER_DAY + UNIX_EPOCH_JD;
    let n = jd - J2000_JD;

    // Mean longitude and mean anomaly of the Sun (USNO / Meeus low-precision).
    let mean_lon = Degrees(280.460 + 0.985_647_4 * n).unsigned();
    let mean_anom_rad = Degrees(357.528 + 0.985_600_3 * n).unsigned().to_radians();

    let ecliptic_lon_deg =
        Degrees(mean_lon + 1.915 * mean_anom_rad.sin() + 0.020 * (2.0 * mean_anom_rad).sin())
            .unsigned();
    let ecliptic_lon_rad = ecliptic_lon_deg.to_radians();

    let obliquity_rad = (23.439 - 0.000_000_4 * n).to_radians();

    let right_ascension_deg = Degrees(
        (obliquity_rad.cos() * ecliptic_lon_rad.sin())
            .atan2(ecliptic_lon_rad.cos())
            .to_degrees(),
    )
    .unsigned();
    let declination_rad = (obliquity_rad.sin() * ecliptic_lon_rad.sin())
        .clamp(-1.0, 1.0)
        .asin();

    let gmst_deg = Degrees(280.460_618_37 + 360.985_647_366_29 * n).unsigned();
    let equation_of_time_min = 4.0 * Degrees(mean_lon - right_ascension_deg).signed();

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
    solar_ephemeris(SolarInstant(unix_secs as f64)).ecliptic_lon_deg
}

/// Returns the Earth subsolar `(latitude_deg, longitude_deg)` at `unix_secs`.
#[must_use]
pub fn subsolar_point(unix_secs: i64) -> (f64, f64) {
    let eph = solar_ephemeris(SolarInstant(unix_secs as f64));
    (eph.declination_rad.to_degrees(), eph.subsolar_longitude())
}

impl SolarEphemeris {
    fn subsolar_longitude(&self) -> f64 {
        Degrees(self.right_ascension_deg - self.gmst_deg).signed()
    }
}

struct Observer {
    lat_rad: f64,
    lon_deg: f64,
}

impl Observer {
    fn new(Degrees(lat_deg): Degrees, longitude: Degrees) -> Self {
        let lat_deg = if lat_deg.is_finite() {
            lat_deg.clamp(-90.0, 90.0)
        } else {
            0.0
        };
        Self {
            lat_rad: lat_deg.to_radians(),
            lon_deg: longitude.signed(),
        }
    }
}

/// Computes instantaneous solar coordinates and observer elevation/azimuth at `(lat_deg, lon_deg)`.
#[must_use]
pub fn solar_position(unix_secs: i64, lat_deg: f64, lon_deg: f64) -> SolarPosition {
    let eph = solar_ephemeris(SolarInstant(unix_secs as f64));
    observer_position(&eph, Observer::new(Degrees(lat_deg), Degrees(lon_deg)))
}

fn observer_position(eph: &SolarEphemeris, observer: Observer) -> SolarPosition {
    let Observer { lat_rad, lon_deg } = observer;
    let hour_angle_rad = Degrees(eph.gmst_deg + lon_deg - eph.right_ascension_deg)
        .signed()
        .to_radians();

    let sin_alt = (lat_rad.sin() * eph.declination_rad.sin()
        + lat_rad.cos() * eph.declination_rad.cos() * hour_angle_rad.cos())
    .clamp(-1.0, 1.0);
    let altitude_deg = sin_alt.asin().to_degrees();

    let az_y = -eph.declination_rad.cos() * hour_angle_rad.sin();
    let az_x = eph.declination_rad.sin() * lat_rad.cos()
        - eph.declination_rad.cos() * lat_rad.sin() * hour_angle_rad.cos();
    let azimuth_deg = Degrees(az_y.atan2(az_x).to_degrees()).unsigned();

    SolarPosition {
        declination_deg: eph.declination_rad.to_degrees(),
        subsolar_lon_deg: eph.subsolar_longitude(),
        equation_of_time_min: eph.equation_of_time_min,
        altitude_deg,
        azimuth_deg,
    }
}

/// Computes sunrise, sunset, solar noon, civil twilight, and daylight duration for the local
/// solar day containing `unix_secs` at `(lat_deg, lon_deg)`.
#[must_use]
pub fn daylight_times(unix_secs: i64, lat_deg: f64, lon_deg: f64) -> DaylightTimes {
    let observer = Observer::new(Degrees(lat_deg), Degrees(lon_deg));
    let day = SolarDay::at(observer, SolarInstant(unix_secs as f64));
    let noon_eph = solar_ephemeris(day.noon_utc);
    let solar_noon_unix = day.noon_utc.0.round() as i64;

    let (kind, sunrise_unix, sunset_unix, daylight_secs) = day.daylight(&noon_eph);
    let (civil_dawn_unix, civil_dusk_unix) = day.civil_twilight(&noon_eph);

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

struct SolarDay {
    lat_rad: f64,
    mean_noon: f64,
    noon_utc: SolarInstant,
}

impl SolarDay {
    fn at(observer: Observer, instant: SolarInstant) -> Self {
        // Anchor to the observer's local solar day even far from UTC.
        let approx_local_solar_secs = instant.0 + observer.lon_deg * 240.0;
        let solar_day_index = (approx_local_solar_secs / SECS_PER_DAY).floor();
        let utc_day_start = solar_day_index * SECS_PER_DAY;
        let mean_noon = utc_day_start + 43_200.0 - observer.lon_deg * 240.0;

        // Two-pass refinement of solar noon using the equation of time.
        let mut noon_utc = SolarInstant(mean_noon);
        for _ in 0..2 {
            let eph = solar_ephemeris(noon_utc);
            noon_utc = SolarInstant(mean_noon - eph.equation_of_time_min * 60.0);
        }
        Self {
            lat_rad: observer.lat_rad,
            mean_noon,
            noon_utc,
        }
    }

    fn civil_twilight(&self, noon: &SolarEphemeris) -> (Option<i64>, Option<i64>) {
        match hour_angle_for_zenith(self, noon, Zenith::CivilTwilight) {
            ZenithCrossing::Crosses(angle) => (
                Some((self.noon_utc.0 - angle.seconds).round() as i64),
                Some((self.noon_utc.0 + angle.seconds).round() as i64),
            ),
            ZenithCrossing::AlwaysAbove | ZenithCrossing::AlwaysBelow => (None, None),
        }
    }

    fn daylight(&self, noon: &SolarEphemeris) -> (DaylightKind, Option<i64>, Option<i64>, u32) {
        match hour_angle_for_zenith(self, noon, Zenith::Sunrise) {
            ZenithCrossing::Crosses(half_day_secs) => {
                let (rise, set) = self.refine_crossings(half_day_secs);
                let duration = set.saturating_sub(rise).clamp(0, 86_400) as u32;
                (DaylightKind::Normal, Some(rise), Some(set), duration)
            }
            ZenithCrossing::AlwaysAbove => (DaylightKind::PolarDay, None, None, 86_400),
            ZenithCrossing::AlwaysBelow => (DaylightKind::PolarNight, None, None, 0),
        }
    }

    // Refine sunrise/sunset with declination at the actual crossing times.
    fn refine_crossings(&self, half_day_secs: HourAngle) -> (i64, i64) {
        let rise_eph = solar_ephemeris(SolarInstant(self.noon_utc.0 - half_day_secs.seconds));
        let set_eph = solar_ephemeris(SolarInstant(self.noon_utc.0 + half_day_secs.seconds));
        let rise_ha = self.hour_angle_or(&rise_eph, half_day_secs);
        let set_ha = self.hour_angle_or(&set_eph, half_day_secs);
        let rise_noon = self.mean_noon - rise_eph.equation_of_time_min * 60.0;
        let set_noon = self.mean_noon - set_eph.equation_of_time_min * 60.0;
        let rise = (rise_noon - rise_ha).round() as i64;
        let set = (set_noon + set_ha).round() as i64;
        (rise, set)
    }

    fn hour_angle_or(&self, eph: &SolarEphemeris, fallback: HourAngle) -> f64 {
        match hour_angle_for_zenith(self, eph, Zenith::Sunrise) {
            ZenithCrossing::Crosses(angle) => angle.seconds,
            ZenithCrossing::AlwaysAbove | ZenithCrossing::AlwaysBelow => fallback.seconds,
        }
    }
}

/// Solar hour angle expressed as a time offset from noon.
#[derive(Clone, Copy)]
struct HourAngle {
    seconds: f64,
}

enum ZenithCrossing {
    Crosses(HourAngle),
    AlwaysAbove,
    AlwaysBelow,
}

fn hour_angle_for_zenith(day: &SolarDay, eph: &SolarEphemeris, zenith: Zenith) -> ZenithCrossing {
    let lat_rad = day.lat_rad;
    let dec_rad = eph.declination_rad;
    let zenith_deg = zenith.degrees();
    if ![lat_rad, dec_rad, zenith_deg]
        .into_iter()
        .all(f64::is_finite)
    {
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
        ZenithCrossing::Crosses(HourAngle {
            seconds: ha_deg * 240.0,
        })
    }
}

struct Degrees(f64);

impl Degrees {
    fn unsigned(self) -> f64 {
        if !self.0.is_finite() {
            return 0.0;
        }
        let wrapped = self.0.rem_euclid(360.0);
        if wrapped >= 360.0 || wrapped == 0.0 {
            0.0
        } else {
            wrapped
        }
    }

    fn signed(self) -> f64 {
        let wrapped = self.unsigned();
        if wrapped >= 180.0 {
            wrapped - 360.0
        } else {
            wrapped
        }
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
        assert_twilight_order(&london);
        assert!((43_000..=44_500).contains(&london.daylight_secs));

        let tokyo = daylight_times(EQUINOX_2025_NOON, 35.6762, 139.6503);
        assert_eq!(tokyo.kind, DaylightKind::Normal);
        assert!((43_000..=44_500).contains(&tokyo.daylight_secs));
        assert!((tokyo.solar_noon_unix - EQUINOX_2025_NOON).abs() < 12 * 3600);

        let tromso_summer = daylight_times(JUNE_SOLSTICE_2025_NOON, 69.6492, 18.9553);
        assert_eq!(tromso_summer.kind, DaylightKind::PolarDay);
        assert_eq!(tromso_summer.daylight_secs, 86_400);
        assert_no_crossings(&tromso_summer);

        let tromso_winter = daylight_times(DEC_SOLSTICE_2025_NOON, 69.6492, 18.9553);
        assert_eq!(tromso_winter.kind, DaylightKind::PolarNight);
        assert_eq!(tromso_winter.daylight_secs, 0);
        assert_no_crossings(&tromso_winter);
    }

    fn assert_no_crossings(day: &DaylightTimes) {
        assert!(day.sunrise_unix.is_none());
        assert!(day.sunset_unix.is_none());
    }

    fn assert_twilight_order(london: &DaylightTimes) {
        assert_eq!(london.kind, DaylightKind::Normal);
        let sunrise = london.sunrise_unix.expect("sunrise");
        let sunset = london.sunset_unix.expect("sunset");
        let dawn = london.civil_dawn_unix.expect("dawn");
        let dusk = london.civil_dusk_unix.expect("dusk");
        assert!(dawn < sunrise);
        assert!(sunrise < london.solar_noon_unix);
        assert!(london.solar_noon_unix < sunset);
        assert!(sunset < dusk);
    }
}
