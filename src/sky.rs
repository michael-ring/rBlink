//! Altitudes of a target, the Sun and the Moon over one night at a site, for
//! the "Target availability" graph, and the altitude and azimuth of a frame's
//! target at its exposure time (the Alt and Az columns). Low-precision formulas
//! (Meeus, Astronomical Algorithms; Astronomical Almanac): about 0.01° for the
//! Sun, 0.3° for the Moon, plenty for a graph. Target coordinates are used as
//! given (no precession, no refraction), site times are estimated from the
//! longitude.

use serde_json::{Map, Value};

/// Seconds between two samples of a night.
pub const STEP_SECONDS: i64 = 600;
/// A night runs from noon to noon (site time).
const NIGHT_SECONDS: i64 = 24 * 3600;

/// Where the Sun is, which decides the background of the graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Light {
    Day,
    /// Sun between -0.833° (sunset) and -6°.
    Civil,
    /// Sun between -6° and -12°.
    Nautical,
    /// Sun between -12° and -18°.
    Astronomical,
    Night,
}

impl Light {
    pub fn of_sun_altitude(altitude: f64) -> Self {
        match altitude {
            a if a > -0.833 => Self::Day,
            a if a > -6.0 => Self::Civil,
            a if a > -12.0 => Self::Nautical,
            a if a > -18.0 => Self::Astronomical,
            _ => Self::Night,
        }
    }
}

/// Equatorial position of the target and geographic position of the site, in
/// degrees (RA 0–360, longitude east positive).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub ra: f64,
    pub dec: f64,
    pub latitude: f64,
    pub longitude: f64,
}

/// Altitudes over one night, sampled every [`STEP_SECONDS`].
#[derive(Clone, Debug, PartialEq)]
pub struct Night {
    /// Unix time of the first sample (noon, site time).
    pub start: i64,
    /// Estimated offset of site time from UTC, in whole hours.
    pub utc_offset_hours: i32,
    pub target: Vec<f64>,
    pub sun: Vec<f64>,
    pub moon: Vec<f64>,
}

impl Night {
    pub fn end(&self) -> i64 {
        self.start + NIGHT_SECONDS
    }

    /// Hour of day (0–23) of `unix` in estimated site time.
    pub fn site_hour(&self, unix: i64) -> i64 {
        (unix + i64::from(self.utc_offset_hours) * 3600).rem_euclid(86400) / 3600
    }
}

/// The site's time zone estimated from its longitude: one hour per 15°,
/// rounded (nautical time zones). Legal time zones and daylight saving time
/// can differ by an hour or more.
pub fn estimated_utc_offset(longitude: f64) -> i32 {
    (longitude / 15.0).round().clamp(-12.0, 14.0) as i32
}

/// Tonight at the site, for the current time `now` (Unix seconds): from the
/// noon before to the noon after the coming (or current) night, site time.
pub fn tonight(place: Place, now: i64) -> Night {
    let offset = estimated_utc_offset(place.longitude);
    let local = now + i64::from(offset) * 3600;
    // Before local noon the night that started yesterday is still "tonight".
    let noon = (local - 12 * 3600).div_euclid(86400) * 86400 + 12 * 3600;
    let start = noon - i64::from(offset) * 3600;
    let samples = (NIGHT_SECONDS / STEP_SECONDS + 1) as usize;
    let mut night = Night {
        start,
        utc_offset_hours: offset,
        target: Vec::with_capacity(samples),
        sun: Vec::with_capacity(samples),
        moon: Vec::with_capacity(samples),
    };
    for sample in 0..samples {
        let jd = julian_day(start + sample as i64 * STEP_SECONDS);
        let lst = local_sidereal_time(jd, place.longitude);
        let altitude = |ra, dec| altitude(lst - ra, dec, place.latitude);
        night.target.push(altitude(place.ra, place.dec));
        let (ra, dec) = sun_position(jd);
        night.sun.push(altitude(ra, dec));
        let (ra, dec, parallax) = moon_position(jd);
        let geocentric = altitude(ra, dec);
        // Topocentric correction: the Moon is seen lower than from Earth's centre.
        night
            .moon
            .push(geocentric - parallax * geocentric.to_radians().cos());
    }
    night
}

