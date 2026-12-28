//! Applies one fetched history page to a tab and records its surfaced errors.
use super::*;

fn live_turn_start_matches(page_row: &Row, live: &Row) -> bool {
    if page_row.role != live.role {
        return false;
    }
    if live.role == "system" {
        return live.display_kind.is_some()
            && !live.is_other_turn(page_row)
            && page_row.display_kind == live.display_kind
            && page_row.text == live.text;
    }
    media::user_row_matches_live(page_row, live)
}

/// Indexes of the rows that `repaired` replaces, by key.
fn repaired_key_index(rows: &[Row], repaired: &[Row]) -> HashMap<u64, usize> {
    if repaired.is_empty() {
        return HashMap::new();
    }
    let mut map = HashMap::with_capacity(rows.len());
    for (i, r) in rows.iter().enumerate() {
        map.entry(r.key).or_insert(i);
    }
    map
}

impl Tab {
    fn defer_streaming_tail(&mut self, drop: usize, ui: usize, page: &mut Page) -> Vec<Value> {
        let h = &mut self.history;
        let reactions = if ui > 0 {
            let prior_rows: Vec<Row> = page.rows.drain(..ui).collect();
            h.ids = prior_rows.iter().filter_map(|r| r.durable).collect();
            h.cursor = page.cursor.take();
            h.prefix = prior_rows.len();
            self.chat.replace_prefix(drop, prior_rows);
            page.reactions
                .retain(|m| m["row_id"].as_u64().is_some_and(|id| h.ids.contains(&id)));
            std::mem::take(&mut page.reactions)
        } else {
            Vec::new()
        };
        h.pending = Some(Kind::Tail);
        h.wait_for_settlement = true;
        reactions
    }
    pub(super) fn clear_surfaced_history_error(&mut self) {
        if let Some(prev) = self.history.surfaced_error.take()
            && self.error == prev
        {
            self.error.clear();
        }
    }
    pub(super) fn set_history_error(&mut self, msg: &'static str, kind: Kind) {
        let is_tail = matches!(kind, Kind::Tail);
        self.history.error = Some(msg);
        self.history.failed = Some(kind);
        self.history.failed_at = Some(std::time::Instant::now());
        if is_tail
            && (self.error.is_empty()
                || self.history.surfaced_error.is_some_and(|p| self.error == p))
        {
            self.error = msg.to_owned();
            self.history.surfaced_error = Some(msg);
        }
    }
    pub(in crate::core) fn history_settled(&mut self) {
        self.history_settled_for_event(false);
    }
    pub(super) fn apply_page(
        &mut self,
        kind: &Kind,
        mut page: Page,
    ) -> Result<Vec<Value>, &'static str> {
        let h = &mut self.history;
        if let Kind::Detail(id) = kind {
            let detail_len = page.detail.as_ref().map_or(0, String::len);
            check_window(0, 0, row_bytes(&self.chat.rows).saturating_add(detail_len))?;
            let row = self
                .chat
                .rows
                .iter_mut()
                .find(|r| r.durable == Some(*id))
                .ok_or("Tool no longer visible")?;
            let detail = page.detail.ok_or(http::INVALID)?;
            let offset = row.preview.take().ok_or("Tool already expanded")?;
            if offset > row.text.len() || !row.text.is_char_boundary(offset) {
                return Err(http::INVALID);
            }
            row.text.truncate(offset);
            row.text.push_str(&detail);
            output::absorb(row, &detail);
            self.chat.timeline_revision = self.chat.timeline_revision.wrapping_add(1);
            return Ok(Vec::new());
        }
        if let Kind::Around(_) = kind {
            let non_empty = !page.ids.is_empty();
            h.fits = None;
            h.newer_fits = fit::Fit::next(None, &page, 1);
            h.tail_fit = None;
            h.historical = true;
            h.newer_available = non_empty && page.has_newer;
            h.window_end_offset = page.end_offset;
            h.window_boundary_row_id = page.boundary_row_id;
            h.ids = page.ids;
            h.edge = page.edge;
            h.cursors.clear();
            h.cursor = page.cursor.filter(|_| non_empty && page.has_older);
            let drop_all = self.chat.rows.len();
            self.chat.replace_prefix(drop_all, page.rows);
            return Ok(page.reactions);
        }
        if let Kind::Newer {
            boundary_row_id, ..
        } = kind
        {
            let had_new_ids = !page.ids.is_subset(&h.ids);
            if let Some(bid) = boundary_row_id
                && page.rows.first().is_some_and(|r| r.durable == Some(*bid))
            {
                page.rows.remove(0);
                page.reactions
                    .retain(|m| m["row_id"].as_u64() != Some(*bid));
            }
            page.rows
                .retain(|r| r.durable.is_none_or(|id| !h.ids.contains(&id)));
            let new_ids = page.ids.iter().filter(|id| !h.ids.contains(id)).count();
            let bytes = row_bytes(&self.chat.rows).saturating_add(row_bytes(&page.rows));
            let rows_len = self.chat.rows.len().saturating_add(page.rows.len());
            check_window(h.ids.len().saturating_add(new_ids), rows_len, bytes)?;
            retain_new_reactions(&mut page.reactions, &h.ids);
            if had_new_ids {
                h.newer_fits = fit::Fit::next(h.newer_fits, &page, 1);
                h.window_end_offset = page.end_offset;
                h.window_boundary_row_id = page.boundary_row_id.or(h.window_boundary_row_id);
            }
            h.ids.extend(page.ids);
            h.newer_available = had_new_ids && page.has_newer;
            if !h.newer_available {
                h.historical = false;
            }
            if !page.rows.is_empty() {
                self.chat.rows.extend(page.rows);
                self.chat.timeline_revision = self.chat.timeline_revision.wrapping_add(1);
            }
            return Ok(page.reactions);
        }
        let mut drop = 0;
        let mut joined_user = None;
        let mut has_mid_turn = false;
        let mut superseded = None;
        if let Kind::Older(cursor) = kind {
            if page
                .cursor
                .as_ref()
                .is_some_and(|next| next == cursor || h.cursors.contains(next))
                || (page.cursor.is_some() && page.ids.is_subset(&h.ids))
            {
                return Err("History cursor did not advance");
            }
            page.rows
                .retain(|r| r.durable.is_some_and(|id| !h.ids.contains(&id)));
            retain_new_reactions(&mut page.reactions, &h.ids);
            let key_idx = repaired_key_index(&self.chat.rows, &page.repaired);
            let added = page
                .repaired
                .iter()
                .map(|r| {
                    let prev = key_idx
                        .get(&r.key)
                        .map_or(0, |&i| self.chat.rows[i].text.len());
                    r.text.len().saturating_sub(prev)
                })
                .fold(0usize, usize::saturating_add);
            let bytes = added
                .saturating_add(row_bytes(&self.chat.rows))
                .saturating_add(row_bytes(&page.rows));
            let rows_len = self.chat.rows.len().saturating_add(page.rows.len());
            check_window(h.ids.len().saturating_add(page.ids.len()), rows_len, bytes)?;
            h.fits = fit::Fit::next(h.fits, &page, 0);
            for row in page.repaired {
                if let Some(&i) = key_idx.get(&row.key) {
                    self.chat.rows[i] = row;
                }
            }
            let dropped =
                submission_dedup::drop_stored_optimistic_from_page(&mut self.chat, 0, &page.rows);
            let before_prefix = dropped.iter().filter(|&&i| i < h.prefix).count();
            h.prefix = h.prefix.saturating_sub(before_prefix);
            h.edge = page.edge;
            h.cursors.insert(cursor.clone());
        } else {
            if page.rows.is_empty()
                && page.ids.is_empty()
                && h.expected
                && (h.prefix > 0 || page.cursor.is_none())
            {
                return Err("History has not arrived yet");
            }
            if !(h.replace || h.ids.is_empty())
                && page.ids.is_disjoint(&h.ids)
                && live_page::fill_running_turn(&mut self.chat, &page.rows)
            {
                h.newest_row = page.boundary_row_id;
                return Ok(page.reactions);
            }
            drop = h.prefix.min(self.chat.rows.len());
            // A reconnect tail overlapping a previously expanded window keeps
            // its older prefix, cursor, widget keys and full tool details.
            // After a compress the old rows say nothing about the stored ones.
            let replace = std::mem::take(&mut h.replace);
            if replace {
                older::adopt_keys(&self.chat.rows[..drop], &mut page.rows);
            }
            let prior = &self.chat.rows[..if replace { 0 } else { drop }];
            superseded = graft::graft_tail(prior, &mut page, h)?;
            if !self.chat.busy || self.chat.active_user.is_none() {
                merge::preserve_tail_turn_reasoning(
                    prior,
                    &mut page.rows,
                    page.suppressed_reasoning,
                );
            }
            if self.chat.active_user == Some(drop)
                && let Some(live) = self.chat.rows.get(drop)
            {
                joined_user = if self.chat.busy {
                    page.rows
                        .iter()
                        .rposition(|r| r.role == live.role)
                        .filter(|&i| media::user_row_matches_live(&page.rows[i], live))
                } else {
                    page.rows.len().checked_sub(1).filter(|&i| {
                        page.rows[i].role == live.role
                            && media::user_row_matches_live(&page.rows[i], live)
                    })
                };
                if let Some(ui) = joined_user
                    && page.rows[ui].media.is_empty()
                    && !live.media.is_empty()
                {
                    page.rows[ui].media = live.media.clone();
                }
                if let Some(ui) = joined_user {
                    page.rows[ui].key = live.key;
                }
                has_mid_turn =
                    self.chat.busy && joined_user.is_some_and(|i| i + 1 < page.rows.len());
                // The REST commit may beat message.complete while a reply or reasoning block is
                // actively streaming. Paint earlier history right away so the chat is never blank,
                // and defer only the trailing live turn.
                if has_mid_turn
                    && let Some(ui) = joined_user
                    && (self.chat.stream.is_some() || self.chat.reasoning.is_some())
                    && page.rows.last().is_some_and(|r| r.role == "assistant")
                {
                    return Ok(self.defer_streaming_tail(drop, ui, &mut page));
                }
            } else if self.chat.busy
                && (self.chat.stream.is_some() || self.chat.reasoning.is_some())
                && let Some(live) = self.chat.rows.get(drop)
                && page.rows.last().is_some_and(|r| r.role == "assistant")
            {
                let cut = page
                    .rows
                    .iter()
                    .rposition(|r| Chat::is_turn_start(r) || r.display_kind.is_some());
                let matched_cut = cut.filter(|&i| {
                    i + 1 < page.rows.len() && live_turn_start_matches(&page.rows[i], live)
                });
                if let Some(ui) = matched_cut {
                    return Ok(self.defer_streaming_tail(drop, ui, &mut page));
                }
            }
            // A graft onto a retained prefix didn't move the older cursor. Its
            // width (including any probe in progress) still belongs to that edge.
            if replace || h.cursor != page.cursor {
                h.fits = fit::Fit::next(None, &page, 0);
            }
            if !matches!(page.load, fit::Load::Unknown) {
                h.tail_fit = page.fits;
            }
        }
        if matches!(kind, Kind::Tail) {
            h.newest_row = page.boundary_row_id;
            h.ids = page.rows.iter().filter_map(|r| r.durable).collect();
        }
        h.ids.extend(page.ids);
        h.cursor = page.cursor;
        // Dedupe live rows already flushed into the persisted mid-turn slice (both when `pending`
        // seeded `active_user` and when attaching to a running turn without `pending`).
        let mut matched_live_tail = false;
        let persisted_ids = h.ids.clone();
        if let Some(ui) = joined_user
            && has_mid_turn
            && drop + 1 < self.chat.rows.len()
        {
            merge::dedupe_mid_turn_rows_with_superseded(
                &mut self.chat,
                drop + 1,
                &mut page.rows,
                ui + 1,
                &persisted_ids,
                page.suppressed_reasoning,
                superseded,
            );
        } else if matches!(kind, Kind::Tail)
            && joined_user.is_none()
            && self.chat.busy
            && drop < self.chat.rows.len()
            && let Some(last_u) = page
                .rows
                .iter()
                .rposition(|r| r.role == "user" || r.display_kind.is_some())
            && last_u + 1 < page.rows.len()
            && page.rows.last().is_some_and(|r| r.role != "assistant")
        {
            matched_live_tail = merge::dedupe_mid_turn_rows_with_superseded(
                &mut self.chat,
                drop,
                &mut page.rows,
                last_u + 1,
                &persisted_ids,
                page.suppressed_reasoning,
                superseded,
            );
        } else if matches!(kind, Kind::Tail)
            && joined_user.is_none()
            && self.chat.busy
            && (self.chat.stream.is_none()
                || page.rows.last().is_some_and(|r| r.role != "assistant"))
            && merge::drop_rows_before_page(&mut self.chat, drop, &page.rows)
        {
            matched_live_tail = merge::dedupe_mid_turn_rows_with_superseded(
                &mut self.chat,
                drop,
                &mut page.rows,
                0,
                &persisted_ids,
                page.suppressed_reasoning,
                superseded,
            );
        } else if let Some(span) = superseded {
            let live_start = drop + usize::from(joined_user.is_some());
            let dropped =
                merge::drop_superseded_live_rows(&mut self.chat, live_start, &persisted_ids, span);
            matched_live_tail = dropped && self.chat.busy;
        }
        // Match Chat::info's pending-user reconciliation at the durable/live
        // boundary without leaving a duplicate pending prompt behind mid-turn rows.
        let live_start = drop + usize::from(joined_user.is_some());
        submission_dedup::drop_stored_optimistic_from_page(&mut self.chat, live_start, &page.rows);
        self.chat.replace_prefix(live_start, page.rows);
        if let Some(ui) = joined_user {
            self.chat.active_user = Some(ui);
            if has_mid_turn {
                self.history.refresh_on_settle = true;
                self.history.settled_by_superseded = superseded.is_some();
            }
        } else if matched_live_tail {
            self.history.refresh_on_settle = true;
            self.history.settled_by_superseded = superseded.is_some();
        }

        Ok(page.reactions)
    }
}
