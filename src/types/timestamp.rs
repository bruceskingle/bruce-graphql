//! A Timestamp scalar for records: an instant in UTC, to the nanosecond, over the whole range bruce-id.md gives one.

use std::fmt;
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The first second of the year 0000, the earliest instant the RFC 3339 form can write.
const RFC3339_FIRST: i64 = -62_167_219_200;

/// The last second of the year 9999, the latest instant the RFC 3339 form can write.
const RFC3339_LAST: i64 = 253_402_300_799;

/// The length of the RFC 3339 form, `YYYY-MM-DDTHH:MM:SS.nnnnnnnnnZ`.
const RFC3339_LENGTH: usize = 30;

/// An instant, as bruce-id.md Section 5.1 defines a timestamp: signed seconds since 1970-01-01T00:00:00Z, Unix time
/// with no leap seconds, and nanoseconds from 0 to 999,999,999 counted forward from those seconds.
///
/// It is written as RFC 3339 in UTC with nine digits of fraction, e.g. `2026-12-03T13:18:05.123456789Z`, which is
/// fixed-width and so sorts as text, for every instant in the years 0000 to 9999. An instant outside them is written as
/// its exact decimal number of seconds, e.g. `-62167219200.500000000`, with nine digits of fraction. Either form is
/// read: a string of the RFC 3339 form's length ending in `Z` is read as RFC 3339, any other as a decimal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp {
    seconds: i64,
    nanoseconds: u32,
}

/// Why a string is not a Timestamp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimestampError(String);

impl fmt::Display for TimestampError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not a timestamp: RFC 3339 in UTC with nine fraction digits, or decimal seconds",
            self.0
        )
    }
}

impl std::error::Error for TimestampError {}

/// The days since 1970-01-01 of a date in the proleptic Gregorian calendar, by Howard Hinnant's algorithm.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The date of a number of days since 1970-01-01, the inverse of `days_from_civil`.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    (year_of_era + era * 400 + if month <= 2 { 1 } else { 0 }, month, day)
}

/// The number of days in a month of a year.
fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

/// Reads a run of ASCII digits as a number, or `None` if any byte is not a digit or the number exceeds `u64`.
fn digits(text: &[u8]) -> Option<u64> {
    let mut value = 0u64;
    for &c in text {
        if !c.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add((c - b'0') as u64)?;
    }
    Some(value)
}

/// Reads a short run of ASCII digits, a field of a date or time, as a signed number for date arithmetic.
fn small_digits(text: &[u8]) -> Option<i64> {
    digits(text).map(|value| value as i64)
}

impl Timestamp {
    /// The Unix epoch, 1970-01-01T00:00:00Z.
    pub const EPOCH: Timestamp = Timestamp {
        seconds: 0,
        nanoseconds: 0,
    };

    /// Makes a Timestamp, or `None` if the nanoseconds are 1,000,000,000 or more.
    pub const fn new(seconds: i64, nanoseconds: u32) -> Option<Timestamp> {
        if nanoseconds >= 1_000_000_000 {
            None
        } else {
            Some(Timestamp { seconds, nanoseconds })
        }
    }

    /// The current time, from the system clock.
    pub fn now() -> Timestamp {
        Timestamp::from(SystemTime::now())
    }

    /// The seconds since 1970-01-01T00:00:00Z, which are negative before it.
    pub const fn seconds(&self) -> i64 {
        self.seconds
    }

    /// The nanoseconds, counted forward from the seconds.
    pub const fn nanoseconds(&self) -> u32 {
        self.nanoseconds
    }

