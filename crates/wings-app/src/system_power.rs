//! What changes while the computer runs on its battery.

use std::time::{Duration, Instant};

use gpui::{App, Global};

/// On battery, checks that only repair a missed event run this much less often
/// (`BATTERY_POLL_MULTIPLIER`).
const BATTERY_FACTOR: u32 = 4;
const BATTERY_READ_EVERY: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Default)]
pub(crate) struct Battery {
    pub(crate) in_use: bool,
    read_at: Option<Instant>,
}

impl Global for Battery {}

/// Looks at the battery again when the last look is old.
pub(crate) fn read_battery(now: Instant, cx: &mut App) {
    read_battery_with(now, wings_platform::power::on_battery, cx);
}

fn read_battery_with(now: Instant, read: impl FnOnce() -> bool, cx: &mut App) {
    let old = |at: Instant| now.saturating_duration_since(at) >= BATTERY_READ_EVERY;
    if cx
        .try_global::<Battery>()
        .is_none_or(|b| b.read_at.is_none_or(old))
    {
        cx.set_global(Battery {
            in_use: read(),
            read_at: Some(now),
        });
    }
}

/// `gap` between two checks that only repair a missed event, longer on battery. A gateway without
/// push events has no other way to report a change, so its checks keep their pace.
pub(crate) fn repair_gap(gap: Duration, pushes: bool, cx: &App) -> Duration {
    gap_on(gap, pushes, battery_in_use(cx))
}

pub(crate) fn battery_in_use(cx: &App) -> bool {
    cx.try_global::<Battery>().is_some_and(|b| b.in_use)
}

pub(crate) const fn gap_on(gap: Duration, pushes: bool, battery: bool) -> Duration {
    if battery && pushes {
        gap.saturating_mul(BATTERY_FACTOR)
    } else {
        gap
    }
}

#[cfg(test)]
#[path = "system_power_tests.rs"]
mod tests;
