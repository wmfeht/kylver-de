// SPDX-License-Identifier: MIT

use kylver_services::tz::{
    DaylightKind, DaylightTimes, SolarPosition, daylight_times, format_in_zone, lunar_phase,
    parse_zone, relative_offset_secs, solar_position, subsolar_point, zone_info_at,
    zone_offset_secs,
};

use super::{ConfigThemeTzAction, FloatInput};
use tear_host::Choice;

pub(super) fn check_zone(
    zone_a: &str,
    zone_b: &str,
    unix_secs: i64,
    fmt: &str,
) -> Result<(), (String, String)> {
    let zone = ZonedInstant { zone_a, unix_secs };
    zone.check_offset()?;
    zone.check_relative_offset(zone_b)?;
    // format_in_zone must never panic even on malformed strftime strings.
    let formatted = format_in_zone(zone_a, unix_secs, fmt);
    if matches!(fmt, "%Q" | "%" | "%#") && formatted.is_some() {
        return Err((
            "tz-format-rejects-malformed-spec".to_owned(),
            format!("format_in_zone accepted malformed fmt {fmt:?}: {formatted:?}"),
        ));
    }
    Ok(())
}

struct ZonedInstant<'a> {
    zone_a: &'a str,
    unix_secs: i64,
}

impl ZonedInstant<'_> {
    fn check_relative_offset(&self, zone_b: &str) -> Result<(), (String, String)> {
        let Self { zone_a, unix_secs } = *self;
        // Antisymmetry of relative_offset_secs.
        let ab = relative_offset_secs(zone_a, zone_b, unix_secs);
        let ba = relative_offset_secs(zone_b, zone_a, unix_secs);
        match (ab, ba) {
            (Some(x), Some(y)) if x != -y => {
                return Err((
                    "tz-relative-offset-antisymmetric".to_owned(),
                    format!("relative_offset({zone_a}, {zone_b})={x} != -({y})"),
                ));
            }
            (Some(_), None) | (None, Some(_)) => {
                return Err((
                    "tz-relative-offset-symmetry-option".to_owned(),
                    format!("relative_offset asymmetric Some/None for {zone_a}, {zone_b}"),
                ));
            }
            _ => {}
        }
        Ok(())
    }

    fn check_offset(&self) -> Result<(), (String, String)> {
        let Self { zone_a, unix_secs } = *self;
        check_zone_case(zone_a)?;
        if let Some(info) = zone_info_at(zone_a, unix_secs) {
            if info.utc_offset_secs != info.base_offset_secs + info.dst_offset_secs {
                return Err((
                    "tz-offset-sum".to_owned(),
                    format!(
                        "utc_offset={} != base {} + dst {} for {zone_a} at {unix_secs}",
                        info.utc_offset_secs, info.base_offset_secs, info.dst_offset_secs
                    ),
                ));
            }
            if info.is_dst != (info.dst_offset_secs != 0) {
                return Err((
                    "tz-is-dst-agrees".to_owned(),
                    format!("is_dst disagrees with dst_offset_secs for {info:?}"),
                ));
            }
            if zone_offset_secs(zone_a, unix_secs) != Some(info.utc_offset_secs) {
                return Err((
                    "tz-zone-offset-agrees".to_owned(),
                    format!("zone_offset_secs disagrees with zone_info_at for {zone_a}"),
                ));
            }
        }
        Ok(())
    }
}

fn check_zone_case(zone_a: &str) -> Result<(), (String, String)> {
    // Case-insensitive parse_zone agreement.
    if parse_zone(zone_a) != parse_zone(&zone_a.to_ascii_lowercase())
        || parse_zone(zone_a) != parse_zone(&zone_a.to_ascii_uppercase())
    {
        return Err((
            "tz-parse-case-insensitive".to_owned(),
            format!("parse_zone not case-insensitive for {zone_a:?}"),
        ));
    }
    Ok(())
}

struct Observation {
    unix_secs: i64,
    lat_deg: f64,
    lon_deg: f64,
}

pub(super) fn check_ephemeris(
    unix_secs: i64,
    lat_deg: f64,
    lon_deg: f64,
) -> Result<(), (String, String)> {
    let observation = Observation {
        unix_secs,
        lat_deg,
        lon_deg,
    };
    observation.check_sun()?;
    observation.check_daylight()?;
    observation.check_moon()
}

