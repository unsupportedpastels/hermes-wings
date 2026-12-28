//! Tail-page grafting with superseded-row pruning and boundary-cut tool-turn deduplication.
use super::*;

pub(super) const MAX_ROWS: usize = 12_000;
pub(super) const MAX_BYTES: usize = 16 * 1024 * 1024;

/// Strict open interval `(newest_shared, page_newest)` of stored row IDs absent
/// after an in-place compaction or rewind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SupersededSpan {
    pub(super) newest_shared: u64,
    pub(super) page_newest: u64,
}

impl SupersededSpan {
    /// Returns `true` when `id` falls strictly between `newest_shared` and `page_newest`.
    pub(super) fn contains(self, id: u64) -> bool {
        id > self.newest_shared && id < self.page_newest
    }
}

/// Nearest positive durable row IDs surrounding each slot in a row slice.
pub(super) struct DurableBrackets {
    prev: Vec<Option<u64>>,
    next: Vec<Option<u64>>,
}

impl DurableBrackets {
    pub(super) fn build(rows: &[Row]) -> Self {
        let mut prev = vec![None; rows.len()];
        let mut cur = None;
        for (i, r) in rows.iter().enumerate() {
            prev[i] = cur;
            if let Some(id) = stored_id(r) {
                cur = Some(id);
            }
        }
        let mut next = vec![None; rows.len()];
        let mut cur = None;
        for (i, r) in rows.iter().enumerate().rev() {
            next[i] = cur;
            if let Some(id) = stored_id(r) {
                cur = Some(id);
            }
        }
        Self { prev, next }
    }

    pub(super) fn fits(&self, idx: usize, id: Option<u64>) -> bool {
        let Some(id) = id else {
            return true;
        };
        self.prev[idx].is_none_or(|lo| id >= lo) && self.next[idx].is_none_or(|hi| id <= hi)
    }
}

struct TurnSpan {
    first: u64,
    last: u64,
    roles: Vec<&'static str>,
    listed: HashSet<u64>,
}

/// Returns a row's positive stored row ID, ignoring `None` and malformed `0`.
pub(super) fn stored_id(row: &Row) -> Option<u64> {
    row.durable.filter(|&id| id > 0)
}

/// Computes the superseded stored-ID span when at least one raw stored row is
/// shared between `prior` and `page_ids`. Returns `None` when nothing is shared
/// or when the open interval is empty.
pub(super) fn superseded_span(prior: &[Row], page_ids: &HashSet<u64>) -> Option<SupersededSpan> {
    let page_newest = page_ids.iter().copied().filter(|&id| id > 0).max()?;
    let newest_shared = prior
        .iter()
        .filter_map(stored_id)
        .filter(|id| page_ids.contains(id))
        .max()?;
    (newest_shared.saturating_add(1) < page_newest).then_some(SupersededSpan {
        newest_shared,
        page_newest,
    })
}

fn find_anchor(
    prior: &[Row],
    brackets: &DurableBrackets,
    page_rows: &[Row],
) -> Option<(usize, usize)> {
    let mut by_id_role: HashMap<(u64, &'static str), usize> = HashMap::with_capacity(prior.len());
    let mut unstored_tools: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, r) in prior.iter().enumerate() {
        if let Some(id) = stored_id(r) {
            by_id_role.entry((id, r.role)).or_insert(i);
        } else if r.role == "tool"
            && let Some(cid) = merge::row_tool_call_id(r)
        {
            unstored_tools.entry(cid).or_default().push(i);
        }
    }
    let mut allow_unstored_tool = true;
    let mut max_leading_id: Option<u64> = None;
    for (pi, r) in page_rows.iter().enumerate() {
        let id = stored_id(r);
        if let Some(id) = id
            && max_leading_id.is_some_and(|hi| hi > id)
        {
            return None;
        }
        if let Some(id) = id
            && let Some(&pos) = by_id_role.get(&(id, r.role))
        {
            return Some((pi, pos));
        }
        if allow_unstored_tool
            && r.role == "tool"
            && let Some(cid) = merge::row_tool_call_id(r)
            && let Some(positions) = unstored_tools.get(cid)
            && let Some(&pos) = positions.iter().find(|&&p| brackets.fits(p, id))
        {
            return Some((pi, pos));
        }
        if let Some(id) = id {
            max_leading_id = Some(max_leading_id.map_or(id, |hi| hi.max(id)));
        }
        if !matches!(r.role, "reasoning" | "tool") {
            allow_unstored_tool = false;
        }
    }
    None
}

