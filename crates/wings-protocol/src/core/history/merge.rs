//! Live-turn retention, snapshot/tail turn preservation, and mid-turn deduplication for `History`.
#[path = "same_turn_tool.rs"]
mod same_turn_tool;
use self::same_turn_tool::TurnMatch;
pub(super) use self::same_turn_tool::{drop_rows_before_page, take_over};
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
#[path = "same_turn_tool_tests.rs"]
mod same_turn_tool_tests;

struct ToolIndex(HashMap<String, Vec<usize>>);

impl ToolIndex {
    fn build(rows: &[Row], start: usize) -> Self {
        let mut map: HashMap<String, Vec<usize>> = HashMap::new();
        for (rel, r) in rows.get(start..).into_iter().flatten().enumerate() {
            if r.role == "tool"
                && let Some(id) = row_tool_call_id(r)
            {
                map.entry(id.to_owned()).or_default().push(start + rel);
            }
        }
        Self(map)
    }

    fn find_from(&self, start: usize, id: &str) -> Option<usize> {
        let list = self.0.get(id)?;
        let pos = list.partition_point(|&p| p < start);
        list.get(pos).copied()
    }
}

pub(super) fn row_tool_call_id(row: &Row) -> Option<&str> {
    row.call
        .as_ref()
        .map(|(_, id)| id.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| row.tool.as_ref().map(|t| t.tool_call_id.as_str()))
        .filter(|s| !s.is_empty())
}

fn same_admission(prev: &Chat, next: &Chat) -> bool {
    next.admission.is_empty() || prev.admission.is_empty() || next.admission == prev.admission
}

fn same_user_row(next: &Row, prev: &Row) -> bool {
    if let (Some(a), Some(b)) = (
        next.durable.or(next.durable_id),
        prev.durable.or(prev.durable_id),
    ) && a != b
    {
        return false;
    }
    media::user_row_matches_live(next, prev)
}

pub(super) fn transfer_tool_meta(target: &mut Row, dur: Option<u64>, diff: Option<&str>) {
    if let Some(pt) = target.tool.as_mut() {
        if pt.duration_ms.is_none() && dur.is_some() {
            pt.duration_ms = dur;
        }
        if pt.inline_diff.is_none()
            && let Some(d) = diff
        {
            pt.inline_diff = Some(d.to_owned());
        }
    }
}

fn shift_index(slot: &mut Option<usize>, at: usize, added: usize) {
    if let Some(idx) = slot
        && *idx >= at
    {
        *idx = idx.saturating_add(added);
    }
}

