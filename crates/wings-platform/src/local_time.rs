//! Single source of local-time conversion and Hermes Desktop-matching `en-US` date/time
//! formatters, mirroring `apps/desktop/src/lib/time.ts:12-34,84-97`.
//!
//! Backed by `jiff::tz::TimeZone::system()`, which resolves DST transitions per
//! instant from tzdb and shares a thread-local `ZONE_OVERRIDE` test hook across
//! callers. Only [`now`], [`clocks`], [`iso_utc`], [`exact_date`] and [`timeline_range_ms`]
//! have production callers; the remaining
//! helpers and formatters stay gated under `#[cfg(test)]` until wired into callers.

use jiff::civil::Weekday;
use jiff::{Timestamp, Zoned, tz::TimeZone};

#[cfg(test)]
use std::cell::RefCell;

#[cfg(test)]
thread_local! {
    static ZONE_OVERRIDE: RefCell<Option<TimeZone>> = const { RefCell::new(None) };
}

/// Temporarily override the local time zone on the current thread for tests,
/// restoring the previous override even if `f` panics.
#[cfg(test)]
fn with_zone<R>(iana: &str, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<TimeZone>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ZONE_OVERRIDE.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let next = TimeZone::get(iana).unwrap_or_else(|e| panic!("unknown time zone {iana:?}: {e}"));
    let prev = ZONE_OVERRIDE.with(|slot| slot.borrow_mut().replace(next));
    let _guard = Restore(prev);
    f()
}

#[path = "local_time_message.rs"]
mod message;
#[cfg(test)]
pub use message::with_zone_and_clock;
pub use message::{
    format_hover_time_detail, format_message_timestamp, prefers_24_hour_clock,
    prefers_24_hour_for_locale,
};

/// The user's current local time zone. Uses the thread-local test override when set.
fn zone() -> TimeZone {
    #[cfg(test)]
    if let Some(tz) = ZONE_OVERRIDE.with(|slot| slot.borrow().clone()) {
        return tz;
    }
    TimeZone::system()
}

/// The local time of day at `unix_secs` as `en-US` `toLocaleTimeString()`: `"3:42:07 PM"`.
pub fn clock(unix_secs: f64) -> String {
    let at = Timestamp::from_second(unix_secs as i64);
    at.map_or_else(
        |_| String::new(),
        |at| {
            let local = at.to_zoned(zone());
            local.strftime("%-I:%M:%S %p").to_string()
        },
    )
}

/// Current instant in the user's local time zone.
pub fn now() -> Zoned {
    Timestamp::now().to_zoned(zone())
}

/// Local date and time of Unix epoch seconds, such as `"Mar 5, 2026, 3:42 PM"`.
pub fn exact_date(unix_secs: f64) -> Option<String> {
    let since = std::time::Duration::try_from_secs_f64(unix_secs).ok()?;
    let ms = i64::try_from(since.as_millis()).ok().filter(|ms| *ms > 0)?;
    zoned_ms(ms).map(|z| fmt_day_time_with_year(&z))
}

/// Convert Unix epoch seconds to a local `Zoned` instant (DST-resolved at that instant).
#[cfg(test)]
fn zoned(unix_secs: i64) -> Option<Zoned> {
    Timestamp::from_second(unix_secs)
        .ok()
        .map(|ts| ts.to_zoned(zone()))
}

/// Local `3:42 PM` and `15:42` of an instant.
pub fn clocks(unix_ms: i64) -> Option<(String, String)> {
    zoned_ms(unix_ms).map(|z| (fmt_clock(&z), fmt_clock_24(&z)))
}

