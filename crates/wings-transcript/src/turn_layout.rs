//! Which blocks of a turn are drawn, and the gap above each one.
//!
//! Desktop spaces a reply by what sits next to what (`thread/redesign.css:1429-1583`,
//! `styles.css:546-549`): activity rows hug each other, and prose or a diff card stands clear
//! of them. The view, the row windowing and the reply anchors all read this one plan.

use gpui::{Div, ParentElement, Styled, div, prelude::FluentBuilder};
use wings_tokens::generated::spacing;
use wings_ui::scale::px;

use crate::cards::PORTAL_TURN_BLOCK_GAP_PX;
use crate::model::{MessageRole, ToolCallItem, TranscriptMessage};
use crate::turn_work::TURN_WORK_BLOCK_GAP_PX;
use crate::work_runs::{WorkRun, has_text, has_thought, runs_in};

/// Gap between two neighbouring pieces of reply text (`--paragraph-gap`, `12px`).
pub(crate) const PROSE_GAP_PX: f32 = 12.0;

/// What a drawn block is, for spacing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlockKind {
    /// A thought or a delegated task list.
    Activity,
    /// A `Worked` line, which heads what follows it.
    Line,
    /// A plain tool row; a run of them sits on the tool-row gap.
    Tool,
    /// Reply text, an image or a question card.
    Content,
    /// The picture a call makes. The text below it follows directly.
    Picture,
    /// An open diff, which keeps the wide gap whatever sits next to it.
    Diff,
}

/// Gap between two blocks of one reply.
pub(crate) fn block_gap(prev: BlockKind, next: BlockKind) -> f32 {
    use BlockKind::{Content, Diff, Line, Picture, Tool};
    match (prev, next) {
        (Line, _) | (_, Line) => PORTAL_TURN_BLOCK_GAP_PX,
        (Picture, Content) => 0.0,
        (Tool, Tool) => spacing::TOOL_ROW_GAP,
        (Content, Content) => PROSE_GAP_PX,
        (Content | Diff, _) | (_, Content | Diff) => PORTAL_TURN_BLOCK_GAP_PX,
        _ => TURN_WORK_BLOCK_GAP_PX,
    }
}

/// Stacks the drawn blocks of one reply, each on its own gap.
pub(crate) struct BlockStack {
    column: Div,
    last: Option<BlockKind>,
}

impl BlockStack {
    pub(crate) fn new() -> Self {
        Self {
            column: div().flex().flex_col().w_full().min_w_0(),
            last: None,
        }
    }

    pub(crate) fn push(&mut self, kind: BlockKind, el: Div) {
        let prev = self.last.replace(kind);
        let top = prev.map_or(0.0, |prev| block_gap(prev, kind));
        let el = el.when(top > 0.0, |el| el.mt(px(top)));
        self.column = std::mem::replace(&mut self.column, div()).child(el);
    }

    /// The stacked blocks, or `None` when nothing was drawn.
    pub(crate) fn finish(self) -> Option<Div> {
        self.last.map(|_| self.column)
    }
}

/// True for a call that is the turn's result rather than a step towards it, so it stays on
/// screen when the work folds (`lib/tool-render-class.ts` `VISIBLE_WHEN_WORK_FOLDED`).
pub(crate) fn stays_when_folded(item: &ToolCallItem) -> bool {
    match item.name.as_str() {
        "image_generate" | "manage_catalog" | "set_theme" | "setup_beat" => true,
        // A pending offer and a directory answer are cards; a settled receipt is work.
        "manage_connections" | "manage_connections:card" => {
            item.result_json.is_none()
                || wings_protocol::core::tool_title::tool_arg_text(
                    item.result_json.as_deref(),
                    &["said"],
                )
                .is_some()
        }
        _ => item.picture.is_some(),
    }
}

/// True for a tool whose result is a diff.
pub fn is_file_edit(name: &str) -> bool {
    matches!(name, "edit_file" | "patch" | "write_file")
}

/// True for an edit whose diff is on screen. It reads as part of the reply: full strength and the
/// wide gap. A closed one is a row like any other (`styles.css:2646-2702`).
pub(crate) fn is_open_edit(item: &ToolCallItem) -> bool {
    let hidden = crate::cards::tool_drawer_prefs().summary_only(item);
    is_file_edit(&item.name) && item.expanded && !hidden
}