pub(super) fn retain_live_rows(prev: &Chat, next: &mut Chat, mut old: Vec<Row>) -> usize {
    let turn = TurnMatch::between(prev, next);
    let same_live = turn != TurnMatch::Other;
    let stream = prev.stream.filter(|_| next.stream.is_some());
    let user = prev.active_user.filter(|&i| match next.active_user {
        Some(_) => same_admission(prev, next),
        // A resume does not name a machine turn: its unstored card is still this turn's.
        None => {
            let card = |r: &Row| r.durable.is_none() && !r.turn_uid.is_empty();
            same_live && old.get(i).is_some_and(card)
        }
    });
    let mut live_mid = Vec::new();
    let mut removed_user: Option<Row> = None;
    let mut active_reasoning_rev: Option<usize> = None;
    let mut trailing_unpersisted = same_live && user.is_none();
    let prev_anchor = prev.active_user.or_else(|| {
        old.iter()
            .rposition(|r| r.role == "user" && r.durable.is_some())
    });
    for i in (0..old.len()).rev() {
        if old[i].role == "tool" {
            let in_tail = user.map_or(trailing_unpersisted, |u| i > u);
            let owner = if in_tail { turn } else { TurnMatch::Other };
            owner.restore_tool(&mut old[i]);
        }
        if Some(i) == stream {
            old.remove(i);
        } else if Some(i) == user {
            removed_user = Some(old.remove(i));
        } else if same_live && user.is_some_and(|u| i > u) {
            if Some(i) == prev.reasoning && next.stream.is_none() {
                active_reasoning_rev = Some(live_mid.len());
            }
            live_mid.push(old.remove(i));
        } else if trailing_unpersisted {
            let unpersisted = Some(i) != prev_anchor
                && old[i].durable.is_none()
                && (matches!(old[i].role, "reasoning" | "tool")
                    || (old[i].role == "user" && !old[i].submission_ids.is_empty())
                    || (old[i].role == "system" && old[i].text.starts_with("[btw")));
            if unpersisted {
                if Some(i) == prev.reasoning && next.stream.is_none() {
                    active_reasoning_rev = Some(live_mid.len());
                }
                live_mid.push(old.remove(i));
            } else {
                trailing_unpersisted = false;
            }
        }
    }
    let card = removed_user.take_if(|_| next.active_user.is_none());
    let has_card = card.is_some();
    live_mid.extend(card);
    let active_reasoning_rel = active_reasoning_rev.map(|rev| live_mid.len() - 1 - rev);
    live_mid.reverse();
    if let (Some(old_user), Some(nu)) = (removed_user, next.active_user)
        && let Some(nu_row) = next.rows.get_mut(nu)
    {
        if nu_row.media.is_empty() && !old_user.media.is_empty() {
            nu_row.media = old_user.media.clone();
        }
        nu_row.key = old_user.key;
        nu_row.turn_uid = old_user.turn_uid;
    }
    let prefix = old.len();
    next.replace_prefix(0, old);
    if !live_mid.is_empty() {
        let insert_at = next.stream.unwrap_or(next.rows.len()).min(next.rows.len());
        let added = live_mid.len();
        next.rows.splice(insert_at..insert_at, live_mid);
        shift_index(&mut next.active_user, insert_at, added);
        next.active_user = next.active_user.or(has_card.then_some(insert_at));
        shift_index(&mut next.stream, insert_at, added);
        shift_index(&mut next.reasoning, insert_at, added);
        if let Some(rel) = active_reasoning_rel {
            let pos = insert_at + rel;
            next.rows[pos].streaming = true;
            next.reasoning = Some(pos);
        }
        next.timeline_revision = next.timeline_revision.wrapping_add(1);
    }
    prefix
}

struct Candidate {
    row: Row,
    active_reasoning: bool,
}

struct Segment {
    left_tool: Option<String>,
    right_tool: Option<String>,
    items: Vec<Candidate>,
}

struct SpliceOpts {
    prev_start: usize,
    prev_stream: Option<usize>,
    prev_reasoning: Option<usize>,
    target_start: usize,
    target_stream: Option<usize>,
    turn: TurnMatch,
    rearm_reasoning: bool,
    suppressed_reasoning: bool,
}

struct SpliceResult {
    edits: Vec<(usize, usize)>,
    new_reasoning: Option<usize>,
    changed: bool,
}

