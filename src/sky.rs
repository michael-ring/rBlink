//! Altitudes of a target, the Sun and the Moon over one night at a site, for
//! the "Target availability" graph. Low-precision formulas (Meeus, Astronomical
//! Algorithms; Astronomical Almanac): about 0.01° for the Sun, 0.3° for the
//! Moon, plenty for a graph. Target coordinates are used as given (no
//! precession), site times are estimated from the longitude.

use serde_json::Value;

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