    /// Reads the RFC 3339 form, exactly as this type writes it.
    fn parse_rfc3339(text: &str) -> Option<Timestamp> {
        let b = text.as_bytes();
        if b.len() != RFC3339_LENGTH
            || b[4] != b'-'
            || b[7] != b'-'
            || b[10] != b'T'
            || b[13] != b':'
            || b[16] != b':'
            || b[19] != b'.'
            || b[29] != b'Z'
        {
            return None;
        }
        let year = small_digits(&b[0..4])?;
        let month = small_digits(&b[5..7])?;
        let day = small_digits(&b[8..10])?;
        let hour = small_digits(&b[11..13])?;
        let minute = small_digits(&b[14..16])?;
        let second = small_digits(&b[17..19])?;
        let nanoseconds = small_digits(&b[20..29])?;
        if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
            return None;
        }
        // Unix time has no leap seconds, so a 60th second is refused.
        if hour > 23 || minute > 59 || second > 59 {
            return None;
        }
        let seconds = days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second;
        Timestamp::new(seconds, nanoseconds as u32)
    }

    /// Reads the decimal form: an optional `-`, whole seconds with no leading zeros, `.` and nine digits.
    fn parse_decimal(text: &str) -> Option<Timestamp> {
        let (negative, unsigned) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let (whole, fraction) = unsigned.split_once('.')?;
        if whole.is_empty() || (whole.len() > 1 && whole.starts_with('0')) || fraction.len() != 9 {
            return None;
        }
        let whole = digits(whole.as_bytes())?;
        let fraction = digits(fraction.as_bytes())? as u32;
        if !negative {
            return Timestamp::new(i64::try_from(whole).ok()?, fraction);
        }
        if whole == 0 && fraction == 0 {
            // Negative zero would be a second spelling of the epoch.
            return None;
        }
        // The text is the value -(whole + fraction), whose nanoseconds count forward from the second before it.
        let seconds = 0i64.checked_sub_unsigned(whole)?;
        if fraction == 0 {
            Timestamp::new(seconds, 0)
        } else {
            Timestamp::new(seconds.checked_sub(1)?, 1_000_000_000 - fraction)
        }
    }
}

impl fmt::Display for Timestamp {
    /// Writes the RFC 3339 form within the years 0000 to 9999, and the decimal form outside them.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if (RFC3339_FIRST..=RFC3339_LAST).contains(&self.seconds) {
            let days = self.seconds.div_euclid(86_400);
            let second_of_day = self.seconds.rem_euclid(86_400);
            let (year, month, day) = civil_from_days(days);
            write!(
                f,
                "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:09}Z",
                second_of_day / 3600,
                second_of_day / 60 % 60,
                second_of_day % 60,
                self.nanoseconds
            )
        } else if self.seconds >= 0 {
            write!(f, "{}.{:09}", self.seconds, self.nanoseconds)
        } else if self.nanoseconds == 0 {
            write!(f, "-{}.000000000", self.seconds.unsigned_abs())
        } else {
            // The value is seconds + nanoseconds, so its magnitude is (|seconds| - 1) + (1 - nanoseconds).
            write!(
                f,
                "-{}.{:09}",
                self.seconds.unsigned_abs() - 1,
                1_000_000_000 - self.nanoseconds
            )
        }
    }
}

impl FromStr for Timestamp {
    type Err = TimestampError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let parsed = if text.len() == RFC3339_LENGTH && text.ends_with('Z') {
            Timestamp::parse_rfc3339(text)
        } else {
            Timestamp::parse_decimal(text)
        };
        parsed.ok_or_else(|| TimestampError(text.to_string()))
    }
}

impl From<SystemTime> for Timestamp {
    fn from(time: SystemTime) -> Timestamp {
        match time.duration_since(UNIX_EPOCH) {
            Ok(after) => Timestamp {
                seconds: after.as_secs() as i64,
                nanoseconds: after.subsec_nanos(),
            },
            Err(error) => {
                let before = error.duration();
                if before.subsec_nanos() == 0 {
                    Timestamp {
                        seconds: -(before.as_secs() as i64),
                        nanoseconds: 0,
                    }
                } else {
                    Timestamp {
                        seconds: -(before.as_secs() as i64) - 1,
                        nanoseconds: 1_000_000_000 - before.subsec_nanos(),
                    }
                }
            }
        }
    }
}

impl TryFrom<Timestamp> for SystemTime {
    type Error = TimestampError;