fn splice_turn_rows(
    prev_rows: &[Row],
    target_rows: &mut Vec<Row>,
    opts: SpliceOpts,
) -> SpliceResult {
    let orig_end = opts
        .target_stream
        .unwrap_or(target_rows.len())
        .min(target_rows.len());
    if opts.prev_start >= prev_rows.len() || opts.target_start > orig_end {
        return SpliceResult {
            edits: Vec::new(),
            new_reasoning: None,
            changed: false,
        };
    }
    let tool_idx = ToolIndex::build(&target_rows[..orig_end], opts.target_start);
    let idless_tools: HashSet<(String, String)> = if opts.turn != TurnMatch::Other {
        target_rows[opts.target_start..orig_end]
            .iter()
            .filter(|t| t.role == "tool" && row_tool_call_id(t).is_none())
            .map(|t| (t.tool_name.clone(), t.text.clone()))
            .collect()
    } else {
        HashSet::new()
    };
    let mut reasoning_pos = BTreeSet::new();
    let mut tool_or_asst_pos = BTreeSet::new();
    let mut seen_reasoning: HashSet<String> = HashSet::new();
    for (rel, r) in target_rows[opts.target_start..orig_end].iter().enumerate() {
        let abs = opts.target_start + rel;
        if r.role == "reasoning" {
            reasoning_pos.insert(abs);
            let t = r.text.trim();
            if !t.is_empty() {
                seen_reasoning.insert(t.to_owned());
            }
        } else if matches!(r.role, "tool" | "assistant") {
            tool_or_asst_pos.insert(abs);
        }
    }
    let empty = opts.target_start == target_rows.len();
    let notes = opts.turn.note_range(prev_rows, opts.prev_start, empty);
    let mut segments = Vec::new();
    let mut cur_left: Option<String> = None;
    let mut cur_items = Vec::new();
    for (i, row) in prev_rows.iter().enumerate().skip(opts.prev_start) {
        if Some(i) == opts.prev_stream {
            continue;
        }
        if row.role == "tool"
            && let Some(id) = row_tool_call_id(row)
            && let Some(p_idx) = tool_idx.find_from(opts.target_start, id)
        {
            if let Some(lt) = row.tool.as_ref() {
                transfer_tool_meta(
                    &mut target_rows[p_idx],
                    lt.duration_ms,
                    lt.inline_diff.as_deref(),
                );
            }
            if !cur_items.is_empty() {
                segments.push(Segment {
                    left_tool: cur_left.clone(),
                    right_tool: Some(id.to_owned()),
                    items: std::mem::take(&mut cur_items),
                });
            }
            cur_left = Some(id.to_owned());
            continue;
        }
        if (row.role == "reasoning"
            && row.durable.is_none()
            && !row.text.trim().is_empty()
            && !opts.suppressed_reasoning)
            || (notes.contains(&i) && TurnMatch::is_note(row))
        {
            cur_items.push(Candidate {
                row: row.clone(),
                active_reasoning: Some(i) == opts.prev_reasoning && opts.rearm_reasoning,
            });
        } else if opts.turn != TurnMatch::Other && row.role == "tool" && row.durable.is_none() {
            let dup_idless = row_tool_call_id(row).is_none()
                && idless_tools.contains(&(row.tool_name.clone(), row.text.clone()));
            if !dup_idless {
                cur_items.push(Candidate {
                    row: row.clone(),
                    active_reasoning: false,
                });
            }
        }
    }
    if !cur_items.is_empty() {
        segments.push(Segment {
            left_tool: cur_left,
            right_tool: None,
            items: cur_items,
        });
    }
    let mut ins_reasoning_gaps = BTreeSet::new();
    let mut ins_tool_gaps = BTreeSet::new();
    let mut pending: BTreeMap<usize, Vec<Candidate>> = BTreeMap::new();
    for seg in segments {
        let seg_lo = seg
            .left_tool
            .as_deref()
            .and_then(|id| tool_idx.find_from(opts.target_start, id))
            .map(|p| p + 1)
            .unwrap_or(opts.target_start);
        let seg_hi = match seg.right_tool.as_deref() {
            Some(id) => match tool_idx.find_from(seg_lo, id) {
                Some(p) => p,
                None => continue,
            },
            None => orig_end,
        };
        let seg_has_reasoning = reasoning_pos.range(seg_lo..seg_hi).next().is_some()
            || ins_reasoning_gaps.range(seg_lo..=seg_hi).next().is_some();
        let mut to_insert = Vec::new();
        let (mut has_new_reasoning, mut has_new_tool, mut has_active) = (false, false, false);
        for mut c in seg.items {
            if c.row.role == "reasoning" {
                let trimmed = c.row.text.trim();
                if seg_has_reasoning || !seen_reasoning.insert(trimmed.to_owned()) {
                    continue;
                }
                c.row.streaming = c.active_reasoning;
                has_new_reasoning = true;
            } else if c.row.role == "tool" {
                opts.turn.restore_tool(&mut c.row);
                has_new_tool = true;
            }
            has_active |= c.active_reasoning;
            to_insert.push(c);
        }
        if to_insert.is_empty() {
            continue;
        }
        let (insert_at, before_ins_tool) = if seg.right_tool.is_some() || has_new_tool || has_active
        {
            (seg_hi, false)
        } else {
            let orig_ta = tool_or_asst_pos.range(seg_lo..seg_hi).next().copied();
            let ins_ta = ins_tool_gaps.range(seg_lo..=seg_hi).next().copied();
            match (ins_ta, orig_ta) {
                (Some(g), Some(o)) if g <= o => (g, true),
                (Some(g), None) => (g, true),
                (_, Some(o)) => (o, false),
                (None, None) => (seg_hi, false),
            }
        };
        if has_new_reasoning {
            ins_reasoning_gaps.insert(insert_at);
        }
        if has_new_tool {
            ins_tool_gaps.insert(insert_at);
        }
        let slot = pending.entry(insert_at).or_default();
        if before_ins_tool && let Some(pos) = slot.iter().position(|c| c.row.role == "tool") {
            slot.splice(pos..pos, to_insert);
        } else {
            slot.extend(to_insert);
        }
    }
    if pending.is_empty() {
        return SpliceResult {
            edits: Vec::new(),
            new_reasoning: None,
            changed: false,
        };
    }
    let total_add: usize = pending.values().map(Vec::len).sum();
    let mut rebuilt = Vec::with_capacity(target_rows.len().saturating_add(total_add));
    let mut edits = Vec::with_capacity(pending.len());
    let mut new_reasoning = None;
    let mut delta = 0usize;
    let mut orig = std::mem::take(target_rows).into_iter();
    let mut cursor = 0usize;
    for (orig_at, items) in pending {
        rebuilt.extend(orig.by_ref().take(orig_at - cursor));
        cursor = orig_at;
        let added = items.len();
        edits.push((orig_at + delta, added));
        for c in items {
            if c.active_reasoning {
                new_reasoning = Some(rebuilt.len());
            }
            rebuilt.push(c.row);
        }
        delta += added;
    }
    rebuilt.extend(orig);
    *target_rows = rebuilt;
    SpliceResult {
        edits,
        new_reasoning,
        changed: true,
    }
}

