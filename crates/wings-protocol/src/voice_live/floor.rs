//! Who is talking. Desktop `lib/voice-live-floor.ts`.

use super::Ms;

/// Words this recent mean the user still talks.
const USER_ACTIVE_MS: Ms = 800;
const AFTER_VOICE_MS: Ms = 600;
/// Longer, so the voice's own answer to the user is not talked over.
const AFTER_USER_MS: Ms = 1_500;
const PROGRESS_FIRST_MS: Ms = 12_000;
const PROGRESS_EVERY_MS: Ms = 20_000;
const MAX_DOUBLINGS: u32 = 2;

#[derive(Debug, Default)]
pub(super) struct Floor {
    user: bool,
    voice: bool,
    user_at: Option<Ms>,
    voice_at: Option<Ms>,
}

fn since(at: Option<Ms>, now: Ms) -> Ms {
    at.map_or(Ms::MAX, |at| now.saturating_sub(at))
}

impl Floor {
    pub fn user_heard(&mut self, now: Ms) {
        self.user_at = Some(now);
    }

    pub fn user_speaking(&mut self, speaking: bool, now: Ms) {
        self.user = speaking;
        self.user_at = Some(now);
    }

    pub fn voice_speaking(&mut self, speaking: bool, now: Ms) {
        self.voice = speaking;
        self.voice_at = Some(now);
    }

    pub const fn voice(&self) -> bool {
        self.voice
    }

    pub fn user_talks(&self, now: Ms) -> bool {
        self.user || since(self.user_at, now) < USER_ACTIVE_MS
    }

    /// Nobody speaks, and nobody has for long enough that a reply can start.
    pub fn free(&self, now: Ms) -> bool {
        !self.user_talks(now)
            && !self.voice
            && since(self.voice_at, now) >= AFTER_VOICE_MS
            && since(self.user_at, now) >= AFTER_USER_MS
    }

    pub fn quiet_for(&self, now: Ms) -> Ms {
        if self.user_talks(now) || self.voice {
            return 0;
        }
        since(self.user_at, now).min(since(self.voice_at, now))
    }
}

/// When a silent task is due another spoken line. An unchanged status waits longer each time.
#[derive(Debug, Default)]
pub(super) struct Cadence {
    last: Option<(Ms, Option<String>)>,
    repeats: u32,
}

impl Cadence {
    pub fn due(&self, now: Ms, quiet: Ms, note: Option<&str>) -> bool {
        if quiet < PROGRESS_FIRST_MS {
            return false;
        }
        let Some((at, last)) = &self.last else {
            return true;
        };
        let doublings = if last.as_deref() == note {
            (self.repeats + 1).min(MAX_DOUBLINGS)
        } else {
            0
        };
        now.saturating_sub(*at) >= PROGRESS_EVERY_MS << doublings
    }

    pub fn said(&mut self, now: Ms, note: Option<&str>) {
        let same = matches!(&self.last, Some((_, last)) if last.as_deref() == note);
        self.repeats = if same { self.repeats + 1 } else { 0 };
        self.last = Some((now, note.map(str::to_owned)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unchanged_status_is_said_less_and_less_often() {
        let mut c = Cadence::default();
        assert!(!c.due(5_000, 5_000, None) && c.due(12_000, 12_000, None));
        c.said(12_000, None);
        assert!(!c.due(51_999, 40_000, None) && c.due(52_000, 40_000, None));
        assert!(c.due(32_000, 20_000, Some("reading")), "a new status");
        c.said(52_000, None);
        assert!(!c.due(131_999, 80_000, None) && c.due(132_000, 80_000, None));
    }

    #[test]
    fn a_reply_waits_for_quiet() {
        let mut f = Floor::default();
        assert!(f.free(0));
        f.user_speaking(true, 0);
        assert!(!f.free(9_000) && f.quiet_for(9_000) == 0);
        f.user_speaking(false, 9_000);
        assert!(!f.free(10_499) && f.free(10_500));
        f.voice_speaking(true, 10_500);
        f.voice_speaking(false, 11_000);
        assert!(!f.free(11_599) && f.free(11_600));
        assert_eq!(f.quiet_for(12_000), 1_000);
    }
}