fn build_turn_spans(prior: &[Row], page_first: u64) -> Vec<TurnSpan> {
    let mut spans = Vec::new();
    let mut i = 0;
    while i < prior.len() {
        if prior[i].role == "user" {
            i += 1;
            continue;
        }
        let mut first = u64::MAX;
        let mut last = 0u64;
        let mut roles = Vec::new();
        let mut listed = HashSet::new();
        while i < prior.len() && prior[i].role != "user" {
            if let Some(id) = stored_id(&prior[i]) {
                first = first.min(id);
                last = last.max(id);
                listed.insert(id);
                if !roles.contains(&prior[i].role) {
                    roles.push(prior[i].role);
                }
            }
            i += 1;
        }
        if first < last && first < page_first && last > page_first {
            spans.push(TurnSpan {
                first,
                last,
                roles,
                listed,
            });
        }
    }
    spans
}

fn page_non_user_runs(rows: &[Row]) -> (Vec<Option<usize>>, Vec<HashSet<u64>>) {
    let mut of_row = vec![None; rows.len()];
    let mut runs = Vec::new();
    let mut i = 0;
    while i < rows.len() {
        if rows[i].role == "user" {
            i += 1;
            continue;
        }
        let run_idx = runs.len();
        let mut ids = HashSet::new();
        while i < rows.len() && rows[i].role != "user" {
            of_row[i] = Some(run_idx);
            if let Some(id) = stored_id(&rows[i]) {
                ids.insert(id);
            }
            i += 1;
        }
        runs.push(ids);
    }
    (of_row, runs)
}

fn shares_any(a: &HashSet<u64>, b: &HashSet<u64>) -> bool {
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    small.iter().any(|id| large.contains(id))
}

fn filter_leading_page(
    prior: &[Row],
    prior_brackets: &DurableBrackets,
    page_rows: &[Row],
    page_idx: usize,
    kept_prefix: &mut [Row],
    kept_id_roles: &HashSet<(u64, &'static str)>,
) -> Vec<usize> {
    if page_idx == 0 {
        return Vec::new();
    }
    let prior_ids: HashSet<u64> = prior.iter().filter_map(stored_id).collect();
    let mut prior_unstored_tools: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, r) in prior.iter().enumerate() {
        if r.role == "tool"
            && stored_id(r).is_none()
            && let Some(cid) = merge::row_tool_call_id(r)
        {
            prior_unstored_tools.entry(cid).or_default().push(i);
        }
    }
    let spans = page_rows
        .iter()
        .filter_map(stored_id)
        .min()
        .map_or_else(Vec::new, |first| build_turn_spans(prior, first));
    let (run_of, runs) = if spans.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        page_non_user_runs(page_rows)
    };
    let kept_turn_start = kept_prefix
        .iter()
        .rposition(|r| r.role == "user")
        .map_or(0, |u| u + 1);
    let kept_brackets = DurableBrackets::build(kept_prefix);
    let mut used_reasoning = HashSet::new();
    let mut seen_leading: HashSet<(u64, &'static str)> = HashSet::new();
    let mut seen_page_user = false;
    let mut keep = Vec::new();
    for (pi, r) in page_rows[..page_idx].iter().enumerate() {
        if r.role == "user" {
            seen_page_user = true;
        }
        let id = stored_id(r);
        if let Some(id) = id
            && (kept_id_roles.contains(&(id, r.role)) || !seen_leading.insert((id, r.role)))
        {
            continue;
        }
        if r.role == "tool"
            && let Some(cid) = merge::row_tool_call_id(r)
            && prior_unstored_tools
                .get(cid)
                .is_some_and(|ps| ps.iter().any(|&p| prior_brackets.fits(p, id)))
        {
            continue;
        }
        let trimmed = r.text.trim();
        if !seen_page_user
            && r.role == "reasoning"
            && !trimmed.is_empty()
            && let Some(ki) = (kept_turn_start..kept_prefix.len()).find(|&ki| {
                let k = &kept_prefix[ki];
                !used_reasoning.contains(&ki)
                    && k.role == "reasoning"
                    && stored_id(k).is_none()
                    && k.text.trim() == trimmed
                    && kept_brackets.fits(ki, id)
            })
        {
            used_reasoning.insert(ki);
            if let Some(id) = id {
                kept_prefix[ki].durable = Some(id);
                kept_prefix[ki].durable_id.get_or_insert(id);
            }
            continue;
        }
        if let Some(id) = id
            && !prior_ids.contains(&id)
            && let Some(run_idx) = run_of.get(pi).copied().flatten()
            && spans.iter().any(|span| {
                id > span.first
                    && id < span.last
                    && span.roles.contains(&r.role)
                    && shares_any(&span.listed, &runs[run_idx])
            })
        {
            continue;
        }
        keep.push(pi);
    }
    keep
}