fn snapshot_suppressed_reasoning(v: &Value) -> bool {
    let msgs = v
        .get("display_messages")
        .filter(|x| x.is_array())
        .unwrap_or(&v["messages"]);
    for m in array(msgs).iter().rev() {
        if field(m, "role") == "user" {
            break;
        }
        if field(m, "role") == "assistant"
            && let Some(dr) = m.get("display_reasoning")
            && !dr.is_null()
            && dr.as_str().is_none_or(|s| s.trim().is_empty())
        {
            return true;
        }
    }
    false
}

/// Preserve unpersisted `reasoning` (and in-flight `tool` rows when the same turn is
/// still running) across a non-omitted snapshot overwrite.
pub(super) fn preserve_snapshot_turn_rows(prev: &Chat, next: &mut Chat, v: &Value) {
    if prev.id.is_empty() || next.id != prev.id || prev.rows.is_empty() {
        return;
    }
    let turn = TurnMatch::between(prev, next);
    let same_live = turn != TurnMatch::Other;
    if !same_live && next.generation != prev.generation {
        return;
    }
    let prev_u = same_live
        .then_some(prev.active_user)
        .flatten()
        .filter(|&i| i < prev.rows.len())
        .or_else(|| prev.rows.iter().rposition(|r| r.role == "user"));
    let mut next_u = same_live
        .then_some(next.active_user)
        .flatten()
        .filter(|&i| i < next.rows.len())
        .or_else(|| next.rows.iter().rposition(|r| r.role == "user"));
    // `Chat::info` only checks `rows.last()` when attaching a started `pending` prompt,
    // so a non-omitted snapshot with mid-turn persisted rows appends a duplicate user row.
    if same_live
        && let (Some(pu), Some(nu)) = (prev_u, next_u)
        && next.active_user == Some(nu)
        && next.rows[nu].durable.is_none()
        && let Some(earlier_u) = next.rows[..nu]
            .iter()
            .rposition(|r| r.role == next.rows[nu].role)
        && media::user_row_matches_live(&next.rows[earlier_u], &next.rows[nu])
        && ({
            let next_tool_ids: HashSet<&str> = next.rows[earlier_u + 1..nu]
                .iter()
                .filter(|r| r.role == "tool")
                .filter_map(row_tool_call_id)
                .collect();
            prev.rows[pu + 1..].iter().any(|r| {
                r.role == "tool" && row_tool_call_id(r).is_some_and(|id| next_tool_ids.contains(id))
            })
        } || (earlier_u + 1 < nu
            && !next.rows[earlier_u + 1..nu]
                .iter()
                .any(|r| matches!(r.role, "assistant" | "error"))
            && next.rows[..=nu]
                .iter()
                .filter(|r| r.role == next.rows[nu].role)
                .count()
                > prev.rows[..=pu]
                    .iter()
                    .filter(|r| r.role == next.rows[nu].role)
                    .count()))
    {
        if next.rows[earlier_u].media.is_empty() && !next.rows[nu].media.is_empty() {
            next.rows[earlier_u].media = next.rows[nu].media.clone();
        }
        next.remove_row(nu);
        next.active_user = Some(earlier_u);
        next_u = Some(earlier_u);
    }
    if submission_dedup::drop_stored_optimistic_self(next) > 0 {
        next_u = same_live
            .then_some(next.active_user)
            .flatten()
            .filter(|&i| i < next.rows.len())
            .or_else(|| next.rows.iter().rposition(|r| r.role == "user"));
    }
    let (prev_start, next_start) = match (prev_u, next_u) {
        (Some(pu), Some(nu)) if same_user_row(&next.rows[nu], &prev.rows[pu]) => {
            if next.rows[nu].media.is_empty() && !prev.rows[pu].media.is_empty() {
                next.rows[nu].media = prev.rows[pu].media.clone();
            }
            (pu + 1, nu + 1)
        }
        (None, Some(nu)) if same_live => (0, nu + 1),
        (None, None) if same_live => (0, 0),
        _ => return,
    };
    let target_end = next.stream.unwrap_or(next.rows.len()).min(next.rows.len());
    if !same_live && next_start >= target_end {
        return;
    }
    let res = splice_turn_rows(
        &prev.rows,
        &mut next.rows,
        SpliceOpts {
            prev_start,
            prev_stream: prev.stream.filter(|_| next.stream.is_some()),
            prev_reasoning: prev.reasoning,
            target_start: next_start,
            target_stream: next.stream,
            turn,
            rearm_reasoning: same_live && next.stream.is_none(),
            suppressed_reasoning: snapshot_suppressed_reasoning(v),
        },
    );
    for (at, added) in res.edits {
        shift_index(&mut next.active_user, at, added);
        shift_index(&mut next.stream, at, added);
        shift_index(&mut next.reasoning, at, added);
    }
    if let Some(pos) = res.new_reasoning {
        next.reasoning = Some(pos);
    }
    if res.changed {
        next.timeline_revision = next.timeline_revision.wrapping_add(1);
    }
}