/// The instant in UTC, for reports: `2026-03-05T15:42:07.123Z`.
pub fn iso_utc(unix_ms: i64) -> Option<String> {
    let at = Timestamp::from_millisecond(unix_ms).ok()?;
    Some(at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

/// Convert Unix epoch milliseconds to a local `Zoned` instant (DST-resolved at that instant).
fn zoned_ms(unix_ms: i64) -> Option<Zoned> {
    Timestamp::from_millisecond(unix_ms)
        .ok()
        .map(|ts| ts.to_zoned(zone()))
}

/// UTC offset in seconds at a specific Unix-seconds instant (DST-aware).
#[cfg(test)]
fn offset_secs_at(unix_secs: i64) -> Option<i32> {
    zoned(unix_secs).map(|z| z.offset().seconds())
}

/// Signed calendar-day difference (`target - reference`) in each instant's zone.
fn days_from(target: &Zoned, reference: &Zoned) -> i64 {
    target
        .date()
        .since(reference.date())
        .map(|s| i64::from(s.get_days()))
        .unwrap_or(0)
}

/// Parse an RFC 3339 timestamp string and convert it to the user's local zone.
#[cfg(test)]
fn parse_rfc3339(raw: &str) -> Option<Zoned> {
    let ts: Timestamp = raw.trim().parse().ok()?;
    Some(ts.to_zoned(zone()))
}

fn month_short(month: i8) -> &'static str {
    match month {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        _ => "Dec",
    }
}

fn month_long(month: i8) -> &'static str {
    match month {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        _ => "December",
    }
}

fn weekday_long(weekday: Weekday) -> &'static str {
    match weekday {
        Weekday::Monday => "Monday",
        Weekday::Tuesday => "Tuesday",
        Weekday::Wednesday => "Wednesday",
        Weekday::Thursday => "Thursday",
        Weekday::Friday => "Friday",
        Weekday::Saturday => "Saturday",
        Weekday::Sunday => "Sunday",
    }
}

/// `en-US` `fmtClock` (`apps/desktop/src/lib/time.ts:12`): `"3:42 PM"`.
fn fmt_clock(z: &Zoned) -> String {
    let h = z.hour();
    let (h12, ampm) = match h {
        0 => (12, "AM"),
        1..=11 => (h, "AM"),
        12 => (12, "PM"),
        _ => (h - 12, "PM"),
    };
    format!("{h12}:{:02} {ampm}", z.minute())
}

/// 24-hour local clock `"HH:MM"` for compact displays that keep 24h width.
fn fmt_clock_24(z: &Zoned) -> String {
    format!("{:02}:{:02}", z.hour(), z.minute())
}

/// `en-US` `fmtTimelineClock` (`components/assistant-ui/thread/timestamp.ts:3-8`):
/// millisecond-precise local clock, e.g. `"3:42:07.123 PM"` or `"3:42:00.000 PM"`.
fn fmt_timeline_clock(z: &Zoned) -> String {
    let h = z.hour();
    let (h12, ampm) = match h {
        0 => (12, "AM"),
        1..=11 => (h, "AM"),
        12 => (12, "PM"),
        _ => (h - 12, "PM"),
    };
    let ms = z.subsec_nanosecond() / 1_000_000;
    format!("{h12}:{:02}:{:02}.{ms:03} {ampm}", z.minute(), z.second())
}

/// `formatTimelineRange` (`timestamp.ts`): when something started and, when it ended later, `→` and
/// when it ended. `None` without a positive start.
pub fn timeline_range_ms(start_ms: i64, end_ms: Option<i64>) -> Option<String> {
    let clock = |ms: i64| zoned_ms(ms).map(|z| fmt_timeline_clock(&z));
    let start = clock(start_ms).filter(|_| start_ms > 0)?;
    let end = end_ms.filter(|&end| end > start_ms).and_then(clock);
    Some(end.map_or_else(|| start.clone(), |end| format!("{start} → {end}")))
}

/// `en-US` `preciseDateTime` (`components/assistant-ui/thread/timeline-timestamp.tsx:10-18`):
/// `"Mar 5, 2026, 3:42:07.123 PM"`.
#[cfg(test)]
fn fmt_timeline_date_time(z: &Zoned) -> String {
    format!(
        "{} {}, {}, {}",
        month_short(z.month()),
        z.day(),
        z.year(),
        fmt_timeline_clock(z)
    )
}