fn apply_overlap_match(old: &Row, new: &mut Row, by_call_id: bool) {
    new.key = old.key;
    if new.role == "reasoning" {
        new.duration_ms = new.duration_ms.or(old.duration_ms);
    }
    let same_call = if by_call_id {
        merge::row_tool_call_id(old).is_some()
            && merge::row_tool_call_id(old) == merge::row_tool_call_id(new)
    } else {
        old.call == new.call
    };
    if new.role == "tool"
        && same_call
        && (new.preview.is_some() && old.preview.is_none() || old.paired && !new.paired)
    {
        let (dur, dur_id, hist, call) = (
            new.durable,
            new.durable_id,
            new.history_tool,
            new.call.take(),
        );
        *new = old.clone();
        new.durable = stored_id(new).or(dur);
        new.durable_id = new.durable_id.filter(|&id| id > 0).or(dur_id);
        new.history_tool = new.history_tool.or(hist);
        if new.call.is_none() {
            new.call = call;
        }
    } else if new.role == "tool"
        && same_call
        && let Some(ot) = old.tool.as_ref()
    {
        merge::transfer_tool_meta(new, ot.duration_ms, ot.inline_diff.as_deref());
    } else if new.role == "user"
        && new.media.is_empty()
        && !old.media.is_empty()
        && media::user_row_matches_live(new, old)
    {
        new.media = old.media.clone();
    }
}

fn match_overlap_rows(prior: &[Row], page_rows: &mut [Row]) {
    let mut index: HashMap<(u64, &'static str), usize> = HashMap::with_capacity(page_rows.len());
    let mut tool_index: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, r) in page_rows.iter().enumerate() {
        if let Some(id) = stored_id(r) {
            index.entry((id, r.role)).or_insert(i);
        }
        if r.role == "tool"
            && let Some(cid) = merge::row_tool_call_id(r)
        {
            tool_index.entry(cid.to_owned()).or_default().push(i);
        }
    }
    let mut claimed = vec![false; page_rows.len()];
    for old in prior {
        if let Some(old_id) = stored_id(old)
            && let Some(&ni) = index.get(&(old_id, old.role))
            && !claimed[ni]
        {
            claimed[ni] = true;
            apply_overlap_match(old, &mut page_rows[ni], false);
        }
    }
    if tool_index.is_empty() {
        return;
    }
    let brackets = DurableBrackets::build(prior);
    for (oi, old) in prior.iter().enumerate() {
        if stored_id(old).is_none()
            && old.role == "tool"
            && let Some(cid) = merge::row_tool_call_id(old)
            && let Some(list) = tool_index.get(cid)
            && let Some(&ni) = list
                .iter()
                .find(|&&ni| !claimed[ni] && brackets.fits(oi, stored_id(&page_rows[ni])))
        {
            claimed[ni] = true;
            apply_overlap_match(old, &mut page_rows[ni], true);
        }
    }
}

