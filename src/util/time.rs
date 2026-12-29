//! Time: wall-clock seconds, RFC 3339 parsing and human-readable ages.

use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Parse an RFC 3339 timestamp into whole seconds since the Unix epoch. The
/// time is optional: a bare `YYYY-MM-DD` is midnight UTC, so the same parser
/// serves both the Prime roster (`2026-11-12T20:58:32.810Z`) and the
/// `--before` value a human types (`2026-11-22`).
///
/// A hand-rolled parser because mx has no date dependency. The year is bounded
/// to 1970..=9999: a report's `ts` is seconds since the epoch, so nothing older
/// exists to match, and the bound keeps a 19-digit typo out of the civil-date
/// math, where it would overflow instead of parsing.
pub(crate) fn parse_rfc3339_secs(text: &str) -> Option<u64> {
    let text = text.trim();
    let (date, time) = match text.split_once('T') {
        Some((date, time)) => (date, Some(time)),
        None => (text, None),
    };
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some()
        || !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
    {
        return None;
    }
    let (hour, minute, second, offset) = match time {
        Some(time) => parse_time(time)?,
        None => (0, 0, 0, 0),
    };
    let seconds =
        days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second - offset;
    u64::try_from(seconds).ok()
}

/// Gregorian leap year: divisible by 4, except century years, which are leap
/// only when divisible by 400 (2000 was leap, 2100 is not).
fn is_leap_year(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// Days in `month` of `year`. The calendar bound matters, not just 1..=31:
/// without it `2023-02-31` silently rolled into March in the Hinnant
/// conversion below, shifting every `--before` filter by days, and
/// `2023-02-29` was accepted in a non-leap year. An out-of-range month
/// yields 0, so the day check above rejects it whatever the day.
fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// `HH:MM[:SS][.fraction][Z|±HH:MM]`, as `(hour, minute, second, seconds east
/// of UTC)`. A stamp with no offset at all is read as UTC, the way a user
/// typing `2026-11-22T17:16:26` means it.
fn parse_time(text: &str) -> Option<(i64, i64, i64, i64)> {
    // Order matters: RFC 3339 puts the fraction *before* the offset
    // (`20:58:32.810-05:00`), so the offset has to be split off first.
    // Stripping the fraction first silently discarded a negative offset.
    let (body, offset) = match text.find(['+', '-']) {
        Some(pos) => {
            let sign = if text.as_bytes()[pos] == b'+' { 1 } else { -1 };
            (&text[..pos], sign * parse_offset(&text[pos + 1..])?)
        }
        None => (text.strip_suffix('Z').unwrap_or(text), 0),
    };
    // The fraction is not seconds: sub-second precision cannot change which
    // whole second a report falls in, and `ts` is whole seconds.
    let mut parts = body.split('.').next()?.split(':');
    let hour: i64 = parts.next()?.parse().ok()?;
    let minute: i64 = parts.next()?.parse().ok()?;
    let second: i64 = match parts.next() {
        Some(second) => second.parse().ok()?,
        None => 0,
    };
    if parts.next().is_some() || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    Some((hour, minute, second, offset))
}

/// Seconds east of UTC for an RFC 3339 offset body: `02:00`, `0200` or `02`.
/// The shape is validated instead of collecting digits from anywhere in the
/// string, so `+aa11` and `+02:00junk` are refused rather than guessed.
fn parse_offset(body: &str) -> Option<i64> {
    if body.is_empty() || !body.is_ascii() {
        return None;
    }
    let (hours, minutes) = match body.len() {
        2 => (body, ""),
        4 => (&body[..2], &body[2..]),
        5 if body.as_bytes()[2] == b':' => (&body[..2], &body[3..]),
        _ => return None,
    };
    if !hours.bytes().all(|b| b.is_ascii_digit()) || !minutes.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i64 = hours.parse().ok()?;
    let minutes: i64 = if minutes.is_empty() {
        0
    } else {
        minutes.parse().ok()?
    };
    if hours > 23 || minutes > 59 {
        return None;
    }
    Some(hours * 3_600 + minutes * 60)
}

/// Howard Hinnant's civil-date conversion, with 1970-01-01 as day zero.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * month + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub(crate) fn human_age(created: u64) -> String {
    let now = now_secs();
    let age = now.saturating_sub(created);
    if age < 60 {
        format!("{age}s")
    } else if age < 3600 {
        format!("{}m", age / 60)
    } else if age < 86_400 {
        format!("{}h", age / 3600)
    } else {
        format!("{}d", age / 86_400)
    }
}