/// Mirrors `formatTimelineTimestamp` (`components/assistant-ui/thread/timestamp.ts:21-25`).
/// Truncates sub-millisecond digits toward zero to match JS `new Date(seconds * 1000)`.
#[cfg(test)]
fn format_timeline_timestamp(seconds: Option<f64>) -> String {
    let Some(s) = seconds else {
        return String::new();
    };
    if !s.is_finite() || s <= 0.0 {
        return String::new();
    }
    let ms = s * 1000.0;
    if !ms.is_finite() {
        return String::new();
    }
    let Some(z) = zoned_ms(ms as i64) else {
        return String::new();
    };
    fmt_timeline_clock(&z)
}

/// Mirrors `formatTimelineRange` (`components/assistant-ui/thread/timestamp.ts:27-37`).
#[cfg(test)]
fn format_timeline_range(start: Option<f64>, end: Option<f64>) -> String {
    let from = format_timeline_timestamp(start);
    if from.is_empty() {
        return String::new();
    }
    let to = format_timeline_timestamp(end);
    if to.is_empty() {
        from
    } else {
        format!("{from} → {to}")
    }
}

/// Mirrors `relativeTime` (`apps/desktop/src/lib/time.ts:100-134`) in `en-US`
/// (`Intl.RelativeTimeFormat('en-US', { numeric: 'auto', style: 'short' })`).
fn relative_time(target_ms: f64, now_ms: f64) -> String {
    const SECOND: f64 = 1_000.0;
    const MINUTE: f64 = 60_000.0;
    const HOUR: f64 = 3_600_000.0;
    const DAY: f64 = 86_400_000.0;

    let diff = target_ms - now_ms;
    if !diff.is_finite() {
        return String::new();
    }
    let abs = diff.abs();
    let past = diff < 0.0;
    let format_unit = |value: u64, unit: &str| {
        if past {
            format!("{value} {unit} ago")
        } else {
            format!("in {value} {unit}")
        }
    };
    if abs < MINUTE {
        let n = (abs / SECOND + 0.5).floor() as u64;
        if n == 0 {
            "now".to_owned()
        } else {
            format_unit(n, "sec.")
        }
    } else if abs < HOUR {
        let n = (abs / MINUTE + 0.5).floor() as u64;
        format_unit(n, "min.")
    } else if abs < DAY {
        let n = (abs / HOUR + 0.5).floor() as u64;
        format_unit(n, "hr.")
    } else {
        let days = (abs / DAY + 0.5).floor();
        if !days.is_finite() || days >= u64::MAX as f64 {
            return String::new();
        }
        let n = days as u64;
        if n == 1 {
            if past {
                "yesterday".to_owned()
            } else {
                "tomorrow".to_owned()
            }
        } else {
            format_unit(n, "days")
        }
    }
}

/// `en-US` `toLocaleDateString(locale, { month: 'short', day: 'numeric' })`: `"Mar 5"`.
#[cfg(test)]
fn fmt_short_date(z: &Zoned) -> String {
    format!("{} {}", month_short(z.month()), z.day())
}

/// `en-US` `fmtDayTime` (`apps/desktop/src/lib/time.ts:15-20`): `"Mar 5, 3:42 PM"`.
#[cfg(test)]
fn fmt_day_time(z: &Zoned) -> String {
    format!("{} {}, {}", month_short(z.month()), z.day(), fmt_clock(z))
}

/// `en-US` `formatDayTimeWithYear` (`apps/desktop/src/lib/time.ts:89-97`): `"Mar 5, 2026, 3:42 PM"`.
fn fmt_day_time_with_year(z: &Zoned) -> String {
    format!(
        "{} {}, {}, {}",
        month_short(z.month()),
        z.day(),
        z.year(),
        fmt_clock(z)
    )
}

/// `en-US` `fmtDateTime` (`apps/desktop/src/lib/time.ts:23`): `"Mar 5, 2026, 3:42 PM"`.
#[cfg(test)]
fn fmt_date_time(z: &Zoned) -> String {
    fmt_day_time_with_year(z)
}

