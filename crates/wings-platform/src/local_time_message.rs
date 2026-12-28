//! Message hover timestamp and sidebar tooltip formatting, mirroring Desktop's
//! `components/assistant-ui/thread/timestamp.ts:39-61` and `message-hover-time.tsx:31-35`.

use super::{
    days_from, fmt_clock, fmt_clock_24, month_long, month_short, relative_time, weekday_long,
    zoned_ms,
};
use jiff::Zoned;

#[cfg(test)]
use std::cell::Cell;

#[cfg(test)]
thread_local! {
    static CLOCK_24_OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Temporarily override both local time zone and 12/24-hour clock on the current thread for tests.
#[cfg(test)]
pub fn with_zone_and_clock<R>(iana: &str, hour_24: bool, f: impl FnOnce() -> R) -> R {
    struct RestoreClock(Option<bool>);
    impl Drop for RestoreClock {
        fn drop(&mut self) {
            CLOCK_24_OVERRIDE.with(|slot| slot.set(self.0.take()));
        }
    }
    let prev = CLOCK_24_OVERRIDE.with(|slot| slot.replace(Some(hour_24)));
    let _guard = RestoreClock(prev);
    super::with_zone(iana, f)
}

/// Returns `true` when the active locale tag uses a 24-hour clock (matching `Intl.DateTimeFormat`).
pub fn prefers_24_hour_for_locale(raw: &str) -> bool {
    let base = raw
        .trim()
        .split(['.', '@'])
        .next()
        .unwrap_or("")
        .replace('-', "_");
    if base.is_empty() {
        return false;
    }
    let lower = base.to_ascii_lowercase();
    if matches!(lower.as_str(), "c" | "posix") {
        return true;
    }
    !matches!(
        lower.as_str(),
        "en" | "en_us"
            | "en_au"
            | "en_ca"
            | "en_in"
            | "en_my"
            | "en_nz"
            | "en_ph"
            | "en_sg"
            | "es_us"
            | "fil"
            | "tl"
    )
}

/// Whether the process locale prefers a 24-hour clock (`LC_ALL` > `LC_TIME` > `LANG`; defaults 12h).
pub fn prefers_24_hour_clock() -> bool {
    #[cfg(test)]
    if let Some(h24) = CLOCK_24_OVERRIDE.with(Cell::get) {
        return h24;
    }
    for var in ["LC_ALL", "LC_TIME", "LANG"] {
        if let Ok(val) = std::env::var(var)
            && !val.trim().is_empty()
        {
            return prefers_24_hour_for_locale(&val);
        }
    }
    false
}

fn fmt_clock_for(z: &Zoned, hour_24: bool) -> String {
    if hour_24 {
        fmt_clock_24(z)
    } else {
        fmt_clock(z)
    }
}

/// Mirrors `formatMessageTimestamp` (`components/assistant-ui/thread/timestamp.ts:39-61`).
///
/// Uses calendar-day deltas in the local time zone so midnight and DST transitions (23h/25h days)
/// stay exact. Matches the pin's `fmtDayTime` fallback (omitting the year outside today/yesterday).
pub fn format_message_timestamp(target_ms: i64, now_ms: i64, include_today_prefix: bool) -> String {
    if target_ms <= 0 || now_ms <= 0 {
        return String::new();
    }
    let (Some(target), Some(now_z)) = (zoned_ms(target_ms), zoned_ms(now_ms)) else {
        return String::new();
    };
    let clk = fmt_clock_for(&target, prefers_24_hour_clock());
    match days_from(&now_z, &target) {
        0 if include_today_prefix => format!("Today, {clk}"),
        0 => clk,
        1 => format!("Yesterday, {clk}"),
        _ => format!("{} {}, {clk}", month_short(target.month()), target.day()),
    }
}

/// Mirrors `HoverTimeDetail` (`components/assistant-ui/thread/message-hover-time.tsx:31-35`).
///
/// Within 24 hours prepends `"{relativeTime} · "` before the full local weekday/date/time.
pub fn format_hover_time_detail(target_ms: i64, now_ms: i64) -> String {
    const DAY_MS: i64 = 86_400_000;
    if target_ms <= 0 {
        return String::new();
    }
    let Some(z) = zoned_ms(target_ms) else {
        return String::new();
    };
    let full = format!(
        "{}, {} {}, {} at {}",
        weekday_long(z.weekday()),
        month_long(z.month()),
        z.day(),
        z.year(),
        fmt_clock_for(&z, prefers_24_hour_clock())
    );
    if now_ms > 0 && now_ms.saturating_sub(target_ms) < DAY_MS {
        let rel = relative_time(target_ms as f64, now_ms as f64);
        if !rel.is_empty() {
            return format!("{rel} · {full}");
        }
    }
    full
}