/// True for a call drawn on its own, never as a step of a run (`lib/tool-render-class.ts:36-56`).
pub(crate) fn stands_alone(name: &str) -> bool {
    let card = matches!(
        name,
        "clarify"
            | "image_generate"
            | "manage_catalog"
            | "manage_connections"
            | "set_theme"
            | "setup_beat"
    );
    card || is_file_edit(name) || name.starts_with("connectors__")
}

/// Spacing kind of one tool call.
pub(crate) fn tool_kind(item: &ToolCallItem) -> BlockKind {
    if item.picture.is_some() {
        BlockKind::Picture
    } else if is_open_edit(item) {
        BlockKind::Diff
    } else if !item.delegate_rows.is_empty() || stands_alone(&item.name) {
        BlockKind::Activity
    } else {
        BlockKind::Tool
    }
}

/// A footer still needs a message even when the note and calls above it fold.
pub(crate) fn has_footer_card(msg: &TranscriptMessage) -> bool {
    !msg.connections.is_empty()
        || !msg.saved_jobs.is_empty()
        || !msg.changed_files.is_empty()
        || msg.fork.is_some()
        || msg.branch_label.is_some()
        || msg.facts.end != crate::turn_facts::ReplyEnd::Finished
}

pub(crate) fn folds_note(row: usize, runs: &[WorkRun]) -> bool {
    runs.iter().any(|r| !r.expanded && r.holds_note(row))
}

pub(crate) fn folds_thought(row: usize, runs: &[WorkRun]) -> bool {
    runs.iter().any(|r| !r.expanded && r.holds_thought(row))
}

pub(crate) fn folds_call(row: usize, n: usize, call: &ToolCallItem, runs: &[WorkRun]) -> bool {
    runs.iter().any(|r| !r.expanded && r.holds_call(row, n)) && !stays_when_folded(call)
}

/// The run whose line is drawn above call `n` of message `row`.
fn line_at(row: usize, n: usize, runs: &[WorkRun]) -> Option<&WorkRun> {
    runs.iter().find(|r| r.start == row && r.at == Some(n))
}

/// Message `row` without what its `runs` fold away, and the runs whose lines are drawn between its
/// calls, each with the place among the calls left that it goes above.
pub(crate) fn folded_message<'a>(
    msg: &TranscriptMessage,
    row: usize,
    runs: &'a [WorkRun],
) -> (TranscriptMessage, Vec<(usize, &'a WorkRun)>) {
    let mut kept = msg.clone();
    let mut lines = Vec::new();
    if folds_thought(row, runs) {
        kept.reasoning_summary = None;
    }
    if folds_note(row, runs) {
        kept.content.clear();
    }
    kept.tool_calls.clear();
    for (n, call) in msg.tool_calls.iter().enumerate() {
        let line = line_at(row, n, runs);
        lines.extend(line.map(|run| (kept.tool_calls.len(), run)));
        if !folds_call(row, n, call, runs) {
            kept.tool_calls.push(call.clone());
        }
    }
    (kept, lines)
}

/// Spacing kinds of the blocks `msg` draws, top to bottom.
pub(crate) fn message_blocks(msg: &TranscriptMessage) -> Vec<BlockKind> {
    blocks_of(msg, 0, &[])
}

/// [`message_blocks`] of message `row` with its `runs` of work. A line above it is not counted.
pub(crate) fn blocks_of(msg: &TranscriptMessage, row: usize, runs: &[WorkRun]) -> Vec<BlockKind> {
    let mut out = Vec::with_capacity(2 + msg.tool_calls.len());
    if has_thought(msg) && !folds_thought(row, runs) {
        out.push(BlockKind::Activity);
    }
    if has_text(msg) && !folds_note(row, runs) {
        out.push(BlockKind::Content);
    }
    for (n, call) in msg.tool_calls.iter().enumerate() {
        out.extend(line_at(row, n, runs).map(|_| BlockKind::Line));
        if !call.dismissed && !folds_call(row, n, call, runs) {
            out.push(tool_kind(call));
        }
    }
    if msg.approval.is_some() || msg.clarify.is_some() || has_footer_card(msg) {
        out.push(BlockKind::Content);
    }
    out
}

/// Gap between two neighbouring assistant messages of one reply.
pub(crate) fn assistant_pair_gap(prev: &TranscriptMessage, curr: &TranscriptMessage) -> f32 {
    match (message_blocks(prev).last(), message_blocks(curr).first()) {
        (Some(&a), Some(&b)) => block_gap(a, b),
        _ => TURN_WORK_BLOCK_GAP_PX,
    }
}

/// True for the message that carries its reply's action bar. Desktop holds a whole reply in one
/// message, so the bar comes once, after its last text, and only when the turn is over.
pub(crate) fn ends_reply(msgs: &[TranscriptMessage], idx: usize) -> bool {
    let rest = msgs.get(idx + 1..).unwrap_or_default();
    let mut rest = rest.iter().take_while(|m| m.role == MessageRole::Assistant);
    let live = msgs.get(idx).is_some_and(|m| m.turn_live);
    !live && !rest.any(|m| m.streaming || crate::view::assistant_shows_hover_actions(m))
}

/// How one message is drawn this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct RowPlan {
    /// The run whose `Worked` line is drawn above this message, with the line's top margin.
    pub(crate) summary: Option<(WorkRun, f32)>,
    /// A line is drawn between the calls of this message.
    pub(crate) inside: bool,
    /// Up to where messages with nothing to show are behind the last line of this message.
    pub(crate) behind: usize,
    /// Some of the message's work is folded away or has a line between its calls.
    pub(crate) partial: bool,
    /// False when folding leaves nothing of the message.
    pub(crate) shown: bool,
    /// Gap above the message.
    pub(crate) top: f32,
}

