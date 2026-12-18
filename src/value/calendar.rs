//! Calendar types — dates and instants as declared facts.
//!
//! A `Date` is a day count from 1970-01-01 and a `Timestamp` is microseconds from the same epoch in
//! UTC. Storing an offset-bearing local time would make equality depend on where the process ran, so
//! parsing normalises to UTC and rejects anything ambiguous: seconds are mandatory, `24:00:00` is not
//! a time, and only the exact `YYYY-MM-DD` shape is accepted.
//!
//! The civil-calendar arithmetic is Howard Hinnant's, reproduced here because the runtime may not
//! take a date crate dependency and still claim a single, inspectable representation of time.

use std::fmt;

/// Days since 1970-01-01. Range-limited to what a calendar date can mean in an app.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct Date(pub i32);

impl Date {
    /// Parse `YYYY-MM-DD`. Only this exact shape, because a definition file that accepts
    /// `12/1/2` leaves the runtime guessing which of two dates the author meant.
    pub fn parse_iso(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.len() != 10
            || bytes[4] != b'-'
            || bytes[7] != b'-'
            || !bytes
                .iter()
                .enumerate()
                .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit())
        {
            return None;
        }
        let year: i32 = text[0..4].parse().ok()?;
        let month: u32 = text[5..7].parse().ok()?;
        let day: u32 = text[8..10].parse().ok()?;
        Date::from_ymd(year, month, day)
    }

    pub fn from_ymd(year: i32, month: u32, day: u32) -> Option<Self> {
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) || !(-9999..=9999).contains(&year)
        {
            return None;
        }
        if day > days_in_month(year, month) {
            return None;
        }
        Some(Date(days_from_civil(year, month, day)))
    }

    pub fn to_ymd(self) -> (i32, u32, u32) {
        civil_from_days(self.0)
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (y, m, d) = self.to_ymd();
        write!(f, "{y:04}-{m:02}-{d:02}")
    }
}

/// Microseconds since 1970-01-01T00:00:00Z. Always UTC; a zone is an experience concern.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct Timestamp(pub i64);

impl Timestamp {
    pub const MICROS_PER_SECOND: i64 = 1_000_000;

    /// Parse `YYYY-MM-DDTHH:MM:SS` with optional fractional seconds and a `Z` or `+HH:MM`
    /// offset. Always stored as UTC microseconds, so a journal never records an ambiguity.
    pub fn parse_iso(text: &str) -> Option<Self> {
        let (date_part, time_part) = text.split_once(['T', 't'])?;
        let date = Date::parse_iso(date_part)?;
        let mut rest = time_part;
        let mut offset_secs = 0i64;
        if let Some(index) = rest.find(['Z', 'z', '+', '-']) {
            let zone = &rest[index..];
            rest = &rest[..index];
            if !zone.starts_with('Z') && !zone.starts_with('z') {
                let sign = if zone.starts_with('-') { -1 } else { 1 };
                let body = &zone[1..];
                let (hh, mm) = match body.split_once(':') {
                    Some((h, m)) => (h, Some(m)),
                    None if body.len() == 4 => (&body[0..2], Some(&body[2..4])),
                    None => (body, None),
                };
                let hours: i64 = hh.parse().ok()?;
                let minutes: i64 = match mm {
                    Some(m) => m.parse().ok()?,
                    None => 0,
                };
                if minutes > 59 {
                    return None;
                }
                offset_secs = sign * (hours * 3600 + minutes * 60);
            }
        }
        let mut pieces = rest.split(':');
        let hour: i64 = pieces.next()?.parse().ok()?;
        let minute: i64 = pieces.next()?.parse().ok()?;
        let second_text: i64 = pieces.next()?.split('.').next()?.parse().ok()?;
        if hour > 23 || minute > 59 || second_text > 60 {
            return None;
        }
        let micros = match rest.split_once('.') {
            Some((_, fraction)) => {
                if fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let mut padded = fraction.to_string();
                padded.truncate(6);
                while padded.len() < 6 {
                    padded.push('0');
                }
                padded.parse::<i64>().ok()? % 1_000_000
            }
            None => 0,
        };
        let secs = date.0 as i64 * 86_400 + hour * 3600 + minute * 60 + second_text - offset_secs;
        Some(Timestamp(secs * Self::MICROS_PER_SECOND + micros))
    }

