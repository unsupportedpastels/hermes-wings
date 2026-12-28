//! Learns the saved row id of a user message from `session.history`, so an edit or
//! regenerate works on a message this window sent but never saw saved.
use super::rewind::{PendingRewind, RewindStage};
use super::*;

/// Where the wanted message sits among the rows this window already has ids for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RowNeighbors {
    /// Newest saved id above the message.
    pub above: Option<u64>,
    /// Oldest saved id below the message.
    pub below: Option<u64>,
    /// No later user message is on screen.
    pub latest: bool,
}

/// Finds the saved user row whose text is exactly `text` (ignoring outer whitespace).
///
/// The id decides where the conversation is cut, so this never guesses: repeated text
/// resolves only for the latest message, and only when it is also the newest saved user
/// row. An id that contradicts the rows around the message is refused.
pub fn resolve_row_id(history: &Value, text: &str, near: RowNeighbors) -> Option<u64> {
    let wanted = text.trim();
    if wanted.is_empty() {
        return None;
    }
    let users: Vec<(Option<u64>, &str)> = array(&history["messages"])
        .iter()
        .filter(|m| field(m, "role") == "user" && field(m, "display_kind").is_empty())
        .map(|m| {
            let id = m["row_id"].as_u64().filter(|&id| id > 0);
            (id, field(m, "text").trim())
        })
        .collect();
    let mut matches = users
        .iter()
        .enumerate()
        .filter(|(_, (_, t))| *t == wanted)
        .map(|(pos, (id, _))| (pos, *id));
    let (_, first) = matches.next()?;
    let id = match matches.next_back() {
        None => first?,
        Some((last_pos, Some(last))) if near.latest && last_pos + 1 == users.len() => last,
        Some(_) => return None,
    };
    (near.above.is_none_or(|a| id > a) && near.below.is_none_or(|b| id < b)).then_some(id)
}

fn matches_in_window(history: &Value, wanted: &str, near: RowNeighbors) -> usize {
    let msgs = array(&history["messages"]);
    let start = near.above.map_or(0, |a| {
        msgs.iter()
            .rposition(|m| m["row_id"].as_u64().is_some_and(|id| id > 0 && id <= a))
            .map_or(0, |p| p + 1)
    });
    let end = near.below.map_or(msgs.len(), |b| {
        msgs.iter()
            .position(|m| m["row_id"].as_u64().is_some_and(|id| id >= b))
            .unwrap_or(msgs.len())
    });
    msgs.get(start..end)
        .into_iter()
        .flatten()
        .filter(|m| {
            field(m, "role") == "user"
                && field(m, "display_kind").is_empty()
                && field(m, "text").trim() == wanted
        })
        .count()
}

fn saved(row: &Row) -> Option<u64> {
    row.durable.filter(|&id| id > 0)
}

impl Tab {
    /// Restores an edit draft into an empty composer or holds it in `failed_submissions`
    /// without overwriting newer typing or an active queued-prompt edit.
    pub(super) fn recover_edit_draft(&mut self, text: String) {
        if text.is_empty() || self.draft == text {
            return;
        }
        self.recover_failed_queue_submission(text, Vec::new(), None);
    }
}

impl Client {
    /// Asks the gateway for the saved id of the user row at `index`, then continues the
    /// `verb` (`edit` or `regenerate`). Nothing on screen changes until the id is known.
    pub(super) fn lookup_row_id(&mut self, index: usize, text: String, verb: &'static str) {
        let Some(key) = self.chat.rows.get(index).map(|r| r.key) else {
            return;
        };
        if !self.reader.modern {
            if verb == "edit" {
                self.recover_edit_draft(text);
            }
            return self.not_saved_yet(verb);
        }
        self.error.clear();
        let pending = PendingRewind {
            stage: RewindStage::Resolve(key, verb),
            binding: self.binding,
            session: self.chat.id.clone(),
            request_id: uuid(),
            target_message_id: 0,
            prefix_len: index,
            text,
            submission: uuid(),
            files: None,
            edited: verb == "edit",
        };
        let params = json!({"session_id": self.chat.id});
        let action = Action::RewindInterrupt(Box::new(pending));
        self.rpc(action, "session.history", params);
    }

