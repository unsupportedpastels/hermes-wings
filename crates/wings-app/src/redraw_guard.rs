//! Ends a test whose window redraws without end.
//!
//! GPUI's test windows draw again at once while something keeps marking them changed, so such a
//! mistake looks like a hang there; in the app it is a processor core that never rests.

use std::cell::Cell;

use crate::workspace::WingsWorkspace;

/// Far more frames than any test draws.
const MOST_FRAMES: u32 = 5_000;

thread_local! {
    static FRAMES: Cell<u32> = const { Cell::new(0) };
}

/// Counts a frame of this test's thread and fails once they never stop, with what the usual
/// causes looked like.
pub(crate) fn count(ws: &WingsWorkspace) {
    let frames = FRAMES.replace(FRAMES.get() + 1);
    assert!(
        frames < MOST_FRAMES,
        "the window redraws without end: scrolled to {:?} of {:?}, following {}, {} messages, busy {}",
        ws.transcript_scroll.offset(),
        ws.transcript_scroll.max_offset(),
        ws.transcript_follow.is_following_bottom(),
        ws.workspace.transcript.messages.len(),
        ws.workspace.transcript.busy,
    );
}