/// Grafts an incoming tail page onto the retained prefix `prior`, pruning rows strictly inside the computed [`SupersededSpan`] and
/// deduplicating boundary-cut tool turns.
pub(super) fn graft_tail(
    prior: &[Row],
    page: &mut Page,
    history: &mut History,
) -> Result<Option<SupersededSpan>, &'static str> {
    let superseded = superseded_span(prior, &page.ids);
    let prior_brackets = DurableBrackets::build(prior);
    let Some((page_idx, prior_pos)) = find_anchor(prior, &prior_brackets, &page.rows) else {
        history.edge = std::mem::take(&mut page.edge);
        history.ids.clear();
        history.cursors.clear();
        return Ok(superseded);
    };
    let mut kept_prefix: Vec<Row> = prior[..prior_pos]
        .iter()
        .filter(|r| !superseded.is_some_and(|s| stored_id(r).is_some_and(|id| s.contains(id))))
        .cloned()
        .collect();
    let kept_id_roles: HashSet<(u64, &'static str)> = kept_prefix
        .iter()
        .filter_map(|r| stored_id(r).map(|id| (id, r.role)))
        .collect();
    let leading_keep = filter_leading_page(
        prior,
        &prior_brackets,
        &page.rows,
        page_idx,
        &mut kept_prefix,
        &kept_id_roles,
    );
    let mut seen_tail = kept_id_roles;
    for &i in &leading_keep {
        if let Some(id) = stored_id(&page.rows[i]) {
            seen_tail.insert((id, page.rows[i].role));
        }
    }
    let mut matched_tail: Vec<Row> = page.rows[page_idx..]
        .iter()
        .filter(|r| stored_id(r).is_none_or(|id| seen_tail.insert((id, r.role))))
        .cloned()
        .collect();
    match_overlap_rows(&prior[prior_pos..], &mut matched_tail);
    let stored_subs: HashSet<String> = leading_keep
        .iter()
        .map(|&i| &page.rows[i])
        .chain(&matched_tail)
        .filter(|r| r.role == "user" && r.durable.is_some())
        .flat_map(|r| r.submission_ids.iter().cloned())
        .collect();
    if !stored_subs.is_empty() {
        let refs: HashSet<&str> = stored_subs.iter().map(String::as_str).collect();
        kept_prefix.retain(|r| !submission_dedup::is_stored_optimistic_user(r, &refs));
    }
    let total_rows = kept_prefix
        .len()
        .saturating_add(leading_keep.len())
        .saturating_add(matched_tail.len());
    let bytes = kept_prefix
        .iter()
        .chain(leading_keep.iter().map(|&i| &page.rows[i]))
        .chain(&matched_tail)
        .map(|r| r.text.len())
        .fold(0usize, usize::saturating_add);
    if total_rows > MAX_ROWS || bytes > MAX_BYTES {
        return Err("History window full");
    }
    let retained_prefix = !kept_prefix.is_empty();
    for i in leading_keep {
        kept_prefix.push(page.rows[i].clone());
    }
    kept_prefix.append(&mut matched_tail);
    page.rows = kept_prefix;
    // A backfill may add only invisible assistant call rows.
    // Its consumed cursor still belongs to this retained prefix.
    if retained_prefix
        || page
            .cursor
            .as_ref()
            .is_some_and(|cursor| history.cursors.contains(cursor))
    {
        page.cursor = history.cursor.clone();
    } else {
        history.edge = std::mem::take(&mut page.edge);
        history.cursors.clear();
    }
    Ok(superseded)
}
