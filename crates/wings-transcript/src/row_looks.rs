//! A number per row that changes whenever the row could be drawn at another height.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use crate::model::{ToolCallItem, TranscriptState};
use crate::work_runs::{WorkRun, runs_in};

/// Sums the items, so their order does not matter.
fn unordered<T: Hash>(items: impl Iterator<Item = T>) -> u64 {
    items.fold(0, |sum, item| {
        let mut h = DefaultHasher::new();
        item.hash(&mut h);
        sum.wrapping_add(h.finish())
    })
}

/// Everything but the messages that [`compute_fingerprints`] reads.
pub(crate) fn state_key(state: &TranscriptState) -> u64 {
    let mut h = DefaultHasher::new();
    let ui = &state.connection_ui;
    (
        state.busy,
        state.can_review,
        state.effective_provider_wait().is_some(),
        state.reading_width,
        state.prompt_ui.narrow,
        state.reasoning_collapsed_by_default,
        crate::cards::tool_drawer_prefs(),
        &state.error_ui,
        &state.approval_ui.denying,
        state.artifacts.key(),
        wings_ui::scale::cache_key(),
    )
        .hash(&mut h);
    crate::media_player::hash_view(&mut h);
    let ids = [
        &state.expanded_code_blocks,
        &state.expanded_notices,
        &state.expanded_errors,
        &ui.opened,
        &ui.reissuing,
        &ui.tools_open,
    ];
    ids.map(|set| unordered(set.iter())).hash(&mut h);
    [
        unordered(state.reasoning_overrides.iter()),
        unordered(state.clarify_selections.iter()),
        unordered(state.clarify_drafts.iter()),
        unordered(state.attachment_images.keys()),
        unordered(ui.logos.keys()),
    ]
    .hash(&mut h);
    h.finish()
}

fn hash_tool_call(t: &ToolCallItem, h: &mut impl Hasher) {
    use std::hash::Hash as _;
    (
        &t.id,
        t.status,
        t.expanded,
        &t.title,
        &t.subtitle,
        &t.summary_lines,
        t.delegate_rows.len(),
    )
        .hash(h);
    (
        &t.command,
        t.exit_code,
        &t.stdout,
        &t.stderr,
        &t.inline_diff,
        t.search_hits.len(),
        &t.clarify_qa,
        t.is_warning,
        (t.local_device, t.dismissed, &t.outcome_label),
        &t.args_json,
        &t.result_json,
    )
        .hash(h);
    for hit in &t.search_hits {
        (&hit.title, &hit.url, &hit.snippet).hash(h);
    }
}

/// The looks of the rows from `from` on.
pub(crate) fn compute_fingerprints(
    state: &TranscriptState,
    runs: &[WorkRun],
    mts: &[f32],
    from: usize,
) -> Vec<u64> {
    fingerprints_in(state, runs, mts, from..state.messages.len())
}

pub(super) fn fingerprints_in(
    state: &TranscriptState,
    runs: &[WorkRun],
    mts: &[f32],
    rows: std::ops::Range<usize>,
) -> Vec<u64> {
    let has_pw = state.effective_provider_wait().is_some();
    let has_code = !state.expanded_code_blocks.is_empty();
    let mut out = Vec::with_capacity(rows.len());
    for idx in rows {
        let m = &state.messages[idx];
        let mut h = DefaultHasher::new();
        let notice_expanded = !state.expanded_notices.is_empty()
            && if m.id.is_empty() {
                state.expanded_notices.contains(&format!("msg-{idx}-"))
            } else {
                state.expanded_notices.contains(&m.id)
            };
        (
            &m.id,
            m.role,
            m.content.len(),
            &m.content,
            m.streaming,
            &m.branch_label,
            mts[idx].to_bits(),
            notice_expanded,
            &m.notice_detail,
            &m.notice_kind,
            state.is_error_expanded_at(idx, &m.id),
            m.error_card.as_ref().map(|c| (c, &state.error_ui)),
        )
            .hash(&mut h);
        crate::chat_cards::hash_cards(m, state, &mut h);
        crate::media_player::hash_row(m, &mut h);
        // The words of a timestamp change with the clock, never the height of its line.
        (
            m.timestamp.is_some(),
            m.facts.end,
            m.facts.answers_delivered,
            m.facts.seconds,
            m.facts.editing,
            m.facts.whole,
            &m.fork,
            &m.reactions.chips,
            m.legacy_process_notice,
        )
            .hash(&mut h);
        state.reading_width.hash(&mut h);
        state.prompt_ui.narrow.hash(&mut h);
        wings_ui::scale::cache_key().hash(&mut h);
        crate::cards::tool_drawer_prefs().hash(&mut h);
        for run in runs_in(runs, idx) {
            let head = (idx == run.start).then(|| (run.at, run.seconds(&state.messages)));
            let to = (idx + 1 == run.end).then_some(run.to);
            (head, run.expanded, run.end - idx, to).hash(&mut h);
        }
        m.reply_to
            .as_ref()
            .map(|r| (&r.message_id, &r.author, &r.excerpt, r.unavailable))
            .hash(&mut h);
        m.reasoning_summary
            .as_ref()
            .map(|rs| {
                let prose = m.error_card.is_none() && !m.content.trim().is_empty();
                let live = crate::view::wait_anim::is_reasoning_streaming(idx, m, state, prose);
                let exp = state.is_reasoning_expanded(m, live);
                (rs.len(), rs, exp)
            })
            .hash(&mut h);
        for t in &m.tool_calls {
            hash_tool_call(t, &mut h);
        }
        m.tool_calls.len().hash(&mut h);
        (m.clock.is_some(), &m.saved_jobs).hash(&mut h);
        if let Some(a) = &m.approval {
            (&a.id, a.waiting, a.position, a.total, a.hide_activity).hash(&mut h);
            state.approval_ui.is_denying(&a.id).hash(&mut h);
        }
        if let Some(c) = &m.clarify {
            (
                &c.id,
                c.prompt.len(),
                c.questions.len(),
                state.clarify_selections.get(&c.id),
            )
                .hash(&mut h);
            let mut dx = 0_u64;
            for ((cid, qid), txt) in &state.clarify_drafts {
                if cid == &c.id {
                    let mut dh = DefaultHasher::new();
                    (qid, txt).hash(&mut dh);
                    dx ^= dh.finish();
                }
            }
            dx.hash(&mut h);
        }
        for att in &m.attachments {
            (
                &att.id,
                att.is_image,
                att.is_image && state.attachment_images.contains_key(&att.id),
            )
                .hash(&mut h);
        }
        if m.streaming || m.reasoning_summary.is_some() {
            (state.busy, has_pw).hash(&mut h);
        }
        if has_code {
            let id_opt = (!m.id.is_empty()).then_some(m.id.as_str());
            let mut cx = 0_u64;
            for key in &state.expanded_code_blocks {
                let hit = match (id_opt, key.rsplit_once(":code:")) {
                    (Some(id), Some((scope, _))) => scope == id,
                    _ => true,
                };
                if hit {
                    let mut kh = DefaultHasher::new();
                    key.hash(&mut kh);
                    cx ^= kh.finish();
                }
            }
            cx.hash(&mut h);
        }
        out.push(h.finish());
    }
    out
}