    pub fn from_micros(micros: i64) -> Self {
        Timestamp(micros)
    }

    pub fn micros(self) -> i64 {
        self.0
    }

    pub fn date(self) -> Date {
        Date((self.0.div_euclid(86_400 * Self::MICROS_PER_SECOND)) as i32)
    }
}

impl Date {
    /// Next calendar day. Exists so the experience engine can offer relative ranges
    /// without pulling in a date library.
    pub fn next_day(self) -> Self {
        Date(self.0 + 1)
    }

    pub fn prev_day(self) -> Self {
        Date(self.0 - 1)
    }

    pub fn is_leap_year(self) -> bool {
        is_leap(self.to_ymd().0)
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let secs = self.0.div_euclid(Self::MICROS_PER_SECOND);
        let micros = self.0.rem_euclid(Self::MICROS_PER_SECOND);
        let days = secs.div_euclid(86_400);
        let time = secs.rem_euclid(86_400);
        let (y, m, d) = civil_from_days(days as i32);
        write!(
            f,
            "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{micros:06}Z",
            time / 3600,
            (time % 3600) / 60,
            time % 60
        )
    }
}
fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if is_leap(year) {
                29
            } else {
                28
            }
        }
    }
}

fn is_leap(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// Howard Hinnant's `days_from_civil`: shifts the year so that March starts it, which
/// removes the February special case from the arithmetic.
fn days_from_civil(year: i32, month: u32, day: u32) -> i32 {
    let y = if month <= 2 { year - 1 } else { year } as i64;
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146_097 + doe - 719_468) as i32
}

fn civil_from_days(days: i32) -> (i32, u32, u32) {
    let z = days as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year as i32, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn calendar_arithmetic_matches_known_dates() {
        assert_eq!(Date::parse_iso("2026-12-16"), Date::from_ymd(2026, 12, 16));
        assert_eq!(Date::parse_iso("2026-13-01"), None);
        assert_eq!(Date::parse_iso("26-12-16"), None);
        assert_eq!(Date::from_ymd(1970, 1, 1).unwrap().0, 0);
        assert_eq!(Date::from_ymd(2000, 2, 29).unwrap().to_ymd(), (2000, 2, 29));
        assert_eq!(Date::from_ymd(1900, 2, 29), None);
        assert_eq!(Date::from_ymd(2026, 12, 16).unwrap().0, 20_803);
        let ts = Timestamp::from_micros(1_700_000_000_000_000);
        assert_eq!(ts.to_string(), "2023-11-14T22:13:20.000000Z");
        assert_eq!(
            Date::from_ymd(2026, 12, 16),
            Some(Date::from_ymd(2026, 12, 15).unwrap().next_day())
        );
    }

    #[test]
    fn timestamps_normalise_to_utc() {
        let naive = Timestamp::parse_iso("2026-12-16T00:00:00").unwrap();
        let zulu = Timestamp::parse_iso("2026-12-16T00:00:00Z").unwrap();
        assert_eq!(naive, zulu);
        // +05:30 is three and a half hours behind UTC, so the instant moves forward.
        let ist = Timestamp::parse_iso("2026-12-16T05:30:00+05:30").unwrap();
        assert_eq!(ist, zulu);
        assert_eq!(
            Timestamp::parse_iso("2026-12-16T00:00:00.5")
                .unwrap()
                .micros(),
            zulu.micros() + 500_000
        );
        assert_eq!(Timestamp::parse_iso("2026-12-16T24:00:00"), None);
        assert_eq!(Timestamp::parse_iso("2026-12-16 00:00:00"), None);
        // Seconds are mandatory: a minute-precision instant invites a comparison that lies.
        assert_eq!(Timestamp::parse_iso("2026-12-16T00:00"), None);
    }
}
