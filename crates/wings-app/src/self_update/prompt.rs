//! The fallback dialog has a fixed 18 rem width and no scroll view.
pub(super) fn pages(rows: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    for row in rows {
        let mut remaining = row.as_str();
        while !remaining.is_empty() {
            let mut budget = 24;
            let mut space = 0;
            let mut end = remaining.len();
            for (i, ch) in remaining.char_indices() {
                let cost = if ch.is_ascii_uppercase() {
                    2
                } else {
                    ch.len_utf8()
                };
                if cost > budget {
                    end = if space > i / 2 { space } else { i };
                    break;
                }
                budget -= cost;
                if ch.is_whitespace() {
                    space = i + ch.len_utf8();
                }
                if ch == '\n' {
                    end = space;
                    break;
                }
            }
            lines.push(remaining[..end].trim_end_matches('\n'));
            remaining = &remaining[end..];
        }
    }
    lines.chunks(8).map(|page| page.join("\n")).collect()
}

#[test]
fn every_name_is_visible_even_in_the_small_fallback_prompt() {
    let rows = vec![
        "Active chats (1): Nightly index compaction".to_owned(),
        format!("Unsaved edits: {}.txt", "Ü".repeat(180)),
        "Terminal: cargo test".to_owned(),
    ];
    let text = pages(&rows);
    assert!(text.iter().all(|page| page.lines().count() <= 8));
    assert!(
        text.iter()
            .flat_map(|page| page.lines())
            .all(|line| line.len() <= 24)
    );
    assert_eq!(text.concat().replace('\n', ""), rows.concat());
}
