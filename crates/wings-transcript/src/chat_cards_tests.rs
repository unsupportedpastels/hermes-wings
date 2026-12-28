use super::*;

fn row(role: MessageRole, content: &str) -> TranscriptMessage {
    TranscriptMessage {
        id: content.into(),
        role,
        content: content.into(),
        ..TranscriptMessage::default()
    }
}

#[test]
fn a_run_of_reviews_is_one_row() {
    let mut messages = vec![
        row(
            MessageRole::System,
            "review:Self-improvement review: Saved a skill",
        ),
        row(
            MessageRole::System,
            "review:Self-improvement review: Saved a memory",
        ),
        row(MessageRole::System, "Switched model"),
        row(MessageRole::System, "review:Done"),
        // Only a system row is a review: a reply may quote the word.
        row(MessageRole::Assistant, "review: not a note"),
        row(MessageRole::System, "review:"),
    ];
    fold_review_notes(&mut messages);
    let counts: Vec<_> = messages.iter().map(|m| m.review_notes.len()).collect();
    assert_eq!(counts, [2, 0, 1, 0, 0]);
    assert_eq!(messages[0].review_notes[1].detail, "Saved a memory");
    assert!(!messages[0].content.contains("review:Self"));
    assert_eq!(messages[2].review_notes[0].label, "Done");
}

#[test]
fn paths_read_from_home() {
    for (raw, shown) in [
        ("/home/user/app/a.rs", "~/app/a.rs"),
        ("/Users/user", "~"),
        ("C:\\Users\\user\\a.rs", "~/a.rs"),
        ("/var/log/", "/var/log"),
        ("src/a.rs", "src/a.rs"),
        ("/home", "/home"),
    ] {
        assert_eq!(display_path(raw), shown);
    }
    assert_eq!(file_name("/a/b.rs"), "b.rs");
    assert_eq!(file_name("a\\b.rs"), "b.rs");
}
