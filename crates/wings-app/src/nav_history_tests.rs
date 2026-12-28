use super::*;

fn chat(id: &str) -> Place {
    Place::Chat(Some(id.to_owned()))
}

#[test]
fn history_moves_both_ways_and_a_new_visit_drops_forward() {
    let mut h = History::default();
    h.visit(Place::Chat(None));
    h.visit(chat("a"));
    assert_eq!(
        h.entries,
        [chat("a")],
        "the empty opening chat is not a stop"
    );
    h.visit(chat("a"));
    h.visit(chat("b"));
    h.visit(Place::Page(NavDestination::Settings, "/settings".into()));
    assert_eq!(h.step(-1), Some(chat("b")));
    // The window repaints on the old page before it arrives.
    h.visit(Place::Page(NavDestination::Settings, "/settings".into()));
    h.visit(chat("b"));
    assert_eq!(h.step(-1), Some(chat("a")));
    h.visit(chat("a"));
    assert_eq!(h.step(-1), None);
    assert_eq!(h.step(1), Some(chat("b")));
    h.visit(chat("b"));
    h.visit(chat("c"));
    assert_eq!(h.step(1), None);
    assert_eq!(h.entries, [chat("a"), chat("b"), chat("c")]);
}

#[test]
fn history_stays_bounded() {
    let mut h = History::default();
    (0..250).for_each(|n| h.visit(chat(&n.to_string())));
    assert_eq!((h.entries.len(), h.at), (MAX_ENTRIES, MAX_ENTRIES - 1));
}