/// The target and the site of a frame: `ObjectRA`/`ObjectDEC` (else
/// `SolvedRA`/`SolvedDEC`), `SiteLat` and `SiteLong`, as sexagesimal text or
/// decimal values; `None` when one is missing or out of range.
pub fn place_of(metadata: &Map<String, Value>) -> Option<Place> {
    let angle = |keys: &[&str], hours| {
        keys.iter().find_map(|key| {
            metadata
                .get(*key)
                .and_then(|value| parse_angle(value, hours))
        })
    };
    let place = Place {
        ra: angle(&["ObjectRA", "SolvedRA"], true)?,
        dec: angle(&["ObjectDEC", "SolvedDEC"], false)?,
        latitude: angle(&["SiteLat"], false)?,
        longitude: angle(&["SiteLong"], false)?,
    };
    ((-90.0..=90.0).contains(&place.dec) && (-90.0..=90.0).contains(&place.latitude))
        .then_some(place)
}

/// Altitude and azimuth in degrees of the target of a frame in the middle of
/// its exposure: altitude above the horizon (negative below), azimuth from
/// north through east, 0 to 360. `ExposureStart` is the site's local clock
/// time, so it is converted with the offset estimated from the longitude
/// ([`estimated_utc_offset`]), which ignores legal time zones and daylight
/// saving time. `None` when the target, the site or the time is missing.
pub fn altaz_of(metadata: &Map<String, Value>) -> Option<(f64, f64)> {
    let place = place_of(metadata)?;
    let local = parse_local_time(metadata.get("ExposureStart")?.as_str()?)?;
    let duration = metadata
        .get("Duration")
        .and_then(|value| {
            value
                .as_f64()
                .or_else(|| value.as_str()?.trim().parse().ok())
        })
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .unwrap_or(0.0);
    let offset = f64::from(estimated_utc_offset(place.longitude)) * 3600.0;
    Some(altaz(place, local as f64 - offset + duration / 2.0))
}

/// Altitude and azimuth in degrees (azimuth from north through east) of a
/// target seen from a site at a Unix time (seconds, UTC).
pub fn altaz(place: Place, unix: f64) -> (f64, f64) {
    let jd = unix / 86400.0 + 2_440_587.5;
    let hour_angle = local_sidereal_time(jd, place.longitude) - place.ra;
    let altitude = altitude(hour_angle, place.dec, place.latitude);
    let (ha, dec, lat) = (
        hour_angle.to_radians(),
        place.dec.to_radians(),
        place.latitude.to_radians(),
    );
    // Measured from the south towards the west; +180° makes it north-east based.
    let from_south = ha
        .sin()
        .atan2(ha.cos() * lat.sin() - dec.tan() * lat.cos())
        .to_degrees();
    (altitude, (from_south + 180.0).rem_euclid(360.0))
}

/// Seconds since 1970 of a local clock time written `YYYY-MM-DD hh:mm[:ss[.f]]`
/// (also with a `T`), read as if it were UTC; `None` for anything else.
pub fn parse_local_time(text: &str) -> Option<i64> {
    let text = text.trim();
    let (date, time) = text.split_once([' ', 'T'])?;
    let mut parts = date.split('-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut parts = time.trim_end_matches('Z').split(':');
    let hour: i64 = parts.next()?.parse().ok()?;
    let minute: i64 = parts.next()?.parse().ok()?;
    let second: i64 = match parts.next() {
        None => 0,
        Some(seconds) => seconds.split('.').next()?.parse().ok()?,
    };
    if parts.next().is_some()
        || !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        || !(0..61).contains(&second)
    {
        return None;
    }
    // Days since 1970-01-01 (Howard Hinnant's civil-from-days algorithm).
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(days * 86400 + hour * 3600 + minute * 60 + second)
}

/// Parses an angle from the metadata: sexagesimal text such as `"05 34 18"`,
/// `"+09:55:42"` or `"-99 22 56"`, a decimal string or a JSON number. With
/// `hours` the value is in hours and is converted to degrees.
pub fn parse_angle(value: &Value, hours: bool) -> Option<f64> {
    let degrees = match value {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => parse_sexagesimal(text)?,
        _ => return None,
    };
    let degrees = if hours { degrees * 15.0 } else { degrees };
    degrees.is_finite().then_some(degrees)
}

fn parse_sexagesimal(text: &str) -> Option<f64> {
    let text = text.trim();
    let negative = text.starts_with('-');
    let parts: Vec<f64> = text
        .trim_start_matches(['+', '-'])
        .split([' ', ':'])
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<f64>().ok().filter(|v| *v >= 0.0))
        .collect::<Option<_>>()?;
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let value = parts
        .iter()
        .zip([1.0, 60.0, 3600.0])
        .map(|(part, divisor)| part / divisor)
        .sum::<f64>();
    Some(if negative { -value } else { value })
}

pub fn julian_day(unix: i64) -> f64 {
    unix as f64 / 86400.0 + 2_440_587.5
}

