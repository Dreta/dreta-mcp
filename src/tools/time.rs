//! Times in and out of tools: ISO 8601, read in the server's time zone when no offset is given.

use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use jiff::{Timestamp, Zoned};

/// Unix seconds as ISO 8601 with the offset of `tz`.
pub fn iso(unix: i64, tz: &TimeZone) -> String {
    Timestamp::from_second(unix)
        .map(|t| t.to_zoned(tz.clone()).strftime("%Y-%m-%dT%H:%M:%S%:z").to_string())
        .unwrap_or_else(|_| unix.to_string())
}

/// Unix seconds as a plain date in `tz`, for all-day items.
pub fn day(unix: i64, tz: &TimeZone) -> String {
    Timestamp::from_second(unix)
        .map(|t| t.to_zoned(tz.clone()).date().to_string())
        .unwrap_or_else(|_| unix.to_string())
}

/// A time from a tool: with an offset or Z, or a local time in `tz`, or a date meaning its
/// midnight in `tz`.
pub fn parse(s: &str, tz: &TimeZone) -> Result<i64, String> {
    let s = s.trim();
    if let Ok(t) = s.parse::<Timestamp>() {
        return Ok(t.as_second());
    }
    if let Ok(z) = s.parse::<Zoned>() {
        return Ok(z.timestamp().as_second());
    }
    if let Ok(dt) = s.parse::<DateTime>() {
        return dt
            .to_zoned(tz.clone())
            .map(|z| z.timestamp().as_second())
            .map_err(|e| e.to_string());
    }
    if let Ok(d) = s.parse::<Date>() {
        return midnight(d, tz);
    }
    Err(format!(
        "{s} isn't a time. Use ISO 8601, such as 2026-12-03T09:30 or 2026-12-03T09:30:00+01:00, or a date such as 2026-12-03."
    ))
}

pub fn parse_date(s: &str) -> Result<Date, String> {
    s.trim()
        .parse::<Date>()
        .map_err(|_| format!("{s} isn't a date in the form YYYY-MM-DD."))
}

pub fn midnight(d: Date, tz: &TimeZone) -> Result<i64, String> {
    d.to_zoned(tz.clone())
        .map(|z| z.timestamp().as_second())
        .map_err(|e| e.to_string())
}

pub fn today(tz: &TimeZone) -> Date {
    Timestamp::now().to_zoned(tz.clone()).date()
}

pub fn zone_name(tz: &TimeZone) -> String {
    tz.iana_name().unwrap_or("UTC").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_read_in_the_zone_unless_they_say_otherwise() {
        let tz = TimeZone::get("Europe/Berlin").unwrap();
        let local = parse("2026-12-03T09:30", &tz).unwrap();
        let utc = parse("2026-12-03T08:30:00Z", &tz).unwrap();
        assert_eq!(local, utc);
        assert_eq!(parse("2026-12-03T09:30:00+01:00", &tz).unwrap(), utc);
        assert_eq!(iso(utc, &tz), "2026-12-03T09:30:00+01:00");
        let d = parse("2026-12-03", &tz).unwrap();
        assert_eq!(day(d, &tz), "2026-12-03");
        assert!(parse("tomorrow", &tz).is_err());
    }
}