    pub(super) fn row_id_receipt(&mut self, pending: PendingRewind, v: &Value) {
        let RewindStage::Resolve(key, verb) = pending.stage else {
            return;
        };
        let rows = &self.chat.rows;
        let found = rows
            .iter()
            .position(|r| r.key == key && r.role == "user")
            .and_then(|i| {
                let (above, below) = (&rows[..i], &rows[i + 1..]);
                let above_pos = above.iter().rposition(|r| saved(r).is_some());
                let below_pos = below.iter().position(|r| saved(r).is_some());
                let near = RowNeighbors {
                    above: above_pos.and_then(|p| saved(&above[p])),
                    below: below_pos.and_then(|p| saved(&below[p])),
                    latest: !below.iter().any(|r| r.role == "user"),
                };
                let id = saved(&rows[i]).or_else(|| {
                    let wanted = rows[i].text.trim();
                    let lo = above_pos.map_or(0, |p| p + 1);
                    let hi = i + 1 + below_pos.unwrap_or(below.len());
                    let local_matches = rows[lo..hi]
                        .iter()
                        .filter(|r| {
                            r.role == "user" && r.display_kind.is_none() && r.text.trim() == wanted
                        })
                        .count();
                    if local_matches > 1 && matches_in_window(v, wanted, near) < local_matches {
                        return None;
                    }
                    resolve_row_id(v, &rows[i].text, near)
                })?;
                Some((i, id))
            });
        let Some((index, id)) = found else {
            return self.row_id_unresolved(pending);
        };
        let row = &mut self.chat.rows[index];
        row.durable = Some(id);
        row.durable_id = Some(id);
        self.start_rewind(index, pending.text, verb);
    }

    /// The message could not be identified: keep the transcript and hand an edit back.
    pub(super) fn row_id_unresolved(&mut self, pending: PendingRewind) {
        let RewindStage::Resolve(_, verb) = pending.stage else {
            return;
        };
        if verb == "edit" {
            self.recover_edit_draft(pending.text);
        }
        self.not_saved_yet(verb);
    }

    /// Recovers in-flight `edit` replacements from pending `session.history` row lookups on
    /// the active slot before `self.pending` is cleared (e.g. on disconnect or redial).
    /// Regenerate lookups are never recovered as drafts, and newer typing is preserved.
    pub fn restore_pending_row_lookup_edits(&mut self) {
        let mut ids: Vec<u64> = self
            .pending
            .iter()
            .filter_map(|(&id, p)| {
                matches!(
                    &p.action,
                    Action::RewindInterrupt(r) if matches!(r.stage, RewindStage::Resolve(_, "edit"))
                )
                .then_some(id)
            })
            .collect();
        ids.sort_unstable();
        let slot = self.slot;
        for id in ids {
            let Some(entry) = self.pending.remove(&id) else {
                continue;
            };
            let Action::RewindInterrupt(pending) = entry.action else {
                continue;
            };
            if let Some(index) = entry.owner.and_then(|view| self.index_of(view))
                && let Some(tab) = self.tabs.get_mut(index)
                && tab.slot == slot
                && tab.owns_session(&pending.session)
            {
                tab.recover_edit_draft(pending.text);
            }
        }
    }

    fn not_saved_yet(&mut self, verb: &str) {
        self.error =
            format!("This message is not saved yet; wait for it to settle, then {verb} it again.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    type Rx = UnboundedReceiver<Command>;

    fn attached(modern: bool, messages: Value) -> (Client, Rx) {
        let (tx, mut rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "https://host.invalid".into(),
            token: "tok".into(),
            profile: "default".into(),
            oauth: false,
        });
        c.event(Event::Connecting(String::new()));
        c.event(Event::Connected);
        c.reader.modern = modern;
        c.install_snapshot(
            &json!({
                "session_id": "s1",
                "stored_session_id": "s1",
                "execution_generation": 2,
                "messages": messages,
            }),
            false,
        );
        while rx.try_recv().is_ok() {}
        (c, rx)
    }

    fn rpcs(rx: &mut Rx) -> Vec<(u64, String, Value)> {
        let mut out = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { id, method, params } = cmd {
                out.push((id, method, params));
            }
        }
        out
    }

    fn unsaved_tail() -> Value {
        json!([
            {"role": "user", "text": "first", "row_id": 10},
            {"role": "assistant", "text": "reply", "row_id": 11},
            {"role": "user", "text": "second"},
            {"role": "assistant", "text": "partial"},
        ])
    }