    /// Converts to the system's time, which may not reach as far from 1970 as a Timestamp does.
    fn try_from(timestamp: Timestamp) -> Result<SystemTime, TimestampError> {
        let out_of_range = || TimestampError(timestamp.to_string());
        let nanoseconds = Duration::from_nanos(timestamp.nanoseconds as u64);
        let time = if timestamp.seconds >= 0 {
            UNIX_EPOCH.checked_add(Duration::from_secs(timestamp.seconds as u64))
        } else {
            UNIX_EPOCH.checked_sub(Duration::from_secs(timestamp.seconds.unsigned_abs()))
        };
        time.and_then(|time| time.checked_add(nanoseconds))
            .ok_or_else(out_of_range)
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TimestampVisitor;

        impl Visitor<'_> for TimestampVisitor {
            type Value = Timestamp;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a timestamp string")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Timestamp, E> {
                text.parse().map_err(E::custom)
            }
        }

        deserializer.deserialize_str(TimestampVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64, nanoseconds: u32) -> Timestamp {
        Timestamp::new(seconds, nanoseconds).unwrap()
    }

    #[test]
    fn instants_in_the_years_0000_to_9999_are_written_as_rfc3339() {
        for (timestamp, text) in [
            (at(1796303885, 123456789), "2026-12-03T13:18:05.123456789Z"),
            (Timestamp::EPOCH, "1970-01-01T00:00:00.000000000Z"),
            (at(-1, 500000000), "1969-12-31T23:59:59.500000000Z"),
            (at(-62135596800, 0), "0001-01-01T00:00:00.000000000Z"),
            (at(RFC3339_FIRST, 0), "0000-01-01T00:00:00.000000000Z"),
            (at(RFC3339_LAST, 999999999), "9999-12-31T23:59:59.999999999Z"),
            (at(951782400, 0), "2000-02-29T00:00:00.000000000Z"),
        ] {
            assert_eq!(timestamp.to_string(), text);
            assert_eq!(text.parse::<Timestamp>(), Ok(timestamp), "{text}");
        }
    }

    #[test]
    fn instants_outside_them_are_written_as_exact_decimals() {
        for (timestamp, text) in [
            (at(RFC3339_LAST + 1, 0), "253402300800.000000000"),
            (at(RFC3339_FIRST - 1, 500000000), "-62167219200.500000000"),
            (at(RFC3339_FIRST - 1, 0), "-62167219201.000000000"),
            (at(i64::MAX, 999999999), "9223372036854775807.999999999"),
            (at(i64::MIN, 0), "-9223372036854775808.000000000"),
            (at(i64::MIN, 1), "-9223372036854775807.999999999"),
        ] {
            assert_eq!(timestamp.to_string(), text);
            assert_eq!(text.parse::<Timestamp>(), Ok(timestamp), "{text}");
        }
    }

    #[test]
    fn the_decimal_form_is_read_inside_the_rfc3339_range_too() {
        assert_eq!(
            "1796303885.123456789".parse::<Timestamp>(),
            Ok(at(1796303885, 123456789))
        );
        assert_eq!("-0.500000000".parse::<Timestamp>(), Ok(at(-1, 500000000)));
    }

    #[test]
    fn malformed_timestamps_are_refused() {
        for text in [
            "2026-12-03T13:18:05Z",
            "2026-12-03T13:18:05.123Z",
            "2026-12-03T13:18:05.123456789+00:00",
            "2026-02-29T00:00:00.000000000Z",
            "2026-12-03T13:18:60.000000000Z",
            "2026-13-03T13:18:05.123456789Z",
            "2026-12-03 13:18:05.123456789Z",
            "1796303885",
            "1796303885.5",
            "01796303885.000000000",
            "-0.000000000",
            "+1.000000000",
            "9223372036854775808.000000000",
            "-9223372036854775809.000000000",
            "",
        ] {
            assert!(text.parse::<Timestamp>().is_err(), "{text:?}");
        }
    }

    #[test]
    fn system_times_convert_both_ways() {
        let before = UNIX_EPOCH - Duration::from_millis(1500);
        let timestamp = Timestamp::from(before);
        assert_eq!(timestamp, at(-2, 500000000));
        assert_eq!(SystemTime::try_from(timestamp), Ok(before));
    }

    #[test]
    fn json_holds_a_string() {
        let timestamp = at(1796303885, 123456789);
        let json = serde_json::to_string(&timestamp).unwrap();
        assert_eq!(json, "\"2026-12-03T13:18:05.123456789Z\"");
        assert_eq!(serde_json::from_str::<Timestamp>(&json).unwrap(), timestamp);
        assert!(serde_json::from_str::<Timestamp>("1796303885").is_err());
    }
}