/// The messages with nothing to show that are behind the last line of message `row`.
pub(crate) fn rows_behind(plans: &[RowPlan], row: usize) -> impl Iterator<Item = usize> {
    (row..plans[row].behind).filter(|&i| !plans[i].shown)
}

/// Plans every message of `msgs` against its folded and open runs of work.
pub(crate) fn plan_rows(msgs: &[TranscriptMessage], runs: &[WorkRun]) -> Vec<RowPlan> {
    let mut out = Vec::with_capacity(msgs.len());
    let mut turns = runs.chunk_by(|a, b| a.turn == b.turn).peekable();
    // Last drawn block of the reply so far, while a reply with lines is being walked.
    let mut tail: Option<BlockKind> = None;
    for (idx, msg) in msgs.iter().enumerate() {
        if turns.next_if(|t| t[0].turn.1 <= idx).is_some() {
            tail = None;
        }
        let Some(turn) = turns.peek().filter(|t| t[0].turn.0 <= idx) else {
            out.push(RowPlan {
                shown: true,
                top: crate::view::message_top_margin(idx, msgs),
                ..RowPlan::default()
            });
            continue;
        };
        let here = runs_in(turn, idx);
        let begun = here.iter().filter(|r| r.start == idx);
        let gap = |tail: Option<BlockKind>, next: BlockKind| match tail {
            Some(prev) => block_gap(prev, next),
            None => crate::view::message_top_margin(turn[0].turn.0, msgs),
        };
        let above = begun.clone().find(|r| r.at.is_none());
        let summary = above.map(|run| (*run, gap(tail, BlockKind::Line)));
        if summary.is_some() {
            tail = Some(BlockKind::Line);
        }
        let blocks = blocks_of(msg, idx, here);
        let shown = !blocks.is_empty() || turn.iter().all(|r| r.expanded);
        // Tool rounds become parts of one bubble on reload (hydration.ts).
        // Keep the line as the previous block across hidden rows, but don't
        // add its clearance again between the steps it opens onto.
        let top = match blocks.first() {
            Some(&next) => gap(tail, next),
            None => TURN_WORK_BLOCK_GAP_PX,
        };
        tail = blocks.last().copied().or(tail);
        let inside = begun.clone().any(|r| r.at.is_some());
        out.push(RowPlan {
            summary,
            inside,
            behind: begun.map(|r| r.until).max().unwrap_or(0),
            partial: inside || here.iter().any(|r| !r.expanded),
            shown,
            top: if shown { top } else { 0.0 },
        });
    }
    out
}

#[cfg(test)]
#[path = "turn_layout_tests.rs"]
mod tests;
