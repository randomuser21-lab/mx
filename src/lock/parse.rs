//! Parsing helpers for `mx lock`: durations and filesystem-safe lock names.

use crate::util::fnv1a;
use std::time::Duration;

/// `15m`, `30s`, `500ms` or a bare number of seconds.
pub(crate) fn parse_duration(raw: &str) -> Option<Duration> {
    let raw = raw.trim();
    let digits = raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len());
    if digits == 0 {
        return None;
    }
    let value: u64 = raw[..digits].parse().ok()?;
    let secs = match raw[digits..].trim() {
        "" | "s" | "sec" | "secs" | "second" | "seconds" => value,
        // Saturating, not wrapping: `--ttl 18446744073709551615h` used to
        // panic with a multiply overflow (panic = abort in the dist profile).
        // A ttl past u64::MAX seconds is "never expires" in practice.
        "m" | "min" | "mins" | "minute" | "minutes" => value.saturating_mul(60),
        "h" | "hour" | "hours" => value.saturating_mul(3600),
        "ms" | "milli" | "millis" | "millisecond" | "milliseconds" => {
            return Some(Duration::from_millis(value))
        }
        _ => return None,
    };
    Some(Duration::from_secs(secs))
}

/// A filesystem-safe spelling of a lock name: two names that differ only by
/// punctuation must not share a directory.
pub(super) fn slug(name: &str) -> String {
    let slug = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    // The fold is lossy (case, punctuation), so two distinct names can map to
    // the same slug and share a lock. Keep the empty guard for lock_dir, and
    // disambiguate a lossy fold with a short hash of the original, the same
    // way registry::file_stem does.
    if slug.is_empty() || slug == name {
        return slug;
    }
    format!("{}-{:016x}", slug, fnv1a(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_parse_in_every_spelling() {
        assert_eq!(parse_duration("30"), Some(Duration::from_secs(30)));
        assert_eq!(parse_duration("30s"), Some(Duration::from_secs(30)));
        assert_eq!(parse_duration("15m"), Some(Duration::from_mins(15)));
        assert_eq!(parse_duration("2h"), Some(Duration::from_hours(2)));
        assert_eq!(parse_duration("500ms"), Some(Duration::from_millis(500)));
        assert_eq!(parse_duration("soon"), None);
    }
}
