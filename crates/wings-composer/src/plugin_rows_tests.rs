use std::rc::Rc;

use wings_ui::plugin_marks::{PluginMarks, replace};

use super::*;
use crate::model::record_click_actions;

fn mark(id: &str, clickable: bool) -> PluginMark {
    PluginMark {
        plugin: "p".into(),
        id: id.into(),
        text: "Text".into(),
        clickable,
        ..PluginMark::default()
    }
}

#[test]
fn plugin_rows_run_their_own_item() {
    let theme = Theme::dark();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    replace(PluginMarks {
        attach: vec![mark("a", true)],
        ..PluginMarks::default()
    });
    let (rows, clicks) = record_click_actions(|| attach(&theme, &handler));
    assert_eq!(
        (rows.len(), clicks),
        (1, vec![run(ATTACH_AREA, &mark("a", true))])
    );
    replace(PluginMarks::default());
    assert!(attach(&theme, &handler).is_empty());

    let lines = [mark("x", true), mark("y", false)];
    let (_, clicks) = record_click_actions(|| wrap_with_top(div(), &lines, &theme, &handler));
    assert_eq!(
        clicks,
        [run(TOP_AREA, &lines[0])],
        "only a button can be clicked"
    );
}

#[test]
fn attach_plugin_rows_sanitize_deduplicate_and_cap_untrusted_entries() {
    assert_eq!(sanitize_attach_label("   \n\t\u{202E}  "), None);
    assert_eq!(
        sanitize_attach_label("  From\x07 \u{202E}Notes\u{2066}\n "),
        Some("From Notes".into())
    );
    let long = "a".repeat(MAX_ATTACH_LABEL_CHARS + 40);
    assert_eq!(
        sanitize_attach_label(&long).unwrap().chars().count(),
        MAX_ATTACH_LABEL_CHARS
    );

    let mut entries = vec![
        PluginMark {
            plugin: String::new(),
            id: "no-plugin".into(),
            text: "Skip".into(),
            ..PluginMark::default()
        },
        PluginMark {
            plugin: "p".into(),
            id: String::new(),
            text: "Skip".into(),
            ..PluginMark::default()
        },
        PluginMark {
            plugin: "p".into(),
            id: "blank".into(),
            text: " \x00 ".into(),
            ..PluginMark::default()
        },
        mark("dup", true),
        mark("dup", true),
    ];
    for i in 0..(MAX_ATTACH_ROWS + 10) {
        entries.push(mark(&format!("r{i}"), true));
    }
    replace(PluginMarks {
        attach: entries,
        ..PluginMarks::default()
    });
    let fired = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let fired_cb = std::rc::Rc::clone(&fired);
    let handler: ActionHandler = Rc::new(move |_, _, _| fired_cb.set(fired_cb.get() + 1));
    let (rows, clicks) = record_click_actions(|| attach(&Theme::dark(), &handler));
    replace(PluginMarks::default());

    assert_eq!(rows.len(), MAX_ATTACH_ROWS);
    assert_eq!(clicks.len(), MAX_ATTACH_ROWS);
    assert_eq!(clicks[0], run(ATTACH_AREA, &mark("dup", true)));
    assert_eq!(clicks[1], run(ATTACH_AREA, &mark("r0", true)));
    assert_eq!(fired.get(), 0, "rendering rows must never invoke a plugin");
}