/// Preserve unpersisted `reasoning` rows from `prior` when a REST tail page replaces
/// the latest turn and omits its intermediate reasoning.
pub(super) fn preserve_tail_turn_reasoning(
    prior: &[Row],
    page_rows: &mut Vec<Row>,
    suppressed_reasoning: bool,
) {
    if suppressed_reasoning || prior.is_empty() || page_rows.is_empty() {
        return;
    }
    let Some(pu) = prior.iter().rposition(|r| r.role == "user") else {
        return;
    };
    let Some(nu) = page_rows.iter().rposition(|r| r.role == "user") else {
        return;
    };
    if nu + 1 >= page_rows.len() || !same_user_row(&page_rows[nu], &prior[pu]) {
        return;
    }
    splice_turn_rows(
        prior,
        page_rows,
        SpliceOpts {
            prev_start: pu + 1,
            prev_stream: None,
            prev_reasoning: None,
            target_start: nu + 1,
            target_stream: None,
            turn: TurnMatch::Other,
            rearm_reasoning: false,
            suppressed_reasoning: false,
        },
    );
}

pub(super) fn remove_rows_batch(chat: &mut Chat, mut indices: Vec<usize>) {
    if indices.len() <= 1 {
        if let Some(idx) = indices.pop() {
            chat.remove_row(idx);
        }
        return;
    }
    if let Some(r) = chat.reasoning
        && let Ok(pos) = indices.binary_search(&r)
    {
        // Delegate once so private `reasoning_started` clears alongside `reasoning`.
        chat.remove_row(r);
        indices.remove(pos);
        for d in &mut indices[pos..] {
            *d -= 1;
        }
    }
    let len = chat.rows.len();
    indices.retain(|&i| i < len);
    if indices.is_empty() {
        return;
    }
    for slot in [&mut chat.stream, &mut chat.reasoning, &mut chat.active_user] {
        *slot = match *slot {
            Some(i) if i >= len => None,
            Some(i) => match indices.binary_search(&i) {
                Ok(_) => None,
                Err(before) => Some(i - before),
            },
            None => None,
        };
    }
    let mut drop_it = indices.iter().copied().peekable();
    let mut cur = 0usize;
    chat.rows.retain(|_| {
        let i = cur;
        cur += 1;
        drop_it.next_if_eq(&i).is_none()
    });
    chat.changed();
}