fn finite_position(pos: &SolarPosition) -> bool {
    [
        pos.declination_deg,
        pos.subsolar_lon_deg,
        pos.equation_of_time_min,
        pos.altitude_deg,
        pos.azimuth_deg,
    ]
    .into_iter()
    .all(f64::is_finite)
}

fn check_subsolar(pos: &SolarPosition, unix_secs: i64) -> Result<(), (String, String)> {
    let (sub_lat, sub_lon) = subsolar_point(unix_secs);
    if (sub_lat - pos.declination_deg).abs() > 1e-9 || (sub_lon - pos.subsolar_lon_deg).abs() > 1e-9
    {
        return Err((
            "solar-subsolar-agrees".to_owned(),
            format!(
                "subsolar_point ({sub_lat}, {sub_lon}) != solar_position ({}, {})",
                pos.declination_deg, pos.subsolar_lon_deg
            ),
        ));
    }
    Ok(())
}

impl Observation {
    fn check_sun(&self) -> Result<(), (String, String)> {
        let Self {
            unix_secs,
            lat_deg,
            lon_deg,
        } = *self;
        let pos = solar_position(unix_secs, lat_deg, lon_deg);
        check_subsolar(&pos, unix_secs)?;
        if !finite_position(&pos) {
            return Err((
                "solar-position-always-finite".to_owned(),
                format!(
                    "solar_position({unix_secs}, {lat_deg}, {lon_deg}) returned non-finite field: {pos:?}"
                ),
            ));
        }

        if !(-90.0..=90.0).contains(&pos.altitude_deg) || !(0.0..360.0).contains(&pos.azimuth_deg) {
            return Err((
                "solar-position-ranges".to_owned(),
                format!("solar_position({unix_secs}, {lat_deg}, {lon_deg}) out of range: {pos:?}"),
            ));
        }
        Ok(())
    }

    fn check_daylight(&self) -> Result<(), (String, String)> {
        let Self {
            unix_secs,
            lat_deg,
            lon_deg,
        } = *self;
        let dl = daylight_times(unix_secs, lat_deg, lon_deg);
        match dl.kind {
            DaylightKind::PolarDay => {
                if !polar_day_length(&dl, 86400) {
                    return Err((
                        "daylight-polar-day-invariants".to_owned(),
                        format!("PolarDay violated invariants: {dl:?}"),
                    ));
                }
            }
            DaylightKind::PolarNight => {
                if !polar_day_length(&dl, 0) {
                    return Err((
                        "daylight-polar-night-invariants".to_owned(),
                        format!("PolarNight violated invariants: {dl:?}"),
                    ));
                }
            }
            DaylightKind::Normal => self.check_normal_day(dl)?,
        }
        Ok(())
    }

    fn check_normal_day(&self, dl: DaylightTimes) -> Result<(), (String, String)> {
        let Self {
            unix_secs,
            lat_deg,
            lon_deg,
        } = *self;
        let (Some(rise), Some(set)) = (dl.sunrise_unix, dl.sunset_unix) else {
            return Err((
                "daylight-normal-has-rise-set".to_owned(),
                format!("Normal day missing sunrise/sunset: {dl:?}"),
            ));
        };
        let noon_between = rise <= dl.solar_noon_unix && dl.solar_noon_unix <= set;
        if !(noon_between && rise < set) {
            return Err((
                "daylight-rise-noon-set-order".to_owned(),
                format!(
                    "Normal day ordering violated for lat={lat_deg} lon={lon_deg} ts={unix_secs}: {dl:?}"
                ),
            ));
        }
        if dl.daylight_secs > 86_400 {
            return Err((
                "daylight-secs-bounded".to_owned(),
                format!("daylight_secs > 86400: {dl:?}"),
            ));
        }
        self.check_twilight(&dl, rise, set)
    }