/// `en-US` `fmtFullDateTime` (`apps/desktop/src/lib/time.ts:26`): `"Thursday, March 5, 2026 at 3:42 PM"`.
#[cfg(test)]
fn fmt_full_date_time(z: &Zoned) -> String {
    format!(
        "{}, {} {}, {} at {}",
        weekday_long(z.weekday()),
        month_long(z.month()),
        z.day(),
        z.year(),
        fmt_clock(z)
    )
}

/// `en-US` `fmtDate` (`apps/desktop/src/lib/time.ts:29`): `"Mar 5, 2026"`.
#[cfg(test)]
fn fmt_date(z: &Zoned) -> String {
    format!("{} {}, {}", month_short(z.month()), z.day(), z.year())
}

/// `en-US` `fmtMonth` (`apps/desktop/src/lib/time.ts:33`): `"March"`.
#[cfg(test)]
fn fmt_month(z: &Zoned) -> String {
    month_long(z.month()).to_owned()
}

/// `en-US` `fmtMonthYear` (`apps/desktop/src/lib/time.ts:34`): `"March 2026"`.
#[cfg(test)]
fn fmt_month_year(z: &Zoned) -> String {
    format!("{} {}", month_long(z.month()), z.year())
}

#[cfg(test)]
#[path = "local_time_msg_tests.rs"]
mod msg_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_dates_are_local_and_reject_unset_times() {
        with_zone("America/New_York", || {
            let date = exact_date(1_700_000_000.5);
            assert_eq!(date.as_deref(), Some("Nov 14, 2023, 5:13 PM"));
        });
        for unset in [0.0, -5.0, f64::NAN, f64::INFINITY] {
            assert_eq!(exact_date(unset), None);
        }
    }

    #[test]
    fn clock_reads_like_the_browsers_time_of_day() {
        ZONE_OVERRIDE.with(|slot| *slot.borrow_mut() = Some(TimeZone::UTC));
        assert_eq!(clock(15.0 * 3_600.0 + 127.9), "3:02:07 PM");
        assert_eq!(clock(f64::NAN), "12:00:00 AM");
        ZONE_OVERRIDE.with(|slot| *slot.borrow_mut() = None);
    }

    #[test]
    fn formatters_match_desktop_en_us_across_dst_and_day_boundaries() {
        with_zone("America/New_York", || {
            // Standard time (EST, UTC-5): 2026-03-05T20:42:00Z -> Thu Mar 5, 2026 3:42 PM.
            let est = parse_rfc3339("2026-03-05T20:42:00Z").unwrap();
            assert_eq!(est.offset().seconds(), -5 * 3600);
            assert_eq!(fmt_clock(&est), "3:42 PM");
            assert_eq!(fmt_clock_24(&est), "15:42");
            assert_eq!(fmt_short_date(&est), "Mar 5");
            assert_eq!(fmt_day_time(&est), "Mar 5, 3:42 PM");
            assert_eq!(fmt_day_time_with_year(&est), "Mar 5, 2026, 3:42 PM");
            assert_eq!(fmt_date_time(&est), "Mar 5, 2026, 3:42 PM");
            assert_eq!(
                fmt_full_date_time(&est),
                "Thursday, March 5, 2026 at 3:42 PM"
            );
            assert_eq!(fmt_date(&est), "Mar 5, 2026");
            assert_eq!(fmt_month(&est), "March");
            assert_eq!(fmt_month_year(&est), "March 2026");

            // Spring-forward DST boundary: 2026-03-08 02:00 EST -> 03:00 EDT.
            let before_spring = parse_rfc3339("2026-03-08T06:30:00Z").unwrap();
            let after_spring = parse_rfc3339("2026-03-08T07:30:00Z").unwrap();
            assert_eq!(before_spring.offset().seconds(), -5 * 3600);
            assert_eq!(after_spring.offset().seconds(), -4 * 3600);
            assert_eq!(fmt_clock(&before_spring), "1:30 AM");
            assert_eq!(fmt_clock(&after_spring), "3:30 AM");

            // Fall-back DST boundary: 2026-11-01 02:00 EDT -> 01:00 EST.
            let before_fall = parse_rfc3339("2026-11-01T05:30:00Z").unwrap();
            let after_fall = parse_rfc3339("2026-11-01T06:30:00Z").unwrap();
            assert_eq!(before_fall.offset().seconds(), -4 * 3600);
            assert_eq!(after_fall.offset().seconds(), -5 * 3600);
            assert_eq!(fmt_clock(&before_fall), "1:30 AM");
            assert_eq!(fmt_clock(&after_fall), "1:30 AM");

            // Next day in UTC (Jul 4), previous day locally (Jul 3 EDT).
            let prev_day = parse_rfc3339("2026-07-04T02:15:00Z").unwrap();
            assert_eq!(prev_day.offset().seconds(), -4 * 3600);
            assert_eq!(fmt_date(&prev_day), "Jul 3, 2026");
            assert_eq!(fmt_day_time(&prev_day), "Jul 3, 10:15 PM");
            assert_eq!(
                fmt_full_date_time(&prev_day),
                "Friday, July 3, 2026 at 10:15 PM"
            );

            // Next year in UTC (Jan 1 2026), previous year locally (Dec 31 2025 EST).
            let prev_year = parse_rfc3339("2026-01-01T01:00:00Z").unwrap();
            assert_eq!(prev_year.offset().seconds(), -5 * 3600);
            assert_eq!(fmt_date(&prev_year), "Dec 31, 2025");
            assert_eq!(fmt_date_time(&prev_year), "Dec 31, 2025, 8:00 PM");
            assert_eq!(fmt_month_year(&prev_year), "December 2025");
            assert_eq!(fmt_day_time(&prev_year), "Dec 31, 8:00 PM");

            // Calendar day diff across midnight UTC vs local.
            let ref_local = parse_rfc3339("2026-07-04T15:00:00Z").unwrap(); // Jul 4, 11:00 AM EDT
            assert_eq!(days_from(&prev_day, &ref_local), -1);
            assert_eq!(
                offset_secs_at(prev_day.timestamp().as_second()),
                Some(-4 * 3600)
            );
            assert_eq!(offset_secs_at(est.timestamp().as_second()), Some(-5 * 3600));
        });
    }

    #[test]
    fn multithreaded_formatting_is_consistent_and_thread_isolated() {
        let est_secs = parse_rfc3339("2026-03-05T20:42:00Z")
            .unwrap()
            .timestamp()
            .as_second();
        let edt_secs = parse_rfc3339("2026-07-04T02:15:00Z")
            .unwrap()
            .timestamp()
            .as_second();

        let ny = std::thread::spawn(move || {
            with_zone("America/New_York", || {
                (
                    fmt_date_time(&zoned(est_secs).unwrap()),
                    fmt_date_time(&zoned(edt_secs).unwrap()),
                )
            })
        });
        let la = std::thread::spawn(move || {
            with_zone("America/Los_Angeles", || {
                (
                    fmt_date_time(&zoned(est_secs).unwrap()),
                    fmt_date_time(&zoned(edt_secs).unwrap()),
                )
            })
        });
        let sys = std::thread::spawn(move || {
            let tz = zone();
            (
                tz.iana_name().map(str::to_owned),
                fmt_date_time(&zoned(est_secs).unwrap()),
            )
        });
        let main_ny = with_zone("America/New_York", || {
            (
                fmt_date_time(&zoned(est_secs).unwrap()),
                fmt_date_time(&zoned(edt_secs).unwrap()),
            )
        });

        assert_eq!(ny.join().unwrap(), main_ny);
        assert_eq!(
            main_ny,
            (
                "Mar 5, 2026, 3:42 PM".to_owned(),
                "Jul 3, 2026, 10:15 PM".to_owned(),
            )
        );
        assert_eq!(
            la.join().unwrap(),
            (
                "Mar 5, 2026, 12:42 PM".to_owned(),
                "Jul 3, 2026, 7:15 PM".to_owned(),
            )
        );
        let (sys_name, sys_formatted) = sys.join().unwrap();
        assert!(!sys_formatted.is_empty());
        assert_eq!(sys_formatted, fmt_date_time(&zoned(est_secs).unwrap()));
        assert!(sys_name.is_some() || zone() == TimeZone::UTC);
    }

    #[test]
    fn relative_time_matches_desktop_node_en_us() {
        let now = 1_783_131_300_000.0;
        let cases = [
            (0.0, "now"),
            (-499.0, "now"),
            (-500.0, "1 sec. ago"),
            (-1_000.0, "1 sec. ago"),
            (-30_000.0, "30 sec. ago"),
            (-59_499.0, "59 sec. ago"),
            (-59_500.0, "60 sec. ago"),
            (-59_999.0, "60 sec. ago"),
            (-60_000.0, "1 min. ago"),
            (-90_000.0, "2 min. ago"),
            (-300_000.0, "5 min. ago"),
            (-3_599_999.0, "60 min. ago"),
            (-3_600_000.0, "1 hr. ago"),
            (-5_400_000.0, "2 hr. ago"),
            (-7_200_000.0, "2 hr. ago"),
            (-86_399_999.0, "24 hr. ago"),
            (-86_400_000.0, "yesterday"),
            (-129_600_000.0, "2 days ago"),
            (-259_200_000.0, "3 days ago"),
            (499.0, "now"),
            (500.0, "in 1 sec."),
            (1_000.0, "in 1 sec."),
            (30_000.0, "in 30 sec."),
            (59_500.0, "in 60 sec."),
            (60_000.0, "in 1 min."),
            (300_000.0, "in 5 min."),
            (3_600_000.0, "in 1 hr."),
            (7_200_000.0, "in 2 hr."),
            (86_400_000.0, "tomorrow"),
            (259_200_000.0, "in 3 days"),
        ];
        for (delta_ms, expected) in cases {
            assert_eq!(
                relative_time(now + delta_ms, now),
                expected,
                "delta_ms={delta_ms}"
            );
        }
    }

    #[test]
    fn timeline_timestamps_match_desktop_node_en_us() {
        with_zone("America/New_York", || {
            assert_eq!(
                format_timeline_timestamp(Some(1_772_743_320.0)),
                "3:42:00.000 PM"
            );
            assert_eq!(
                format_timeline_timestamp(Some(1_772_743_327.123)),
                "3:42:07.123 PM"
            );
            assert_eq!(
                format_timeline_timestamp(Some(1_772_743_327.005)),
                "3:42:07.005 PM"
            );
            assert_eq!(
                format_timeline_timestamp(Some(1_783_131_300.5)),
                "10:15:00.500 PM"
            );
            assert_eq!(
                format_timeline_timestamp(Some(1_772_743_327.999_9)),
                "3:42:07.999 PM"
            );
            assert_eq!(format_timeline_timestamp(Some(0.0)), "");
            assert_eq!(format_timeline_timestamp(Some(-1.0)), "");
            assert_eq!(format_timeline_timestamp(Some(f64::NAN)), "");
            assert_eq!(format_timeline_timestamp(None), "");
            assert_eq!(
                format_timeline_range(Some(1_772_743_327.123), Some(1_772_743_332.456)),
                "3:42:07.123 PM → 3:42:12.456 PM"
            );
            assert_eq!(
                format_timeline_range(Some(1_772_743_327.123), None),
                "3:42:07.123 PM"
            );
            let z = zoned_ms(1_772_743_327_123).unwrap();
            assert_eq!(fmt_timeline_date_time(&z), "Mar 5, 2026, 3:42:07.123 PM");
        });
    }

    #[test]
    fn system_zone_resolves_tz_env_in_multithreaded_child() {
        if std::env::var("WINGS_LOCALTIME_CHILD").as_deref() == Ok("1") {
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    let b = barrier.clone();
                    std::thread::spawn(move || {
                        b.wait();
                        let tz = zone();
                        let est = parse_rfc3339("2026-03-05T20:42:00Z").unwrap();
                        let edt = parse_rfc3339("2026-07-04T02:15:00Z").unwrap();
                        (
                            tz.iana_name().map(str::to_owned),
                            fmt_date_time(&est),
                            fmt_date_time(&edt),
                        )
                    })
                })
                .collect();
            for h in handles {
                let (name, est, edt) = h.join().unwrap();
                assert_eq!(name.as_deref(), Some("America/New_York"));
                assert_eq!(est, "Mar 5, 2026, 3:42 PM");
                assert_eq!(edt, "Jul 3, 2026, 10:15 PM");
            }
            let tz = zone();
            assert_eq!(tz.iana_name(), Some("America/New_York"));
            let est = parse_rfc3339("2026-03-05T20:42:00Z").unwrap();
            assert_eq!(fmt_date_time(&est), "Mar 5, 2026, 3:42 PM");
            return;
        }

        let exe = std::env::current_exe().expect("current_exe");
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "local_time::tests::system_zone_resolves_tz_env_in_multithreaded_child",
                "--nocapture",
            ])
            .env("WINGS_LOCALTIME_CHILD", "1")
            .env("TZ", "America/New_York")
            .output()
            .expect("spawn child test binary");
        assert!(
            output.status.success(),
            "child test failed (status={}):\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    #[test]
    fn system_zone_probe_print() {
        let tz = zone();
        let current = now();
        assert!(tz.iana_name().is_some() || tz == TimeZone::UTC);
        assert!(!fmt_full_date_time(&current).is_empty());
    }

    #[test]
    fn extreme_timestamps_and_non_finite_values_never_panic_or_saturate_days() {
        for iana in ["UTC", "Pacific/Kiritimati", "Pacific/Niue"] {
            with_zone(iana, || {
                assert!(zoned(i64::MIN).is_none());
                assert!(zoned(i64::MAX).is_none());
                assert!(zoned_ms(i64::MIN).is_none());
                assert!(zoned_ms(i64::MAX).is_none());
                assert!(offset_secs_at(i64::MIN).is_none());
                assert!(offset_secs_at(i64::MAX).is_none());

                let min_z = zoned(Timestamp::MIN.as_second()).unwrap();
                let max_z = zoned(Timestamp::MAX.as_second()).unwrap();
                assert!(!fmt_full_date_time(&min_z).is_empty());
                assert!(!fmt_full_date_time(&max_z).is_empty());
                assert!(days_from(&max_z, &min_z) > 0);
                assert!(days_from(&min_z, &max_z) < 0);

                let pre_epoch = zoned_ms(-500).unwrap();
                assert_eq!(pre_epoch.subsec_nanosecond(), 500_000_000);
                assert!(fmt_timeline_clock(&pre_epoch).contains(".500 "));
            });
        }

        for bad in [
            None,
            Some(0.0),
            Some(-0.0),
            Some(-1.0),
            Some(f64::NAN),
            Some(f64::INFINITY),
            Some(f64::NEG_INFINITY),
            Some(f64::MAX),
            Some(f64::MIN),
            Some(i64::MAX as f64),
        ] {
            assert_eq!(format_timeline_timestamp(bad), "", "bad={bad:?}");
        }

        assert_eq!(relative_time(f64::NAN, 0.0), "");
        assert_eq!(relative_time(0.0, f64::NAN), "");
        assert_eq!(relative_time(f64::INFINITY, 0.0), "");
        assert_eq!(relative_time(f64::NEG_INFINITY, 0.0), "");
        assert_eq!(relative_time(f64::MAX, -f64::MAX), "");
        assert_eq!(relative_time(f64::MAX, 0.0), "");
        assert_eq!(relative_time(0.0, f64::MAX), "");
        assert_eq!(relative_time(1e30, 0.0), "");
        assert_eq!(relative_time(-0.0, 0.0), "now");
        assert!(parse_rfc3339("").is_none());
        assert!(parse_rfc3339("not-a-timestamp\0").is_none());
        assert!(parse_rfc3339("1969-12-31T23:59:59.250Z").is_some());
    }
}
