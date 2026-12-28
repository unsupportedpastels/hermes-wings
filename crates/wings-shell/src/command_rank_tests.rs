use super::*;

fn row(id: &str, group: &str, label: &str, keywords: &[&str]) -> CommandItem {
    let mut item = CommandItem::new(id, label);
    item.category = Some(group.to_owned());
    item.keywords = keywords.iter().map(|k| (*k).to_owned()).collect();
    item
}

fn ids<'a>(rows: &[&'a CommandItem]) -> Vec<&'a str> {
    rows.iter().map(|r| r.id.as_str()).collect()
}

#[test]
fn the_best_match_leads_and_ties_keep_the_listed_order() {
    let rows = [
        row("keyword", "Go to", "Capabilities", &["tools"]),
        row("late-word", "Go to", "Tool of all kinds, tools", &[]),
        row("exact", "Fields", "Tools", &[]),
        row("prefix", "Fields", "Tools and more", &[]),
        row("word", "Other", "My tools", &[]),
        row("word-prefix", "Other", "My toolset", &[]),
        row("inside", "Other", "Mytools", &[]),
        row("none", "Other", "Chat", &[]),
    ];
    assert_eq!(
        ids(&rank_commands(&rows, " Tools ", None)),
        [
            "exact",
            "prefix",
            "late-word",
            "keyword",
            "word",
            "word-prefix",
            "inside"
        ],
    );
    let every_word = ids(&rank_commands(&rows, "my tools", None));
    assert_eq!(every_word, ["word", "word-prefix", "inside"]);
    assert!(rank_commands(&rows, "tools zebra", None).is_empty());
}

#[test]
fn long_lists_wait_for_typing_and_pages_keep_their_own_rows() {
    let mut field = row("field", "Settings fields", "Theme", &[]);
    field.typed_only = true;
    let mut nested = row("dark", "Color Mode", "Dark theme", &[]);
    nested.page = Some(PalettePage::Theme);
    let rows = [row("nav", "Go to", "Change theme", &[]), field, nested];
    assert_eq!(ids(&rank_commands(&rows, "  ", None)), ["nav"]);
    assert_eq!(ids(&rank_commands(&rows, "theme", None)), ["field", "nav"]);
    let page = Some(PalettePage::Theme);
    assert_eq!(ids(&rank_commands(&rows, "", page)), ["dark"]);
    assert_eq!(ids(&rank_commands(&rows, "theme", page)), ["dark"]);
}

#[test]
fn matched_words_are_marked_once() {
    assert_eq!(match_ranges("Toggle theme", "the TOG theme"), [0..3, 7..12]);
    assert!(
        match_ranges("Straße İ", "stra").is_empty(),
        "length changes"
    );
    assert!(match_ranges("Chat", "  ").is_empty());
}

#[test]
fn letters_outside_ascii_match_without_case() {
    let rows = [
        CommandItem::new("cafe", "Café"),
        CommandItem::new("u", "Über"),
    ];
    assert_eq!(ids(&rank_commands(&rows, "CAFÉ", None)), ["cafe"]);
    assert_eq!(ids(&rank_commands(&rows, "über", None)), ["u"]);
}