/// Remove stored live rows in `chat.rows[live_start..]` whose IDs fall strictly
/// inside `span` and are absent from `persisted_ids`.
pub(super) fn drop_superseded_live_rows(
    chat: &mut Chat,
    live_start: usize,
    persisted_ids: &HashSet<u64>,
    span: graft::SupersededSpan,
) -> bool {
    let Some(tail) = chat.rows.get(live_start..) else {
        return false;
    };
    let drop_indices: Vec<usize> = tail
        .iter()
        .enumerate()
        .filter_map(|(offset, row)| {
            graft::stored_id(row)
                .filter(|&id| span.contains(id) && !persisted_ids.contains(&id))
                .map(|_| live_start + offset)
        })
        .collect();
    let dropped = !drop_indices.is_empty();
    remove_rows_batch(chat, drop_indices);
    dropped
}

#[cfg(test)]
pub(super) fn dedupe_mid_turn_rows(
    chat: &mut Chat,
    live_start: usize,
    page_rows: &mut Vec<Row>,
    turn_start: usize,
    persisted_ids: &HashSet<u64>,
    suppressed_reasoning: bool,
) -> bool {
    dedupe_mid_turn_rows_with_superseded(
        chat,
        live_start,
        page_rows,
        turn_start,
        persisted_ids,
        suppressed_reasoning,
        None,
    )
}