    #[test]
    fn resolve_is_exact_or_nothing() {
        let hist = json!({"count": 6, "messages": [
            {"role": "user", "text": "again", "row_id": 1},
            {"role": "assistant", "text": "solo", "row_id": 2},
            {"role": "user", "text": " solo ", "row_id": 3},
            {"role": "user", "text": "hidden", "row_id": 4, "display_kind": "hidden"},
            {"role": "user", "text": "no id"},
            {"role": "user", "text": "again", "row_id": 5},
        ]});
        let any = RowNeighbors::default();
        let latest = RowNeighbors {
            latest: true,
            ..any
        };
        assert_eq!(resolve_row_id(&hist, "solo", any), Some(3));
        for miss in ["", "sol", "hidden", "no id", "again"] {
            assert_eq!(resolve_row_id(&hist, miss, any), None, "{miss}");
        }
        assert_eq!(resolve_row_id(&hist, "again", latest), Some(5));
        // Repeated text whose last copy is not the newest saved user row stays ambiguous.
        let older = json!({"messages": [
            {"role": "user", "text": "x", "row_id": 1},
            {"role": "user", "text": "x", "row_id": 2},
            {"role": "user", "text": "y", "row_id": 3},
        ]});
        assert_eq!(resolve_row_id(&older, "x", latest), None);
        // The only saved copy sits above a row already known to precede the message.
        let above = RowNeighbors {
            above: Some(3),
            ..latest
        };
        assert_eq!(resolve_row_id(&hist, "solo", above), None);
        let below = RowNeighbors {
            below: Some(3),
            ..any
        };
        assert_eq!(resolve_row_id(&hist, "solo", below), None);
        assert_eq!(resolve_row_id(&json!({}), "solo", any), None);
    }

    #[test]
    fn edit_of_unsaved_message_looks_up_its_row_then_rewinds() {
        let (mut c, mut rx) = attached(true, unsaved_tail());
        let view = c.view_id;
        c.edit_message(view, 2, "second, edited".into(), false);
        let sent = rpcs(&mut rx);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, "session.history");
        assert_eq!(sent[0].2, json!({"session_id": "s1", "profile": "default"}));
        assert_eq!(c.chat.rows.len(), 4);
        // A second edit while the lookup is in flight is ignored.
        c.edit_message(view, 0, "other".into(), false);
        assert!(rpcs(&mut rx).is_empty());