/// Local mean sidereal time in degrees.
fn local_sidereal_time(jd: f64, longitude: f64) -> f64 {
    let d = jd - 2_451_545.0;
    let t = d / 36525.0;
    let gmst =
        280.460_618_37 + 360.985_647_366_29 * d + 0.000_387_933 * t * t - t * t * t / 38_710_000.0;
    (gmst + longitude).rem_euclid(360.0)
}

/// Altitude in degrees for an hour angle, declination and latitude in degrees.
fn altitude(hour_angle: f64, dec: f64, latitude: f64) -> f64 {
    let (ha, dec, lat) = (
        hour_angle.to_radians(),
        dec.to_radians(),
        latitude.to_radians(),
    );
    (dec.sin() * lat.sin() + dec.cos() * lat.cos() * ha.cos())
        .clamp(-1.0, 1.0)
        .asin()
        .to_degrees()
}

/// Ecliptic longitude/latitude (degrees) to RA/Dec (degrees).
fn equatorial(longitude: f64, latitude: f64, obliquity: f64) -> (f64, f64) {
    let (l, b, e) = (
        longitude.to_radians(),
        latitude.to_radians(),
        obliquity.to_radians(),
    );
    let ra = (l.sin() * e.cos() - b.tan() * e.sin()).atan2(l.cos());
    let dec = (b.sin() * e.cos() + b.cos() * e.sin() * l.sin()).asin();
    (ra.to_degrees().rem_euclid(360.0), dec.to_degrees())
}

/// Apparent RA/Dec of the Sun in degrees (Astronomical Almanac, low precision).
fn sun_position(jd: f64) -> (f64, f64) {
    let n = jd - 2_451_545.0;
    let mean_longitude = 280.460 + 0.985_647_4 * n;
    let anomaly = (357.528 + 0.985_600_3 * n).to_radians();
    let longitude = mean_longitude + 1.915 * anomaly.sin() + 0.020 * (2.0 * anomaly).sin();
    equatorial(longitude, 0.0, 23.439 - 0.000_000_4 * n)
}

