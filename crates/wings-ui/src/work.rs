//! Counts the drawing work done on this thread, so tests can hold it to what a change needs.

use std::cell::Cell;

/// Totals since the thread started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Work {
    /// Transcript rows turned into elements.
    pub rows_built: u64,
    /// Rows of the chat turned into display messages.
    pub rows_projected: u64,
    /// Durable reply targets copied out of the finished part for a temporary tail.
    pub reply_targets_copied: u64,
    /// Markdown parses, and the bytes they read.
    pub parses: u64,
    pub parsed_bytes: u64,
    /// Paragraphs, lists and other blocks of long messages that were built.
    pub blocks_built: u64,
    /// Rows whose place in the chat was worked out.
    pub rows_planned: u64,
    /// Times the sidebar, the chat, the status bar and the whole window were put together.
    pub sidebar_builds: u64,
    pub chat_builds: u64,
    pub status_bar_builds: u64,
    pub window_builds: u64,
    /// Hover action bars whose buttons were built and laid out.
    pub bars_built: u64,
    /// Text runs/blocks passed through shaping or text layout on this thread.
    pub lines_shaped: u64,
    /// Transcript text runs/blocks passed through shaping or text layout on this thread.
    pub transcript_lines_shaped: u64,
    /// Raw rows hashed, candidate rows materialized and messages visited on reaction sync.
    pub reaction_rows_hashed: u64,
    pub reaction_candidates: u64,
    pub reaction_setters: u64,
}

thread_local! {
    static WORK: Cell<Work> = const { Cell::new(Work {
        rows_built: 0,
        rows_projected: 0,
        reply_targets_copied: 0,
        parses: 0,
        parsed_bytes: 0,
        blocks_built: 0,
        rows_planned: 0,
        sidebar_builds: 0,
        chat_builds: 0,
        status_bar_builds: 0,
        window_builds: 0,
        bars_built: 0,
        lines_shaped: 0,
        transcript_lines_shaped: 0,
        reaction_rows_hashed: 0,
        reaction_candidates: 0,
        reaction_setters: 0,
    }) };
}

/// Adds to the totals.
pub fn count(add: impl FnOnce(&mut Work)) {
    let mut work = WORK.get();
    add(&mut work);
    WORK.set(work);
}

/// Records one transcript text run or block passed through shaping or text layout.
pub fn count_transcript_shape() {
    count(|w| {
        w.lines_shaped += 1;
        w.transcript_lines_shaped += 1;
    });
}

/// The totals so far.
pub fn so_far() -> Work {
    WORK.get()
}
