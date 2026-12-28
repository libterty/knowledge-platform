//! UTC timestamps in the one format fixtures use: `YYYY-MM-DDTHH:MM:SSZ`.
//!
//! A valid value has a fixed width, so comparing the text compares the time. No date library needed.

use std::fmt;

use serde::{Deserialize, Serialize};

const LEN: usize = 20;
const FIRST_YEAR: u32 = 1970;
/// Git rejects dates from 2100 on (`fatal: invalid date format`), and it does so mid-build.
const LAST_YEAR: u32 = 2099;
/// Days from 0000-03-01 to 1970-01-01 on the proleptic Gregorian calendar.
const DAYS_BEFORE_1970: u64 = 719_468;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Timestamp(String);

impl Timestamp {
    /// Accepts only `YYYY-MM-DDTHH:MM:SSZ` with a real calendar date and a year from 1970 to 2099.
    pub fn parse(text: &str) -> Result<Self, String> {
        if valid(text.as_bytes()) {
            Ok(Self(text.to_owned()))
        } else {
            Err("invalid timestamp: expected UTC YYYY-MM-DDTHH:MM:SSZ with a real date".to_owned())
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Seconds since 1970-01-01T00:00:00Z, as git writes them into a commit's author and committer
    /// lines for this date (`<seconds> +0000`).
    pub fn unix_seconds(&self) -> u64 {
        let bytes = self.0.as_bytes();
        // A parsed value is valid, so every field is there; 0 only stands in for the unreachable.
        let field = |from, to| u64::from(number(bytes, from, to).unwrap_or(0));
        let (year, month, day) = (field(0, 4), field(5, 7), field(8, 10));
        let (hour, minute, second) = (field(11, 13), field(14, 16), field(17, 19));
        // Days from 1970-01-01, counting March as the first month so the leap day ends the year.
        let shifted = if month <= 2 { year - 1 } else { year };
        let era_days = shifted / 400 * 146_097 + (shifted % 400) * 365 + (shifted % 400) / 4
            - (shifted % 400) / 100;
        let month_days = (153 * ((month + 9) % 12) + 2) / 5;
        let days = era_days + month_days + day - 1 - DAYS_BEFORE_1970;
        days * 86_400 + hour * 3_600 + minute * 60 + second
    }
}

impl TryFrom<String> for Timestamp {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        Self::parse(&text)
    }
}

impl From<Timestamp> for String {
    fn from(ts: Timestamp) -> String {
        ts.0
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// `bytes[range]` as a number, only when every byte is an ASCII digit.
fn number(bytes: &[u8], from: usize, to: usize) -> Option<u32> {
    bytes.get(from..to)?.iter().try_fold(0u32, |acc, byte| {
        byte.is_ascii_digit()
            .then(|| acc * 10 + u32::from(byte - b'0'))
    })
}

fn separator(bytes: &[u8], at: usize, want: u8) -> bool {
    bytes.get(at) == Some(&want)
}

fn valid(bytes: &[u8]) -> bool {
    if bytes.len() != LEN {
        return false;
    }
    let separators = [
        (4, b'-'),
        (7, b'-'),
        (10, b'T'),
        (13, b':'),
        (16, b':'),
        (19, b'Z'),
    ];
    if !separators
        .iter()
        .all(|&(at, want)| separator(bytes, at, want))
    {
        return false;
    }
    let (Some(year), Some(month), Some(day)) = (
        number(bytes, 0, 4),
        number(bytes, 5, 7),
        number(bytes, 8, 10),
    ) else {
        return false;
    };
    let (Some(hour), Some(minute), Some(second)) = (
        number(bytes, 11, 13),
        number(bytes, 14, 16),
        number(bytes, 17, 19),
    ) else {
        return false;
    };
    (FIRST_YEAR..=LAST_YEAR).contains(&year)
        && (1..=days_in_month(year, month)).contains(&day)
        && hour < 24
        && minute < 60
        && second < 60
}

fn days_in_month(year: u32, month: u32) -> u32 {
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::Timestamp;

    #[test]
    fn parses_utc_second_precision() {
        let ts = Timestamp::parse("2026-01-05T00:00:00Z").expect("valid");
        assert_eq!(ts.as_str(), "2026-01-05T00:00:00Z");
    }

    #[test]
    fn year_range_is_1970_to_2099_because_git_rejects_later_dates() {
        assert!(Timestamp::parse("2099-12-31T23:59:59Z").is_ok());
        assert!(Timestamp::parse("2100-01-01T00:00:00Z").is_err());
        assert!(Timestamp::parse("9999-12-31T23:59:59Z").is_err());
    }

    #[test]
    fn rejects_everything_else() {
        for bad in [
            "2026-01-05T00:00:00+08:00",
            "2026-01-05T00:00Z",
            "2026-01-05T00:00:00",
            "2026-01-05 00:00:00Z",
            "2026-13-01T00:00:00Z",
            "2026-00-10T00:00:00Z",
            "2026-02-30T00:00:00Z",
            "2025-02-29T00:00:00Z",
            "2026-01-05T24:00:00Z",
            "2026-01-05T00:60:00Z",
            "2026-01-05T00:00:60Z",
            "1969-12-31T23:59:59Z",
            "2026-01-05T00:00:00z",
            "2026-01-+5T00:00:00Z",
            "２０２６-01-05T00:00:00Z",
            "",
        ] {
            assert!(Timestamp::parse(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn unix_seconds_match_what_git_records() {
        for (text, want) in [
            ("1970-01-01T00:00:00Z", 0),
            ("1970-03-01T00:00:00Z", 5_097_600),
            ("2000-02-29T12:34:56Z", 951_827_696),
            ("2026-01-02T09:00:00Z", 1_767_344_400),
            ("2028-12-31T23:59:59Z", 1_861_919_999),
            ("2099-12-31T23:59:59Z", 4_102_444_799),
        ] {
            let ts = Timestamp::parse(text).expect("valid");
            assert_eq!(ts.unix_seconds(), want, "{text}");
        }
    }

    #[test]
    fn accepts_leap_day() {
        assert!(Timestamp::parse("2028-02-29T12:00:00Z").is_ok());
    }

    #[test]
    fn orders_by_time() {
        let early = Timestamp::parse("2026-01-03T00:00:00Z").expect("valid");
        let late = Timestamp::parse("2026-01-04T00:00:00Z").expect("valid");
        assert!(early < late);
        assert!(late > early);
        assert_eq!(early, early.clone());
    }

    #[test]
    fn deserializes_only_valid_values() {
        let ok: Timestamp = serde_json::from_str("\"2026-01-05T00:00:00Z\"").expect("valid");
        assert_eq!(ok.as_str(), "2026-01-05T00:00:00Z");
        assert!(serde_json::from_str::<Timestamp>("\"2026-01-05\"").is_err());
        assert!(serde_json::from_str::<Timestamp>("20260105").is_err());
    }
}