/// Remove live rows in `chat.rows[live_start..]` already persisted in `page_rows[turn_start..]`
/// or strictly inside `superseded` and absent from `persisted_ids`, carrying live-only tool
/// metadata (such as `duration_ms`) onto the matching persisted row and anchoring closed
/// unpersisted reasoning before the matched tool it preceded.
/// Returns `true` if at least one live row was dropped.
pub(super) fn dedupe_mid_turn_rows_with_superseded(
    chat: &mut Chat,
    live_start: usize,
    page_rows: &mut Vec<Row>,
    turn_start: usize,
    persisted_ids: &HashSet<u64>,
    suppressed_reasoning: bool,
    superseded: Option<graft::SupersededSpan>,
) -> bool {
    if live_start >= chat.rows.len() {
        return false;
    }
    if turn_start >= page_rows.len() {
        return superseded
            .is_some_and(|span| drop_superseded_live_rows(chat, live_start, persisted_ids, span));
    }
    let tool_idx = ToolIndex::build(page_rows, turn_start);
    let mut persisted_tools: HashMap<String, usize> = HashMap::new();
    let mut persisted_assistants: HashSet<String> = HashSet::new();
    let mut persisted_reasonings: HashMap<String, usize> = HashMap::new();
    let mut reasoning_pos = BTreeSet::new();
    for (rel, r) in page_rows[turn_start..].iter().enumerate() {
        let abs = turn_start + rel;
        if r.role == "tool"
            && let Some(id) = row_tool_call_id(r)
        {
            persisted_tools.insert(id.to_owned(), abs);
        } else if r.role == "assistant" {
            let t = r.text.trim();
            if !t.is_empty() {
                persisted_assistants.insert(t.to_owned());
            }
        } else if r.role == "reasoning" {
            reasoning_pos.insert(abs);
            let t = r.text.trim();
            if !t.is_empty() {
                persisted_reasonings.insert(t.to_owned(), abs);
            }
        }
    }
    let mut drop_indices = Vec::new();
    let mut taken_over: Vec<(usize, usize)> = Vec::new();
    let mut anchored_reasonings: Vec<(Option<String>, String, Vec<usize>)> = Vec::new();
    let mut pending_reasonings: Vec<usize> = Vec::new();
    let mut prev_matched_tool: Option<String> = None;
    for (offset, live_row) in chat.rows[live_start..].iter().enumerate() {
        let abs = live_start + offset;
        let dup_durable = live_row
            .durable
            .is_some_and(|id| persisted_ids.contains(&id));
        let superseded_durable = superseded.is_some_and(|span| {
            graft::stored_id(live_row)
                .is_some_and(|id| span.contains(id) && !persisted_ids.contains(&id))
        });
        let matched_tool_id = (live_row.role == "tool")
            .then(|| row_tool_call_id(live_row))
            .flatten()
            .filter(|id| persisted_tools.contains_key(*id))
            .map(str::to_owned);
        let dup_tool = if let Some(ref id) = matched_tool_id {
            taken_over.push((abs, persisted_tools[id]));
            if !pending_reasonings.is_empty() && !suppressed_reasoning {
                anchored_reasonings.push((
                    prev_matched_tool.clone(),
                    id.clone(),
                    std::mem::take(&mut pending_reasonings),
                ));
            }
            prev_matched_tool = Some(id.clone());
            true
        } else {
            false
        };
        let trimmed = live_row.text.trim();
        let dup_assistant = live_row.role == "assistant"
            && !live_row.streaming
            && live_row.durable.is_none()
            && !trimmed.is_empty()
            && persisted_assistants.contains(trimmed);
        let dup_reasoning = live_row.role == "reasoning"
            && !live_row.streaming
            && live_row.durable.is_none()
            && !trimmed.is_empty()
            && persisted_reasonings.contains_key(trimmed);
        if dup_reasoning {
            taken_over.push((abs, persisted_reasonings[trimmed]));
        }
        if dup_durable || superseded_durable || dup_tool || dup_assistant || dup_reasoning {
            drop_indices.push(abs);
        } else if live_row.role == "reasoning"
            && !live_row.streaming
            && live_row.durable.is_none()
            && !trimmed.is_empty()
        {
            pending_reasonings.push(abs);
        } else {
            pending_reasonings.clear();
        }
    }
    for (live, stored) in taken_over {
        take_over(&chat.rows[live], &mut page_rows[stored]);
    }
    let mut ins_reasoning_gaps = BTreeSet::new();
    let mut pending: BTreeMap<usize, Vec<Row>> = BTreeMap::new();
    for (left_id, right_id, r_indices) in anchored_reasonings {
        let seg_lo = left_id
            .as_deref()
            .and_then(|id| tool_idx.find_from(turn_start, id))
            .map(|p| p + 1)
            .unwrap_or(turn_start);
        let Some(seg_hi) = tool_idx.find_from(seg_lo, &right_id) else {
            continue;
        };
        if reasoning_pos.range(seg_lo..seg_hi).next().is_some()
            || ins_reasoning_gaps.range(seg_lo..=seg_hi).next().is_some()
        {
            continue;
        }
        let mut moved = Vec::new();
        for ri in r_indices {
            let trimmed = chat.rows[ri].text.trim().to_owned();
            if persisted_reasonings.insert(trimmed, seg_hi).is_none() {
                let mut cloned = chat.rows[ri].clone();
                cloned.streaming = false;
                moved.push(cloned);
                drop_indices.push(ri);
            }
        }
        if !moved.is_empty() {
            ins_reasoning_gaps.insert(seg_hi);
            pending.entry(seg_hi).or_default().extend(moved);
        }
    }
    if !pending.is_empty() {
        let total_add: usize = pending.values().map(Vec::len).sum();
        let mut rebuilt = Vec::with_capacity(page_rows.len().saturating_add(total_add));
        let mut orig = std::mem::take(page_rows).into_iter();
        let mut cursor = 0usize;
        for (orig_at, items) in pending {
            rebuilt.extend(orig.by_ref().take(orig_at - cursor));
            cursor = orig_at;
            rebuilt.extend(items);
        }
        rebuilt.extend(orig);
        *page_rows = rebuilt;
    }
    let matched = !drop_indices.is_empty();
    drop_indices.sort_unstable();
    drop_indices.dedup();
    remove_rows_batch(chat, drop_indices);
    matched
}
