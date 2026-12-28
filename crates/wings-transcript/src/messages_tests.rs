use super::*;

fn history() -> Messages {
    vec![TranscriptMessage::default(); 8].into()
}

#[test]
fn same_row_edits_do_not_claim_revisions_from_another_branch() {
    let mut a = history();
    let base = a.revision();
    a.edit_from(7)[7].content.push('a');
    let fork = a.revision();
    let mut b = a.clone();
    b.edit_from(2)[2].content.push('b');
    let other = history();
    a.edit_from(7)[7].content.push('c');
    a.edit_from(7)[7].content.push('d');
    assert_eq!(a.changed_since(base), Some(7));
    assert_eq!(a.changed_since(fork), Some(7));
    assert_eq!(b.changed_since(base), Some(2));
    assert_eq!(a.changed_since(b.revision()), Some(0));
    assert_eq!(a.changed_since(other.revision()), Some(0));
    assert_eq!(b.changed_since(a.revision()), Some(0));
    assert_eq!(a.changed_since(a.revision()), None);
}

#[test]
fn earlier_edits_count_even_when_reverted_and_history_stays_bounded() {
    let mut messages = history();
    let original = messages.clone();
    let before = messages.revision();
    assert!(!messages.update(|_| None));
    assert_eq!(messages.changed_since(before), None);
    messages.edit_from(7)[7].content.push('a');
    messages.update(|rows| {
        rows[3].content.push('b');
        Some(3)
    });
    messages.edit_from(3)[3].content.clear();
    let reverted = messages.revision();
    messages.edit_from(7)[7].content.clear();
    assert_eq!(messages, original);
    assert_eq!(messages.changed_since(before), Some(3));
    assert_eq!(messages.changed_since(reverted), Some(7));

    let start = messages.revision();
    for i in 0..MAX_EDITS {
        let row = 1 + i % 2;
        messages.edit_from(row)[row].content.push('x');
    }
    assert_eq!(messages.changed_since(start), Some(1));
    messages.edit_from(5).truncate(5);
    assert_eq!(messages.edits.len(), MAX_EDITS);
    assert_eq!(messages.changed_since(start), Some(0));
}