/// Geocentric RA/Dec of the Moon and its horizontal parallax, in degrees
/// (Astronomical Almanac, low precision).
fn moon_position(jd: f64) -> (f64, f64, f64) {
    let t = (jd - 2_451_545.0) / 36525.0;
    let sin = |a: f64, b: f64| (a + b * t).to_radians().sin();
    let cos = |a: f64, b: f64| (a + b * t).to_radians().cos();
    let longitude = 218.32 + 481_267.881 * t + 6.29 * sin(135.0, 477_198.87)
        - 1.27 * sin(259.3, -413_335.36)
        + 0.66 * sin(235.7, 890_534.22)
        + 0.21 * sin(269.9, 954_397.74)
        - 0.19 * sin(357.5, 35_999.05)
        - 0.11 * sin(186.5, 966_404.03);
    let latitude = 5.13 * sin(93.3, 483_202.02) + 0.28 * sin(228.2, 960_400.89)
        - 0.28 * sin(318.3, 6_003.15)
        - 0.17 * sin(217.6, -407_332.21);
    let parallax = 0.9508
        + 0.0518 * cos(135.0, 477_198.87)
        + 0.0095 * cos(259.3, -413_335.36)
        + 0.0078 * cos(235.7, 890_534.22)
        + 0.0028 * cos(269.9, 954_397.74);
    let obliquity = 23.439_291 - 0.013_004_2 * t;
    let (ra, dec) = equatorial(longitude, latitude, obliquity);
    (ra, dec, parallax)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Julian day of a calendar date at 0h (Meeus 7.1; Gregorian).
    fn jd(year: i32, month: i32, day: f64) -> f64 {
        let (y, m) = if month <= 2 {
            (year - 1, month + 12)
        } else {
            (year, month)
        };
        let a = (f64::from(y) / 100.0).floor();
        let b = 2.0 - a + (a / 4.0).floor();
        (365.25 * (f64::from(y) + 4716.0)).floor() + (30.6001 * f64::from(m + 1)).floor() + day + b
            - 1524.5
    }

    fn close(actual: f64, expected: f64, tolerance: f64) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "{actual} vs {expected}"
        );
    }

    #[test]
    fn angles_are_parsed_from_metadata() {
        close(parse_angle(&json!("05 34 18"), true).unwrap(), 83.575, 1e-9);
        close(
            parse_angle(&json!("+09 55 42"), false).unwrap(),
            9.928_333,
            1e-6,
        );
        close(
            parse_angle(&json!("-99 22 56"), false).unwrap(),
            -99.382_222,
            1e-6,
        );
        close(parse_angle(&json!("-00:30:00"), false).unwrap(), -0.5, 1e-9);
        close(parse_angle(&json!(31.5), false).unwrap(), 31.5, 1e-9);
        close(parse_angle(&json!("12.25"), true).unwrap(), 183.75, 1e-9);
        for bad in [
            json!(null),
            json!(""),
            json!("abc"),
            json!("1 2 3 4"),
            json!("1 -2"),
        ] {
            assert_eq!(parse_angle(&bad, false), None, "{bad}");
        }
    }

    #[test]
    fn local_clock_times_are_parsed() {
        assert_eq!(parse_local_time("1970-01-01 00:00:00"), Some(0));
        assert_eq!(parse_local_time("2026-11-30 02:51:18"), Some(1_796_007_078));
        // Without seconds (older previews), with a T, with decimals.
        assert_eq!(parse_local_time("2026-11-30 02:51"), Some(1_796_007_060));
        assert_eq!(
            parse_local_time("2026-11-30T02:51:18.9"),
            Some(1_796_007_078)
        );
        // Leap day and a date before 1970.
        assert_eq!(parse_local_time("2024-02-29 12:00:00"), Some(1_709_208_000));
        assert_eq!(parse_local_time("1969-12-31 23:59:59"), Some(-1));
        for bad in [
            "",
            "2026-11-30",
            "30.11.2026 02:51",
            "2026-13-01 00:00",
            "2026-11-30 25:00",
            "x y",
        ] {
            assert_eq!(parse_local_time(bad), None, "{bad}");
        }
    }

    #[test]
    fn altitude_and_azimuth_match_geometry() {
        let unix = 1_796_007_078.0;
        let lst = local_sidereal_time(unix / 86400.0 + 2_440_587.5, -99.382);
        let at = |hour_angle: f64, dec: f64, latitude: f64| {
            altaz(
                Place {
                    ra: lst - hour_angle,
                    dec,
                    latitude,
                    longitude: -99.382,
                },
                unix,
            )
        };
        // On the meridian south of the zenith: altitude 90 - (latitude - dec), due south.
        let (altitude, azimuth) = at(0.0, 9.928, 31.547);
        close(altitude, 90.0 - (31.547 - 9.928), 1e-6);
        close(azimuth, 180.0, 1e-6);
        // North of the zenith it is due north.
        let (altitude, azimuth) = at(0.0, 60.0, 31.547);
        close(altitude, 90.0 - (60.0 - 31.547), 1e-6);
        assert!(azimuth < 1e-6 || azimuth > 360.0 - 1e-6, "{azimuth}");
        // On the celestial equator, six hours before and after the meridian: on
        // the horizon in the east and in the west.
        let (altitude, azimuth) = at(-90.0, 0.0, 45.0);
        close(altitude, 0.0, 1e-6);
        close(azimuth, 90.0, 1e-6);
        let (altitude, azimuth) = at(90.0, 0.0, 45.0);
        close(altitude, 0.0, 1e-6);
        close(azimuth, 270.0, 1e-6);
        // The celestial pole stands at the latitude, in the north.
        let (altitude, azimuth) = at(37.0, 90.0, 52.0);
        close(altitude, 52.0, 1e-6);
        assert!(azimuth < 1e-3 || azimuth > 360.0 - 1e-3, "{azimuth}");
    }

    #[test]
    fn frame_metadata_gives_the_horizon_position_in_the_middle_of_the_exposure() {
        let metadata = |extra: Value| {
            let mut map = json!({
                "ObjectRA": "05 34 18", "ObjectDEC": "+09 55 42",
                "SiteLat": "31 33 00", "SiteLong": "-99 22 56",
                "ExposureStart": "2026-11-30 02:51:18", "Duration": 600
            })
            .as_object()
            .unwrap()
            .clone();
            map.extend(extra.as_object().unwrap().clone());
            map
        };
        let (altitude, azimuth) = altaz_of(&metadata(json!({}))).unwrap();
        assert!((-90.0..=90.0).contains(&altitude) && (0.0..360.0).contains(&azimuth));
        // 02:51:18 at UTC-7 is 09:51:18 UTC; the middle of 600 s is 09:56:18 UTC.
        let place = place_of(&metadata(json!({}))).unwrap();
        let expected = altaz(place, 1_796_007_078.0 + 7.0 * 3600.0 + 300.0);
        close(altitude, expected.0, 1e-9);
        close(azimuth, expected.1, 1e-9);
        // Without a duration the start counts; solved coordinates work as well.
        let no_duration = altaz_of(&metadata(json!({"Duration": null}))).unwrap();
        assert!(no_duration != (altitude, azimuth));
        let solved = metadata(json!({"ObjectRA": null, "ObjectDEC": null,
            "SolvedRA": "05 34 18", "SolvedDEC": "09 55 42"}));
        assert_eq!(altaz_of(&solved), Some((altitude, azimuth)));
        // A missing target, site or time leaves the values empty.
        for key in ["ObjectRA", "SiteLat", "SiteLong", "ExposureStart"] {
            let mut map = metadata(json!({}));
            map.remove(key);
            assert_eq!(altaz_of(&map), None, "{key}");
        }
        assert_eq!(altaz_of(&metadata(json!({"SiteLat": "95 00 00"}))), None);
        assert_eq!(
            altaz_of(&metadata(json!({"ExposureStart": "yesterday"}))),
            None
        );
    }

    #[test]
    fn sun_and_moon_match_reference_positions() {
        // Meeus example 25.a: 1992 October 13, 0h TD.
        let (ra, dec) = sun_position(jd(1992, 10, 13.0));
        close(ra, 198.380_83, 0.05);
        close(dec, -7.785_07, 0.05);
        // Meeus example 47.a: 1992 April 12, 0h TD.
        let (ra, dec, parallax) = moon_position(jd(1992, 4, 12.0));
        close(ra, 134.688_470, 0.5);
        close(dec, 13.768_368, 0.5);
        close(parallax, 0.991_990, 0.01);
        assert_eq!(julian_day(0), 2_440_587.5);
        // Meeus example 12.a: GMST at 1987 April 10, 0h UT is 13h10m46.3668s.
        close(
            local_sidereal_time(jd(1987, 4, 10.0), 0.0),
            197.693_195,
            1e-3,
        );
    }

    #[test]
    fn target_altitude_peaks_at_its_meridian_altitude() {
        let place = Place {
            ra: 83.575,
            dec: 9.928,
            latitude: 31.547,
            longitude: -99.382,
        };
        // 2026-11-30 18:00 UTC is 11:00 at the site (UTC-7): the night that began
        // at the previous noon is still "tonight".
        let night = tonight(place, 1_796_061_600);
        assert_eq!(night.utc_offset_hours, -7);
        assert_eq!(night.target.len(), 145);
        assert_eq!(night.end() - night.start, 86400);
        assert_eq!(night.site_hour(night.start), 12);
        assert_eq!(night.start, 1_795_978_800); // 2026-11-29 19:00 UTC
        let peak = night.target.iter().cloned().fold(f64::MIN, f64::max);
        close(peak, 90.0 - (31.547 - 9.928), 0.3);
        // It is dark around midnight and light at both noons.
        assert_eq!(Light::of_sun_altitude(night.sun[72]), Light::Night);
        assert_eq!(Light::of_sun_altitude(night.sun[0]), Light::Day);
        assert_eq!(Light::of_sun_altitude(night.sun[144]), Light::Day);
        assert!(night.moon.iter().all(|a| (-90.0..=90.0).contains(a)));
    }

    #[test]
    fn tonight_starts_at_the_preceding_noon_and_offsets_are_estimated() {
        assert_eq!(estimated_utc_offset(-99.38), -7);
        assert_eq!(estimated_utc_offset(7.0), 0);
        assert_eq!(estimated_utc_offset(8.0), 1);
        assert_eq!(estimated_utc_offset(149.0), 10);
        let place = Place {
            ra: 0.0,
            dec: 0.0,
            latitude: 0.0,
            longitude: 0.0,
        };
        // 03:00 UTC is still the night that began at the previous noon.
        let early = tonight(place, 1_796_007_600); // 2026-11-30 03:00 UTC
        assert_eq!(early.start, 1_795_953_600); // 2026-11-29 12:00 UTC
                                                // 13:00 UTC starts a new night at today's noon.
        let afternoon = tonight(place, 1_796_043_600); // 2026-11-30 13:00 UTC
        assert_eq!(afternoon.start, 1_796_040_000); // 2026-11-30 12:00 UTC
        assert_eq!(Light::of_sun_altitude(-0.5), Light::Day);
        assert_eq!(Light::of_sun_altitude(-5.0), Light::Civil);
        assert_eq!(Light::of_sun_altitude(-11.0), Light::Nautical);
        assert_eq!(Light::of_sun_altitude(-17.0), Light::Astronomical);
        assert_eq!(Light::of_sun_altitude(-30.0), Light::Night);
    }
}
