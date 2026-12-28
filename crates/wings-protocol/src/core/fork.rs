//! Where a branched chat left its parent (`thread/fork-marker.tsx`).
use super::*;

impl Client {
    /// The parent of `tab`, when the chat list says it is a branch.
    pub fn fork_of(&self, tab: &Tab) -> Option<BranchForkInfo> {
        let ids = [&tab.chat.stored, &tab.chat.id];
        let extras = ids.into_iter().find_map(|id| self.session_extras.get(id))?;
        if matches!(extras.source.as_str(), "subagent") || extras.is_internal_child {
            return None;
        }
        let parent = extras.parent_session_id.clone().filter(|p| !p.is_empty())?;
        let title = self.sessions.iter().find(|s| s.id == parent);
        Some(BranchForkInfo {
            parent_title: title.map(|s| s.title.clone()).unwrap_or_default(),
            parent_id: parent,
            fork_after_row_id: extras.fork_after,
            started_at: extras.created_at,
        })
    }
}

#[derive(Clone, Copy)]
struct ForkGroup {
    start: usize,
    end: usize,
    is_turn: bool,
}

fn build_groups(rows: &[Row]) -> Vec<ForkGroup> {
    let mut groups = Vec::new();
    let mut i = 0;
    while i < rows.len() {
        if rows[i].role != "user" {
            groups.push(ForkGroup {
                start: i,
                end: i + 1,
                is_turn: false,
            });
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        while i < rows.len() && rows[i].role != "user" {
            i += 1;
        }
        groups.push(ForkGroup {
            start,
            end: i,
            is_turn: true,
        });
    }
    groups
}

fn group_durable(group: ForkGroup, rows: &[Row]) -> Option<u64> {
    rows[group.start..group.end].iter().find_map(|r| r.durable)
}

fn is_exact_durable_boundary(
    groups: &[ForkGroup],
    rows: &[Row],
    index: usize,
    fork_after: u64,
) -> bool {
    if index == 0 || index >= groups.len() {
        return false;
    }
    matches!(
        (group_durable(groups[index - 1], rows), group_durable(groups[index], rows)),
        (Some(prev), Some(next)) if prev <= fork_after && next > fork_after
    )
}

fn resolve_by_row_id(groups: &[ForkGroup], rows: &[Row], fork_after: u64) -> Option<usize> {
    if fork_after == 0 {
        return Some(0);
    }
    let mut last_inherited = None;
    let mut first_post = None;
    for (gi, &group) in groups.iter().enumerate() {
        let Some(id) = group_durable(group, rows) else {
            continue;
        };
        if id <= fork_after {
            last_inherited = Some(gi);
        } else if first_post.is_none() {
            first_post = Some(gi);
        }
    }
    if let Some(last) = last_inherited {
        if let Some(post) = first_post.filter(|&p| p > last) {
            for (idx, group) in groups.iter().enumerate().take(post).skip(last + 1) {
                if group.is_turn {
                    return Some(idx);
                }
            }
            return Some(post);
        }
        return Some(last + 1);
    }
    first_post.map(|_| 0)
}

fn snap_out_of_standalone_run(groups: &[ForkGroup], rows: &[Row], mut cursor: usize) -> usize {
    while cursor > 0 && cursor < groups.len() && !groups[cursor - 1].is_turn {
        let cur = groups[cursor];
        if cur.is_turn || rows[cur.start].after_hidden_prompt {
            break;
        }
        cursor += 1;
    }
    cursor
}

fn row_timestamp_secs(row: &Row) -> Option<f64> {
    let ts = row
        .created_at_ms
        .map(|ms| ms as f64 / 1000.0)
        .or_else(|| row.created_at.map(|s| s as f64))?;
    (ts.is_finite() && ts > 0.0).then_some(ts)
}

impl BranchForkInfo {
    /// Index of the first of `rows` that is not copied from the parent, `rows.len()` when all are.
    /// `None` when the branch point is above what is loaded (`older`), or unknown.
    pub fn boundary(&self, rows: &[Row], older: bool) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        let groups = build_groups(rows);
        let group_idx = if let Some(after) = self.fork_after_row_id
            && let Some(by_id) = resolve_by_row_id(&groups, rows, after)
        {
            if is_exact_durable_boundary(&groups, rows, by_id, after) {
                Some(by_id)
            } else {
                Some(snap_out_of_standalone_run(&groups, rows, by_id))
            }
        } else if self.started_at > 0.0 {
            let mut saw_inherited = false;
            let mut found = None;
            for (gi, &group) in groups.iter().enumerate() {
                let Some(ts) = row_timestamp_secs(&rows[group.start]) else {
                    continue;
                };
                if ts >= self.started_at - 0.001 {
                    found = Some(snap_out_of_standalone_run(&groups, rows, gi));
                    break;
                }
                saw_inherited = true;
            }
            found.or_else(|| saw_inherited.then_some(groups.len()))
        } else {
            None
        }?;
        let row_idx = groups.get(group_idx).map_or(rows.len(), |g| g.start);
        (!(row_idx == 0 && older)).then_some(row_idx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fork(after: Option<u64>) -> BranchForkInfo {
        BranchForkInfo {
            parent_id: "p".into(),
            parent_title: String::new(),
            fork_after_row_id: after,
            started_at: 100.5,
        }
    }

    fn rows() -> Vec<Row> {
        Chat::snapshot(&json!({"session_id": "s", "messages": [
            {"role": "user", "text": "a", "row_id": 4, "timestamp": 50},
            {"role": "assistant", "text": "b", "row_id": 5, "timestamp": 60},
            {"role": "user", "text": "c", "row_id": 9, "timestamp": 200},
        ]}))
        .rows
    }

    #[test]
    fn the_boundary_follows_the_saved_row_then_the_time() {
        let rows = rows();
        assert_eq!(fork(Some(5)).boundary(&rows, false), Some(2));
        assert_eq!(fork(Some(9)).boundary(&rows, false), Some(3));
        assert_eq!(fork(Some(0)).boundary(&rows, false), Some(0));
        assert_eq!(
            fork(Some(1)).boundary(&rows, true),
            None,
            "above the loaded part"
        );
        assert_eq!(fork(None).boundary(&rows, false), Some(2));
    }

    #[test]
    fn a_reset_or_plain_chat_is_no_branch() {
        let (mut c, _rx) = super::super::resend::tests::online(json!([]));
        let mut extras = SessionExtras {
            parent_session_id: Some("p".into()),
            fork_after: Some(3),
            ..SessionExtras::default()
        };
        c.session_extras.insert("sess-1".into(), extras.clone());
        let found = c.fork_of(&c.tabs[0]).unwrap();
        assert_eq!(
            (found.parent_id.as_str(), found.fork_after_row_id),
            ("p", Some(3))
        );
        extras.parent_session_id = None;
        c.session_extras.insert("sess-1".into(), extras);
        assert!(c.fork_of(&c.tabs[0]).is_none());
    }

    fn make_row(role: &'static str, durable: Option<u64>, ts: i64, after_hidden: bool) -> Row {
        let mut r = Row::test(role, "x");
        r.durable = durable;
        r.created_at = Some(ts);
        r.after_hidden_prompt = after_hidden;
        r
    }

    fn fork_at(after: Option<u64>, started_at: f64) -> BranchForkInfo {
        BranchForkInfo {
            parent_id: "p".into(),
            parent_title: String::new(),
            fork_after_row_id: after,
            started_at,
        }
    }

    #[test]
    fn guards_synthetic_rows_standalone_runs_exact_boundaries_and_hidden_prompts() {
        let standalone_then_turn = vec![
            make_row("assistant", Some(10), 100, false),
            make_row("system", None, 105, false),
            make_row("assistant", Some(12), 110, false),
            make_row("user", Some(13), 210, false),
            make_row("assistant", Some(14), 220, false),
        ];
        // Synthetic row between inherited 10 and 12 never hijacks the divider.
        assert_eq!(
            fork_at(Some(12), 200.0).boundary(&standalone_then_turn, false),
            Some(3)
        );
        // Mid-run fork_after between 10 and 12 with synthetic gap snaps past the standalone run.
        assert_eq!(
            fork_at(Some(11), 200.0).boundary(&standalone_then_turn, false),
            Some(3)
        );
        // Timestamp fallback also never splits a standalone run.
        let ts_rows = vec![
            make_row("assistant", None, 100, false),
            make_row("system", None, 205, false),
            make_row("assistant", None, 210, false),
            make_row("user", None, 220, false),
            make_row("assistant", None, 230, false),
        ];
        assert_eq!(fork_at(None, 200.0).boundary(&ts_rows, false), Some(3));

        // Exact durable boundary between standalone rows stays put instead of snapping past.
        let exact = vec![
            make_row("assistant", Some(10), 100, false),
            make_row("assistant", Some(11), 105, false),
            make_row("assistant", Some(50), 110, false),
            make_row("assistant", Some(51), 115, false),
        ];
        assert_eq!(fork_at(Some(11), 200.0).boundary(&exact, false), Some(2));

        // Folded rows below fork_after (10 <= 11 < 50) still count as an exact durable boundary.
        let folded = vec![
            make_row("assistant", Some(10), 100, false),
            make_row("assistant", Some(50), 300, false),
        ];
        assert_eq!(fork_at(Some(11), 200.0).boundary(&folded, false), Some(1));

        // A reply after a hidden prompt stops snapping out of the standalone run.
        let hidden_ts = vec![
            make_row("assistant", None, 100, false),
            make_row("assistant", None, 110, false),
            make_row("assistant", None, 300, true),
        ];
        assert_eq!(fork_at(None, 200.0).boundary(&hidden_ts, false), Some(2));
        let hidden_id = vec![
            make_row("assistant", Some(10), 100, false),
            make_row("assistant", None, 110, false),
            make_row("assistant", Some(12), 300, true),
        ];
        assert_eq!(
            fork_at(Some(11), 200.0).boundary(&hidden_id, false),
            Some(2)
        );
        // Without after_hidden_prompt, it snaps past the standalone run.
        let plain_ts = vec![
            make_row("assistant", None, 100, false),
            make_row("assistant", None, 110, false),
            make_row("assistant", None, 300, false),
        ];
        assert_eq!(fork_at(None, 200.0).boundary(&plain_ts, false), Some(3));
    }
}
