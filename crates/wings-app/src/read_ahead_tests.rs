use super::next_likely;

#[test]
fn next_likely_chat_is_the_one_after_a_step_in_the_same_direction() {
    let order: Vec<String> = ["a", "b", "c", "d"].map(str::to_owned).into();
    let next = |from, to| next_likely(&order, from, to);
    assert_eq!(next("a", "b"), Some("c"));
    assert_eq!(next("c", "b"), Some("a"));
    // No step, the end of the list, or a chat that is not in it: nobody knows.
    for (from, to) in [
        ("a", "c"),
        ("c", "d"),
        ("b", "a"),
        ("b", "b"),
        ("", "a"),
        ("a", "x"),
    ] {
        assert_eq!(next(from, to), None, "{from} -> {to}");
    }
}
