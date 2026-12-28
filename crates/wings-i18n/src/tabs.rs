//! Texts of the tab strip that name a number (`portal-tab-overflow.tsx`, `zones.tabCount`).

fn counted(key: &str, count: usize) -> String {
    let forms = crate::generated::function_signature(key).and_then(|s| s.split_once("=> "));
    let (one, many) = forms
        .and_then(|(_, f)| f.split_once(" | "))
        .unwrap_or_default();
    let form = if count == 1 { one } else { many };
    form.replace("{count}", &count.to_string())
}

/// "3 tabs", on the chip of a drag that holds several.
pub fn tab_count(count: usize) -> String {
    counted("zones.tabCount", count)
}

/// The search field of the overflow list.
pub fn search_tabs(count: usize) -> String {
    format!("Search {count} tabs")
}

#[cfg(test)]
mod tests {
    #[test]
    fn counts_follow_the_number() {
        assert_eq!(super::tab_count(1), "1 tab");
        assert_eq!(super::tab_count(3), "3 tabs");
        assert_eq!(super::search_tabs(12), "Search 12 tabs");
    }
}
