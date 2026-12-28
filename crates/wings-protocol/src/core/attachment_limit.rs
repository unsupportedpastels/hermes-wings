//! The user's largest attachment ("Max attachment size" in Settings → Chat).
//! One value per process; `wings-app` loads and saves it.

use std::sync::atomic::{AtomicU32, Ordering};

pub const DEFAULT_MB: u32 = 16;
const MIN_MB: f64 = 1.0;
const MAX_MB: f64 = 4096.0;
static MAX: AtomicU32 = AtomicU32::new(DEFAULT_MB);

/// Rounds and bounds a typed size exactly as Hermes Desktop does.
pub fn clamp_mb(mb: f64) -> u32 {
    if mb.is_finite() {
        mb.round().clamp(MIN_MB, MAX_MB) as u32
    } else {
        DEFAULT_MB
    }
}
pub fn set_max_mb(mb: u32) {
    MAX.store(clamp_mb(f64::from(mb)), Ordering::Relaxed);
}
pub fn max_mb() -> u32 {
    MAX.load(Ordering::Relaxed)
}
/// The largest file that may be attached or read into the page.
pub fn max_bytes() -> usize {
    usize::try_from(u64::from(max_mb()) << 20).unwrap_or(usize::MAX)
}
/// The gateway keeps its own 25 MB image cap, so the setting only lowers it.
pub fn image_bytes(cap: usize) -> usize {
    if max_mb() < DEFAULT_MB {
        cap.min(max_bytes())
    } else {
        cap
    }
}

#[cfg(test)]
mod tests {
    use super::clamp_mb;

    #[test]
    fn clamps_like_hermes_desktop() {
        for (typed, want) in [
            (0.0, 1),
            (-5.0, 1),
            (1.4, 1),
            (1.5, 2),
            (64.0, 64),
            (9999.0, 4096),
            (f64::NAN, 16),
            (f64::INFINITY, 16),
        ] {
            assert_eq!(clamp_mb(typed), want, "{typed}");
        }
    }
}
