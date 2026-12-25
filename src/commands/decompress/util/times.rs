//! Stored modification times. Restoring them is best effort: some filesystems cannot keep them.
use chrono::{Local, NaiveDateTime, TimeDelta, TimeZone};
use std::{
    fs::{File, FileTimes},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Other years than 1 to 9999 come from damaged or hostile archives, and many programs
/// cannot show them.
const CALENDAR_SECONDS: std::ops::RangeInclusive<i64> = -62_135_596_800..=253_402_300_799;

pub(crate) fn from_unix_seconds(seconds: i64, nanoseconds: u32) -> Option<SystemTime> {
    if !CALENDAR_SECONDS.contains(&seconds) {
        return None;
    }
    let distance = Duration::from_secs(seconds.unsigned_abs());
    let whole = if seconds < 0 {
        UNIX_EPOCH.checked_sub(distance)?
    } else {
        UNIX_EPOCH.checked_add(distance)?
    };
    whole.checked_add(Duration::from_nanos(nanoseconds.into()))
}

/// Seconds since 1970 as decimal text, the form PAX headers use.
pub(crate) fn from_decimal_seconds(text: &str) -> Option<SystemTime> {
    let (negative, digits) = match text.strip_prefix('-') {
        Some(digits) => (true, digits),
        None => (false, text),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let seconds = i64::try_from(whole.parse::<u64>().ok()?).ok()?;
    let nanoseconds: u32 = format!("{fraction:0<9.9}").parse().ok()?;
    match (negative, nanoseconds) {
        (false, _) => from_unix_seconds(seconds, nanoseconds),
        (true, 0) => from_unix_seconds(-seconds, 0),
        (true, _) => from_unix_seconds(-seconds - 1, 1_000_000_000 - nanoseconds),
    }
}

/// Steps of 100 ns since 1601, used by Windows, 7z and RAR. Zero means that no time is stored.
pub(crate) fn from_windows_ticks(ticks: u64) -> Option<SystemTime> {
    const TICKS_PER_SECOND: u64 = 10_000_000;
    const UNIX_EPOCH_SECONDS: i64 = 11_644_473_600;
    if ticks == 0 {
        return None;
    }
    let seconds = (ticks / TICKS_PER_SECOND) as i64 - UNIX_EPOCH_SECONDS;
    from_unix_seconds(seconds, (ticks % TICKS_PER_SECOND) as u32 * 100)
}

/// Wall-clock time without a zone, as DOS stored it.
pub(crate) fn from_local_date_time(date_time: NaiveDateTime) -> Option<SystemTime> {
    let instant = |date_time| Local.from_local_datetime(&date_time).earliest();
    // The hour that daylight saving time skips does not exist here, but it may have where
    // the archive was made.
    let instant = instant(date_time).or_else(|| instant(date_time + TimeDelta::hours(1)))?;
    from_unix_seconds(instant.timestamp(), 0)
}

pub(crate) fn restore_modified(file: &File, modified: Option<SystemTime>) {
    let Some(modified) = modified else {
        return;
    };
    if let Err(error) = file.set_times(FileTimes::new().set_modified(modified)) {
        tracing::debug!(%error, "extraction destination does not keep modification times");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64, nanoseconds: u32) -> SystemTime {
        from_unix_seconds(seconds, nanoseconds).unwrap()
    }

    #[test]
    fn pax_times_keep_fractions_on_both_sides_of_1970() {
        for (text, expected) in [
            ("1350244992.023960108", at(1_350_244_992, 23_960_108)),
            ("1350244992", at(1_350_244_992, 0)),
            ("1350244992.5", at(1_350_244_992, 500_000_000)),
            ("1350244992.0239601089999", at(1_350_244_992, 23_960_108)),
            ("-1", UNIX_EPOCH - Duration::from_secs(1)),
            ("-1.25", UNIX_EPOCH - Duration::from_millis(1250)),
            ("-0.25", UNIX_EPOCH - Duration::from_millis(250)),
        ] {
            assert_eq!(from_decimal_seconds(text), Some(expected), "{text}");
        }
        for text in ["", "-", "abc", "1.x", "1.-2", "99999999999999999999"] {
            assert_eq!(from_decimal_seconds(text), None, "{text}");
        }
    }

    #[test]
    fn times_outside_the_calendar_are_ignored() {
        assert_eq!(from_unix_seconds(1_700_000_000_000_000, 0), None);
        assert_eq!(from_unix_seconds(i64::MIN, 0), None);
        assert_eq!(from_windows_ticks(u64::MAX), None);
        assert_eq!(from_windows_ticks(0), None);
    }

    #[test]
    fn windows_ticks_are_converted_to_the_same_instant() {
        assert_eq!(
            from_windows_ticks(116_444_736_000_000_000),
            Some(UNIX_EPOCH)
        );
        assert_eq!(
            from_windows_ticks(116_444_736_010_000_001),
            Some(at(1, 100))
        );
    }

    #[test]
    fn every_local_time_has_an_instant() {
        // Whatever zone the test runs in, each hour of a year must be restorable.
        let mut date_time = chrono::NaiveDate::from_ymd_opt(2024, 1, 1)
            .unwrap()
            .and_hms_opt(0, 30, 0)
            .unwrap();
        for _ in 0..366 * 24 {
            assert!(from_local_date_time(date_time).is_some(), "{date_time}");
            date_time += TimeDelta::hours(1);
        }
    }
}