    fn check_twilight(
        &self,
        dl: &DaylightTimes,
        rise: i64,
        set: i64,
    ) -> Result<(), (String, String)> {
        let Self {
            unix_secs,
            lat_deg,
            lon_deg,
        } = *self;
        if let Some(dawn) = dl.civil_dawn_unix
            && dawn > rise
        {
            return Err((
                "daylight-dawn-before-sunrise".to_owned(),
                format!(
                    "civil_dawn ({dawn}) > sunrise ({rise}) at lat={lat_deg} lon={lon_deg} ts={unix_secs}: {dl:?}"
                ),
            ));
        }
        if let Some(dusk) = dl.civil_dusk_unix
            && dusk < set
        {
            return Err((
                "daylight-dusk-after-sunset".to_owned(),
                format!(
                    "civil_dusk ({dusk}) < sunset ({set}) at lat={lat_deg} lon={lon_deg} ts={unix_secs}: {dl:?}"
                ),
            ));
        }
        Ok(())
    }
}

fn polar_day_length(dl: &DaylightTimes, seconds: u32) -> bool {
    dl.sunrise_unix.is_none() && dl.sunset_unix.is_none() && dl.daylight_secs == seconds
}

impl Observation {
    fn check_moon(&self) -> Result<(), (String, String)> {
        let unix_secs = self.unix_secs;
        let lp = lunar_phase(unix_secs);
        let finite = [lp.phase, lp.illumination, lp.age_days]
            .into_iter()
            .all(f64::is_finite);
        let valid = finite
            && (0.0..1.0).contains(&lp.phase)
            && (0.0..=1.0).contains(&lp.illumination)
            && (0.0..29.531).contains(&lp.age_days);
        if !valid {
            return Err((
                "lunar-phase-ranges".to_owned(),
                format!("lunar_phase({unix_secs}) out of range: {lp:?}"),
            ));
        }
        Ok(())
    }
}

pub(super) fn zone_choices(out: &mut Vec<Choice<ConfigThemeTzAction>>) {
    // Timezone checks (winter, summer, DST transition, invalid zone, malformed fmt)
    for (za, zb, ts, fmt) in [
        (
            "America/Chicago",
            "Asia/Tokyo",
            1_736_942_400,
            "%Y-%m-%d %H:%M",
        ),
        ("America/Chicago", "Europe/London", 1_752_580_800, "%Z %z"),
        ("Asia/Kathmandu", "Pacific/Chatham", 1_752_580_800, "%H:%M"),
        ("UTC", "America/New_York", 1_741_507_200, "%Q"),
        ("Not/A_Zone", "UTC", 1_752_580_800, "%"),
    ] {
        out.push(Choice::exact(ConfigThemeTzAction::TzZoneCheck {
            zone_a: za.to_owned(),
            zone_b: zb.to_owned(),
            unix_secs: ts,
            fmt: fmt.to_owned(),
        }));
    }
}

pub(super) fn ephemeris_choices(out: &mut Vec<Choice<ConfigThemeTzAction>>) {
    // Solar/Lunar checks (equator, mid-lat, arctic summer/winter, poles, NaN/Inf!)
    for (ts, lat, lon) in [
        (
            1_742_472_000,
            FloatInput::Finite(0.0),
            FloatInput::Finite(0.0),
        ),
        (
            1_742_472_000,
            FloatInput::Finite(51.5074),
            FloatInput::Finite(-0.1278),
        ),
        (
            1_750_507_200,
            FloatInput::Finite(69.6492),
            FloatInput::Finite(18.9553),
        ),
        (
            1_766_318_400,
            FloatInput::Finite(69.6492),
            FloatInput::Finite(18.9553),
        ),
        (
            1_750_507_200,
            FloatInput::Finite(66.56),
            FloatInput::Finite(0.0),
        ),
        (
            1_742_472_000,
            FloatInput::Finite(90.0),
            FloatInput::Finite(0.0),
        ),
        (
            1_742_472_000,
            FloatInput::Finite(-90.0),
            FloatInput::Finite(180.0),
        ),
        (
            1_750_507_200,
            FloatInput::Finite(65.5),
            FloatInput::Finite(139.6503),
        ),
        (1_750_507_200, FloatInput::Nan, FloatInput::Finite(0.0)),
        (1_750_507_200, FloatInput::Finite(40.0), FloatInput::Nan),
        (1_750_507_200, FloatInput::Finite(40.0), FloatInput::Inf),
    ] {
        out.push(Choice::exact(ConfigThemeTzAction::SolarLunarCheck {
            unix_secs: ts,
            lat_deg: lat,
            lon_deg: lon,
        }));
    }
}
