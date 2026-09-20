//! Minimal date arithmetic for the doctor checks.
//!
//! The checks only ever need "how many days ago was this?", so instead of
//! pulling in a date crate we parse the fixed-width timestamps pacman writes
//! (`[YYYY-MM-DDTHH:MM:SS+ZZZZ]`) and convert them to Unix epoch seconds with
//! a civil-date → days algorithm. Everything here is pure and unit-tested.

use std::time::{SystemTime, UNIX_EPOCH};

/// Seconds in a day.
pub const DAY: i64 = 86_400;

/// Current time as Unix epoch seconds.
///
/// Fails only if the clock is set before 1970, which we report rather than
/// panic on.
pub fn now_epoch() -> Result<i64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .map_err(|e| format!("system clock before epoch: {e}"))
}

/// Days from 1970-01-01 to the given proleptic Gregorian date.
///
/// Howard Hinnant's `days_from_civil`: shift the era so leap days land at the
/// end of a 400-year cycle, then count whole eras.
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = (m + 9) % 12; // March = 0
    let doy = (153 * mp + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

/// Parse a pacman-log timestamp into epoch seconds.
///
/// Accepts a whole log line (`[2026-09-17T20:57:13+0200] [PACMAN] ...`) or a
/// bare timestamp, with `+HHMM`, `+HH:MM` or `Z` offsets. Returns `None` for
/// anything that does not look like a timestamp, including the older
/// `[2019-05-01 12:00]` format, which carries no seconds or offset.
pub fn parse_timestamp(line: &str) -> Option<i64> {
    let inner = line.trim_start().strip_prefix('[')?;
    let (stamp, _) = inner.split_once(']')?;
    let (date, rest) = stamp.split_once('T')?;

    let mut parts = date.split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let d: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }

    // Split the time-of-day from the UTC offset that follows it.
    let (time, offset) = match rest.find(['+', '-']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest.trim_end_matches('Z'), "+0000"),
    };
    let mut t = time.split(':');
    let hh: i64 = t.next()?.parse().ok()?;
    let mm: i64 = t.next()?.parse().ok()?;
    let ss: i64 = t.next().unwrap_or("0").parse().ok()?;
    if t.next().is_some() || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }

    let local = days_from_civil(y, m, d) * DAY + hh * 3600 + mm * 60 + ss;
    Some(local - parse_offset(offset)?)
}

/// Parse a `+HHMM` / `-HH:MM` UTC offset into seconds east of UTC.
fn parse_offset(offset: &str) -> Option<i64> {
    let sign = match offset.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits: String = offset[1..].chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() != 4 {
        return None;
    }
    let hh: i64 = digits[0..2].parse().ok()?;
    let mm: i64 = digits[2..4].parse().ok()?;
    Some(sign * (hh * 3600 + mm * 60))
}

/// Whole days between `then` and `now` (never negative).
pub fn days_between(then: i64, now: i64) -> i64 {
    ((now - then) / DAY).max(0)
}

/// `13 days`, `1 day`, `today`.
pub fn human_days(days: i64) -> String {
    match days {
        0 => "today".to_string(),
        1 => "1 day ago".to_string(),
        n => format!("{n} days ago"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_epoch_anchors() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(1970, 1, 2), 1);
        assert_eq!(days_from_civil(1969, 12, 31), -1);
        // Known anchors: 2000-03-01 and a leap-day boundary.
        assert_eq!(days_from_civil(2000, 1, 1), 10957);
        assert_eq!(days_from_civil(2000, 2, 29), 11016);
        assert_eq!(days_from_civil(2000, 3, 1), 11017);
        assert_eq!(days_from_civil(2026, 9, 20), 20716);
    }

    #[test]
    fn parses_pacman_line() {
        let t = parse_timestamp("[2026-09-17T20:57:13+0200] [PACMAN] starting full system upgrade")
            .expect("timestamp");
        // 2026-09-17 20:57:13 +0200 == 18:57:13 UTC.
        assert_eq!(t, days_from_civil(2026, 9, 17) * DAY + 18 * 3600 + 57 * 60 + 13);
    }

    #[test]
    fn parses_offset_forms() {
        let utc = parse_timestamp("[2026-01-02T03:04:05Z]").expect("z");
        assert_eq!(utc, days_from_civil(2026, 1, 2) * DAY + 3 * 3600 + 4 * 60 + 5);
        let colon = parse_timestamp("[2026-01-02T03:04:05+01:00]").expect("colon");
        assert_eq!(colon, utc - 3600);
        let west = parse_timestamp("[2026-01-02T03:04:05-0500]").expect("west");
        assert_eq!(west, utc + 5 * 3600);
    }

    #[test]
    fn rejects_junk_and_legacy_format() {
        assert!(parse_timestamp("").is_none());
        assert!(parse_timestamp("[ALPM] upgraded foo").is_none());
        assert!(parse_timestamp("[2019-05-01 12:00] [PACMAN] blah").is_none());
        assert!(parse_timestamp("[2026-13-01T00:00:00+0000]").is_none());
        assert!(parse_timestamp("[not-a-date]").is_none());
    }

    #[test]
    fn day_math_never_goes_negative() {
        let now = 1_000_000;
        assert_eq!(days_between(now - 3 * DAY, now), 3);
        assert_eq!(days_between(now - DAY + 1, now), 0);
        assert_eq!(days_between(now + 10 * DAY, now), 0);
        assert_eq!(human_days(0), "today");
        assert_eq!(human_days(1), "1 day ago");
        assert_eq!(human_days(42), "42 days ago");
    }
}