        let mut messages = unsaved_tail();
        messages[2]["row_id"] = json!(12);
        c.event(Event::Result {
            id: sent[0].0,
            result: Ok(json!({"count": 4, "messages": messages})),
        });
        let sent = rpcs(&mut rx);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, "session.mutate");
        assert_eq!(sent[0].2["operation"], "rewind");
        assert_eq!(sent[0].2["payload"], json!({"target_message_id": 12}));
        assert_eq!(c.chat.rows.len(), 3);
        assert_eq!(c.chat.rows[2].text, "second, edited");
        assert!(c.error.is_empty());
    }

    #[test]
    fn unresolved_lookup_keeps_transcript_and_returns_the_edit() {
        let miss = json!({"count": 1, "messages": [
            {"role": "user", "text": "first", "row_id": 10},
        ]});
        for result in [Ok(miss), Ok(json!({})), Err("not_found".to_owned())] {
            let (mut c, mut rx) = attached(true, unsaved_tail());
            c.edit_message(c.view_id, 2, "second, edited".into(), false);
            let id = rpcs(&mut rx)[0].0;
            c.event(Event::Result { id, result });
            assert!(rpcs(&mut rx).is_empty());
            assert_eq!(c.chat.rows.len(), 4);
            assert_eq!(c.draft, "second, edited");
            assert!(c.error.contains("not saved yet"));
        }
        // Regenerate has no typed words to hand back.
        let (mut c, mut rx) = attached(true, unsaved_tail());
        c.regenerate_turn(c.view_id, 3, false);
        let id = rpcs(&mut rx)[0].0;
        c.event(Event::Result {
            id,
            result: Err("not_found".into()),
        });
        assert!(c.draft.is_empty() && c.error.contains("regenerate it again"));
    }

    #[test]
    fn stale_reply_and_older_gateway_never_rewind() {
        let (mut c, mut rx) = attached(true, unsaved_tail());
        c.edit_message(c.view_id, 2, "edited".into(), false);
        let id = rpcs(&mut rx)[0].0;
        c.binding += 1;
        let mut messages = unsaved_tail();
        messages[2]["row_id"] = json!(12);
        c.event(Event::Result {
            id,
            result: Ok(json!({"messages": messages})),
        });
        assert!(rpcs(&mut rx).is_empty());
        assert_eq!(c.chat.rows.len(), 4);
        assert_eq!(c.draft, "edited");

        // Stale reply after switching to a different session must not leak the old edit.
        let (mut c, mut rx) = attached(true, unsaved_tail());
        c.edit_message(c.view_id, 2, "edited".into(), false);
        let id = rpcs(&mut rx)[0].0;
        c.chat.id = "s2".into();
        c.chat.stored = "s2".into();
        c.event(Event::Result {
            id,
            result: Ok(json!({"messages": unsaved_tail()})),
        });
        assert!(rpcs(&mut rx).is_empty());
        assert!(c.draft.is_empty() && c.failed_submissions().is_empty());

        let (mut c, mut rx) = attached(false, unsaved_tail());
        c.edit_message(c.view_id, 2, "edited".into(), false);
        assert!(rpcs(&mut rx).is_empty());
        assert!(c.error.contains("not saved yet"));
        assert_eq!(c.draft, "edited");
        assert!(c.failed_submissions().is_empty());

        // Older gateway does not recover regenerate text as a draft.
        let (mut c, mut rx) = attached(false, unsaved_tail());
        c.regenerate_turn(c.view_id, 3, false);
        assert!(rpcs(&mut rx).is_empty());
        assert!(c.draft.is_empty() && c.failed_submissions().is_empty());
    }

    #[test]
    fn repeated_prompt_with_idless_or_missing_copy_stays_unresolved() {
        let near_latest = RowNeighbors {
            above: Some(11),
            below: None,
            latest: true,
        };
        let near_mid = RowNeighbors {
            above: Some(11),
            below: None,
            latest: false,
        };
        // Earlier saved match + later ID-less or zero-ID match stays ambiguous even for latest.
        for bad_second in [
            json!({"role": "user", "text": "again"}),
            json!({"role": "user", "text": "again", "row_id": 0}),
        ] {
            let hist = json!({"messages": [
                {"role": "user", "text": "first", "row_id": 10},
                {"role": "assistant", "text": "reply", "row_id": 11},
                {"role": "user", "text": "again", "row_id": 12},
                bad_second,
            ]});
            assert_eq!(resolve_row_id(&hist, "again", near_latest), None);
            assert_eq!(resolve_row_id(&hist, "again", near_mid), None);
        }
        // Trailing ID-less user message with different text also disqualifies an earlier repeat.
        let trailing = json!({"messages": [
            {"role": "user", "text": "again", "row_id": 12},
            {"role": "user", "text": "again", "row_id": 13},
            {"role": "user", "text": "later"},
        ]});
        assert_eq!(resolve_row_id(&trailing, "again", near_latest), None);
        // Earlier ID-less + later saved is ambiguous when editing the earlier occurrence.
        let rev = json!({"messages": [
            {"role": "user", "text": "again"},
            {"role": "user", "text": "again", "row_id": 13},
        ]});
        assert_eq!(resolve_row_id(&rev, "again", near_mid), None);
        assert_eq!(resolve_row_id(&rev, "again", near_latest), Some(13));

        // End-to-end: editing the second local "again" must not rewind the first (row 12).
        let local = json!([
            {"role": "user", "text": "first", "row_id": 10},
            {"role": "assistant", "text": "reply", "row_id": 11},
            {"role": "user", "text": "again"},
            {"role": "user", "text": "again"},
        ]);
        for reply_msgs in [
            json!([
                {"role": "user", "text": "first", "row_id": 10},
                {"role": "assistant", "text": "reply", "row_id": 11},
                {"role": "user", "text": "again", "row_id": 12},
                {"role": "user", "text": "again"},
            ]),
            json!([
                {"role": "user", "text": "first", "row_id": 10},
                {"role": "assistant", "text": "reply", "row_id": 11},
                {"role": "user", "text": "again", "row_id": 12},
            ]),
        ] {
            let (mut c, mut rx) = attached(true, local.clone());
            c.chat.busy = true;
            c.edit_message(c.view_id, 3, "again, edited".into(), false);
            let id = rpcs(&mut rx)[0].0;
            c.event(Event::Result {
                id,
                result: Ok(json!({"messages": reply_msgs})),
            });
            assert!(
                rpcs(&mut rx).is_empty(),
                "must not send interrupt or rewind"
            );
            assert_eq!(c.chat.rows.len(), 4);
            assert_eq!(c.chat.rows[3].text, "again");
            assert_eq!(c.draft, "again, edited");
            assert!(c.error.contains("not saved yet"));
        }

        // When both copies are saved in history, editing the latest still resolves the second.
        let (mut c, mut rx) = attached(true, local);
        c.edit_message(c.view_id, 3, "again, edited".into(), false);
        let id = rpcs(&mut rx)[0].0;
        c.event(Event::Result {
            id,
            result: Ok(json!({"messages": [
                {"role": "user", "text": "first", "row_id": 10},
                {"role": "assistant", "text": "reply", "row_id": 11},
                {"role": "user", "text": "again", "row_id": 12},
                {"role": "user", "text": "again", "row_id": 13},
            ]})),
        });
        let sent = rpcs(&mut rx);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, "session.mutate");
        assert_eq!(sent[0].2["payload"], json!({"target_message_id": 13}));
    }

    #[test]
    fn row_lookup_preserves_edit_alongside_newer_draft_and_on_disconnect() {
        // Unresolved lookup while user typed a newer draft holds the edit without overwriting.
        let (mut c, mut rx) = attached(true, unsaved_tail());
        c.edit_message(c.view_id, 2, "second, edited".into(), false);
        let id = rpcs(&mut rx)[0].0;
        c.draft = "newer typing".into();
        c.event(Event::Result {
            id,
            result: Ok(json!({"messages": [{"role": "user", "text": "first", "row_id": 10}]})),
        });
        assert_eq!(c.draft, "newer typing");
        assert_eq!(c.failed_submissions().len(), 1);
        assert_eq!(c.failed_submissions()[0].text, "second, edited");
        assert!(c.clear_draft());
        assert_eq!(c.draft, "second, edited");
        assert!(c.failed_submissions().is_empty());

        // Identical newer draft is not duplicated into failed_submissions.
        let (mut c, mut rx) = attached(true, unsaved_tail());
        c.edit_message(c.view_id, 2, "same text".into(), false);
        let id = rpcs(&mut rx)[0].0;
        c.draft = "same text".into();
        c.event(Event::Result {
            id,
            result: Err("not_found".into()),
        });
        assert_eq!(c.draft, "same text");
        assert!(c.failed_submissions().is_empty());

        // Disconnect hook restores edit into empty draft, preserves newer draft, skips regenerate,
        // ignores mismatched sessions/slots, and is idempotent.
        let (mut c, mut rx) = attached(true, unsaved_tail());
        let v0 = c.view_id;
        c.edit_message(v0, 2, "edit zero".into(), false);
        c.new_tab();
        c.install_snapshot(
            &json!({
                "session_id": "s2",
                "stored_session_id": "s2",
                "messages": unsaved_tail(),
            }),
            false,
        );
        let v1 = c.view_id;
        c.edit_message(v1, 2, "edit one".into(), false);
        c.draft = "typing in one".into();
        c.new_tab();
        c.install_snapshot(
            &json!({
                "session_id": "s3",
                "stored_session_id": "s3",
                "messages": unsaved_tail(),
            }),
            false,
        );
        c.regenerate_turn(c.view_id, 3, false);
        c.draft = "keep regen draft".into();
        c.new_tab();
        c.install_snapshot(
            &json!({
                "session_id": "s4",
                "stored_session_id": "s4",
                "messages": unsaved_tail(),
            }),
            false,
        );
        c.edit_message(c.view_id, 2, "stale session edit".into(), false);
        c.chat.id = "s5".into();
        c.chat.stored = "s5".into();
        let _ = rpcs(&mut rx);

        c.restore_pending_row_lookup_edits();
        c.restore_pending_row_lookup_edits();
        c.lost("drop".into());
        assert_eq!(c.tabs[0].draft, "edit zero");
        assert!(c.tabs[0].failed_submissions().is_empty());
        assert_eq!(c.tabs[1].draft, "typing in one");
        assert_eq!(c.tabs[1].failed_submissions().len(), 1);
        assert_eq!(c.tabs[1].failed_submissions()[0].text, "edit one");
        assert_eq!(c.tabs[2].draft, "keep regen draft");
        assert!(c.tabs[2].failed_submissions().is_empty());
        assert!(c.tabs[3].draft.is_empty() && c.tabs[3].failed_submissions().is_empty());

        // Closed channel during Resolve recovers edit without overwriting and skips regenerate.
        let (mut c, rx) = attached(true, unsaved_tail());
        c.draft = "typed".into();
        drop(rx);
        c.edit_message(c.view_id, 2, "unsent edit".into(), false);
        assert_eq!(c.draft, "typed");
        assert_eq!(c.failed_submissions()[0].text, "unsent edit");

        let (mut c, rx) = attached(true, unsaved_tail());
        drop(rx);
        c.regenerate_turn(c.view_id, 3, false);
        assert!(c.draft.is_empty() && c.failed_submissions().is_empty());
    }
}
