//! Minimal zero-dependency UTC date/time utilities (Howard Hinnant's civil calendar algorithms)
//! replacing `chrono` (`RUSTSEC-2026-0543`) for HTTP-date validation, RFC 3339 parsing, and
//! RFC 3339 formatting.

use std::time::{SystemTime, UNIX_EPOCH};

/// Whether `year` is a proleptic Gregorian leap year.
#[inline]
pub fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

/// Number of days in `(year, month)` for `month` in `1..=12`.
#[inline]
pub fn days_in_month(year: i64, month: u32) -> Option<u32> {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
        4 | 6 | 9 | 11 => Some(30),
        2 => Some(if is_leap_year(year) { 29 } else { 28 }),
        _ => None,
    }
}

/// Days since 1970-01-01 for a validated proleptic Gregorian `(year, month, day)`.
pub fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    let max_day = days_in_month(year, month)?;
    if day == 0 || day > max_day {
        return None;
    }
    let y = i128::from(year) - i128::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let mp = if month > 2 { month - 3 } else { month + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + i128::from(doe) - 719_468;
    i64::try_from(days).ok()
}

/// Proleptic Gregorian `(year, month, day)` from days since 1970-01-01.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = i128::from(z) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = i128::from(yoe) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((y + i128::from(m <= 2)) as i64, m, d)
}

/// Weekday index (`0 = Sun, 1 = Mon, ..., 6 = Sat`) for days since 1970-01-01 (Thursday).
#[inline]
pub fn weekday_from_days(days: i64) -> u8 {
    (i128::from(days) + 4).rem_euclid(7) as u8
}

/// UTC calendar year for a Unix timestamp in milliseconds.
#[inline]
pub fn utc_year_from_timestamp_ms(ms: i64) -> i32 {
    let days = ms.div_euclid(86_400_000);
    civil_from_days(days).0 as i32
}

/// Validated UTC timestamp in milliseconds since 1970-01-01T00:00:00Z.
pub fn utc_timestamp_ms(
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    millis: u32,
) -> Option<i64> {
    if hour > 23 || minute > 59 || second > 59 || millis > 999 {
        return None;
    }
    let days = days_from_civil(year as i64, month, day)?;
    let secs = days
        .checked_mul(86_400)?
        .checked_add((hour as i64) * 3600 + (minute as i64) * 60 + (second as i64))?;
    secs.checked_mul(1_000)?.checked_add(millis as i64)
}

#[inline]
fn parse_digits(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return None;
    }
    let mut acc: u32 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        acc = acc.checked_mul(10)?.checked_add((b - b'0') as u32)?;
    }
    Some(acc)
}

/// Parse an RFC 3339 / ISO 8601 UTC or offset timestamp (or naive UTC timestamp without suffix)
/// into Unix epoch milliseconds.
pub fn parse_rfc3339_millis(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    if b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let year = parse_digits(&b[0..4])? as i32;
    let month = parse_digits(&b[5..7])?;
    let day = parse_digits(&b[8..10])?;
    let hour = parse_digits(&b[11..13])?;
    let minute = parse_digits(&b[14..16])?;
    let mut second = parse_digits(&b[17..19])?;
    if second == 60 {
        second = 59;
    }

    let mut idx = 19;
    let mut millis: u32 = 0;
    if idx < b.len() && b[idx] == b'.' {
        idx += 1;
        let frac_start = idx;
        while idx < b.len() && b[idx].is_ascii_digit() {
            idx += 1;
        }
        let frac_len = idx - frac_start;
        if frac_len == 0 || frac_len > 9 {
            return None;
        }
        let frac = &b[frac_start..idx];
        let d0 = u32::from(frac[0] - b'0');
        let d1 = if frac_len > 1 { u32::from(frac[1] - b'0') } else { 0 };
        let d2 = if frac_len > 2 { u32::from(frac[2] - b'0') } else { 0 };
        millis = d0 * 100 + d1 * 10 + d2;
    }

    let mut offset_secs: i64 = 0;
    if idx < b.len() {
        let tz = &b[idx..];
        if tz == b"Z" || tz == b"z" {
            // UTC
        } else if tz.len() == 6 && (tz[0] == b'+' || tz[0] == b'-') && tz[3] == b':' {
            let tz_h = parse_digits(&tz[1..3])?;
            let tz_m = parse_digits(&tz[4..6])?;
            if tz_h > 23 || tz_m > 59 {
                return None;
            }
            let mag = (tz_h as i64) * 3600 + (tz_m as i64) * 60;
            offset_secs = if tz[0] == b'+' { mag } else { -mag };
        } else {
            return None;
        }
    }

    let base_ms = utc_timestamp_ms(year, month, day, hour, minute, second, millis)?;
    base_ms.checked_sub(offset_secs.checked_mul(1_000)?)
}

/// Format the current UTC wall clock as an RFC 3339 millisecond timestamp (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
pub fn now_rfc3339_millis() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs() as i64;
    let millis = dur.subsec_millis();
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400) as u32;
    let (year, month, day) = civil_from_days(days);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_calendar_and_rfc3339_roundtrip() {
        assert_eq!(days_from_civil(1970, 1, 1), Some(0));
        assert_eq!(weekday_from_days(0), 4);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(days_from_civil(1994, 11, 6).map(weekday_from_days), Some(0));
        assert_eq!(days_from_civil(2024, 2, 29), Some(19_782));
        assert_eq!(days_from_civil(2025, 2, 29), None);
        assert_eq!(days_from_civil(2026, 2, 31), None);

        assert_eq!(
            parse_rfc3339_millis("2026-01-01T00:00:00.123Z"),
            Some(1_767_225_600_123)
        );
        assert_eq!(
            parse_rfc3339_millis("2026-01-01T02:00:00.123+02:00"),
            Some(1_767_225_600_123)
        );
        assert_eq!(
            parse_rfc3339_millis("2026-01-01T00:00:00.5"),
            Some(1_767_225_600_500)
        );
        assert!(parse_rfc3339_millis("2026-02-30T00:00:00Z").is_none());
        let now = now_rfc3339_millis();
        assert!(now.ends_with('Z'));
        assert!(parse_rfc3339_millis(&now).is_some());
    }
}
