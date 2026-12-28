//! Plain text of an expanded drawer skipped by a long selection. Match the
//! sections used by the mounted view, not the separate whole-output action.
use super::*;

pub(crate) fn visit_open_drawer(item: &ToolCallItem, mut emit: impl FnMut(&str)) {
    use DrawerSection as S;
    let prefs = super::super::tool_drawer_prefs();
    if !item.expanded
        || item.dismissed
        || prefs.summary_only(item)
        || item.picture.is_some()
        || !item.delegate_rows.is_empty()
    {
        return;
    }
    let cap = if item.full_output {
        MAX_EXPANDED_CHARS
    } else {
        MAX_RENDER_CHARS
    };
    let result = prefs.visible_result_json(item);
    let image = item.image_attachment_id.is_some();
    for section in drawer_sections_with_result(item, image, prefs, result.is_some()) {
        match section {
            S::Command => {
                if let Some(cmd) = &item.command {
                    emit(cmd.trim());
                }
            }
            S::Output => {
                for text in [&item.stdout, &item.stderr].into_iter().flatten() {
                    if !text.trim().is_empty() {
                        emit(&clamp_chars(&strip_ansi_csi(text), cap));
                    }
                }
            }
            S::Diff => super::super::diff::visit_diff_text(item, &mut emit),
            S::SearchHits => {
                for hit in item
                    .search_hits
                    .iter()
                    .filter(|h| !hit_is_empty(h))
                    .take(MAX_SEARCH_HITS)
                {
                    let (title, url, snippet) = hit_parts(hit);
                    emit(title);
                    if let Some(url) = url {
                        emit(url);
                    }
                    emit(&clamp_chars(snippet, MAX_SNIPPET_BYTES));
                }
            }
            S::ClarifyQa => {
                for (q, a) in &item.clarify_qa {
                    let (q, a) = (q.trim(), a.trim());
                    if !q.is_empty() || !a.is_empty() {
                        emit(&format!("Q: {q}"));
                        emit(&format!("A: {}", if a.is_empty() { "—" } else { a }));
                    }
                }
            }
            S::Summary => {
                let mut left = cap;
                for line in visible_summary_lines(item) {
                    if left == 0 {
                        break;
                    }
                    emit(&clamp_chars(line, left));
                    left = left.saturating_sub(line.chars().count());
                }
            }
            S::RawJson => {
                let args = item
                    .args_json
                    .as_deref()
                    .filter(|_| !prefs.hides_edit(item));
                let limit = if prefs.shows_payload(item) {
                    cap
                } else {
                    MAX_RAW_JSON_BYTES
                };
                for raw in [args, result.as_deref()].into_iter().flatten() {
                    emit(&clamp_chars(raw.trim(), limit));
                }
            }
        }
    }
}
