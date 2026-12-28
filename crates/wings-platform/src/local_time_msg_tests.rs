use super::*;

const fn ms(secs: i64) -> i64 {
    secs * 1_000
}

#[test]
fn message_timestamp_matches_desktop_rules_in_utc_12h_and_24h() {
    // Fixed reference: 2026-12-18T00:00:00Z (Friday midnight UTC).
    let now = ms(1_797_552_000);
    with_zone_and_clock("UTC", false, || {
        // 1 minute earlier = Thursday 2026-12-17 23:59 -> Yesterday (matches Desktop pair-01).
        assert_eq!(
            format_message_timestamp(ms(1_797_551_940), now, false),
            "Yesterday, 11:59 PM"
        );
        assert_eq!(
            format_message_timestamp(ms(1_797_551_940), now, true),
            "Yesterday, 11:59 PM"
        );
        // Same calendar day (midnight 00:00:00Z): clock only for hover, "Today, " for sidebar.
        assert_eq!(format_message_timestamp(now, now, false), "12:00 AM");
        assert_eq!(format_message_timestamp(now, now, true), "Today, 12:00 AM");
        // Afternoon same day: 2026-12-18T15:27:00Z vs 2026-12-18T18:00:00Z.
        let pm_now = now + ms(18 * 3600);
        let pm_msg = now + ms(15 * 3600 + 27 * 60);
        assert_eq!(format_message_timestamp(pm_msg, pm_now, false), "3:27 PM");
        assert_eq!(
            format_message_timestamp(pm_msg, pm_now, true),
            "Today, 3:27 PM"
        );
        // 2 days earlier (this year): Desktop `timestamp.ts:60` uses `fmtDayTime` (no year).
        assert_eq!(
            format_message_timestamp(now - ms(48 * 3600 - 60), now, false),
            "Dec 16, 12:01 AM"
        );
        // Older year (2025-09-28T15:27:00Z): pin `timestamp.ts:60` still uses `fmtDayTime` (no year).
        assert_eq!(
            format_message_timestamp(ms(1_759_073_220), now, false),
            "Sep 28, 3:27 PM"
        );
        // Invalid timestamps return empty.
        assert_eq!(format_message_timestamp(0, now, false), "");
        assert_eq!(format_message_timestamp(-1000, now, false), "");
        // Tooltip detail: within 24h includes relative age + " · " + full date; past 24h omits age.
        assert_eq!(
            format_hover_time_detail(ms(1_797_551_940), now),
            "1 min. ago · Thursday, December 17, 2026 at 11:59 PM"
        );
        assert_eq!(
            format_hover_time_detail(ms(1_797_551_940) - ms(86_400), now),
            "Wednesday, December 16, 2026 at 11:59 PM"
        );
    });

    with_zone_and_clock("UTC", true, || {
        assert_eq!(
            format_message_timestamp(ms(1_797_551_940), now, false),
            "Yesterday, 23:59"
        );
        assert_eq!(format_message_timestamp(now, now, false), "00:00");
        assert_eq!(format_message_timestamp(now, now, true), "Today, 00:00");
        assert_eq!(
            format_hover_time_detail(ms(1_797_551_940), now),
            "1 min. ago · Thursday, December 17, 2026 at 23:59"
        );
    });
}

#[test]
fn message_timestamp_crosses_midnight_and_dst_in_local_zone() {
    // 2026-12-18T00:00:00Z is 2026-12-17 19:00 EST in America/New_York (same day as 18:59 EST!).
    let now = ms(1_797_552_000);
    with_zone_and_clock("America/New_York", false, || {
        assert_eq!(
            format_message_timestamp(ms(1_797_551_940), now, false),
            "6:59 PM"
        );
        // Spring forward: 2026-03-08 02:00 EST -> 03:00 EDT (23-hour day).
        // 2026-03-07 23:30 EST = 2026-03-08T04:30:00Z (1772944200).
        // 2026-03-08 03:30 EDT = 2026-03-08T07:30:00Z (1772955000).
        let before_spring = parse_rfc3339("2026-03-08T04:30:00Z")
            .unwrap()
            .timestamp()
            .as_millisecond();
        let after_spring = parse_rfc3339("2026-03-08T07:30:00Z")
            .unwrap()
            .timestamp()
            .as_millisecond();
        assert_eq!(
            format_message_timestamp(before_spring, after_spring, false),
            "Yesterday, 11:30 PM"
        );
        // Fall back: 2026-11-01 02:00 EDT -> 01:00 EST (25-hour day).
        // 2026-10-31 23:30 EDT = 2026-11-01T03:30:00Z.
        // 2026-11-01 01:30 EST = 2026-11-01T06:30:00Z.
        let before_fall = parse_rfc3339("2026-11-01T03:30:00Z")
            .unwrap()
            .timestamp()
            .as_millisecond();
        let after_fall = parse_rfc3339("2026-11-01T06:30:00Z")
            .unwrap()
            .timestamp()
            .as_millisecond();
        assert_eq!(
            format_message_timestamp(before_fall, after_fall, false),
            "Yesterday, 11:30 PM"
        );
        // Across the 25-hour day into 2026-11-02 00:15 EST: 2026-10-31 is 2 days prior (not 1).
        let next_day = parse_rfc3339("2026-11-02T05:15:00Z")
            .unwrap()
            .timestamp()
            .as_millisecond();
        assert_eq!(
            format_message_timestamp(before_fall, next_day, false),
            "Oct 31, 11:30 PM"
        );
    });
}
