//! Unit tests for the tool-row display preferences.

use std::collections::HashMap;
use std::rc::Rc;

use gpui::IntoElement;

use super::super::build_tool_drawer_body_with_images;
use super::super::tool_drawer_rich::{
    DrawerSection as S, build_rich_sections_with_prefs, drawer_sections,
};
use super::*;
use crate::cards::render_tool_card;
use crate::model::ActionHandler;

const HIDE: ToolDrawerPrefs = ToolDrawerPrefs {
    hide_code_diffs: true,
    technical: false,
};
const TECHNICAL: ToolDrawerPrefs = ToolDrawerPrefs {
    hide_code_diffs: false,
    technical: true,
};
const BOTH: ToolDrawerPrefs = ToolDrawerPrefs {
    hide_code_diffs: true,
    technical: true,
};

fn edit(status: ToolCallStatus) -> ToolCallItem {
    ToolCallItem {
        id: "edit-1".into(),
        name: "patch".into(),
        title: "Patched file".into(),
        status,
        expanded: true,
        inline_diff: Some("--- a/x\n+++ b/x\n@@ -1,2 +1,3 @@\n-old\n+new\n+more\n ctx".into()),
        args_json: Some("{\"path\":\"x\"}".into()),
        result_json: Some("{\"ok\":true}".into()),
        ..ToolCallItem::default()
    }
}

fn command() -> ToolCallItem {
    ToolCallItem {
        id: "cmd-1".into(),
        name: "terminal".into(),
        status: ToolCallStatus::Done,
        expanded: true,
        command: Some("echo hi".into()),
        exit_code: Some(0),
        stdout: Some("hi".into()),
        summary_lines: vec!["Ran check".into()],
        args_json: Some("{\"command\":\"echo hi\"}".into()),
        result_json: Some("{\"output\":\"hi\"}".into()),
        ..ToolCallItem::default()
    }
}

#[test]
fn diff_stats_count_changed_lines_for_settled_file_edits_only() {
    assert_eq!(count_diff_lines("--- a\n+++ b\n-x\n+y\n+z\n ctx"), (2, 1));
    assert_eq!(diff_stats(&edit(ToolCallStatus::Done)), Some((2, 1)));
    assert_eq!(diff_stats(&edit(ToolCallStatus::Running)), None);
    let mut other = edit(ToolCallStatus::Done);
    other.name = "terminal".into();
    assert_eq!(diff_stats(&other), None);
    let mut unchanged = edit(ToolCallStatus::Done);
    unchanged.inline_diff = Some(" ctx".into());
    assert_eq!(diff_stats(&unchanged), None);
}

#[test]
fn diff_stats_count_triple_sign_lines_inside_hunks_and_skip_file_headers() {
    let mut item = edit(ToolCallStatus::Done);
    item.inline_diff = Some("--- a/x\n+++ b/x\n@@ -1 +1 @@\n---old;\n+++new;".into());
    assert_eq!(diff_stats(&item), Some((1, 1)));
    assert_eq!(
        count_diff_lines("--- a/x\n+++ b/x\n@@ -1 +1 @@\n--- old\n+++ new"),
        (1, 1)
    );
    assert_eq!(
        count_diff_lines("--- a/x\n+++ b/x\n@@ -1,3 +1,3 @@ fn f()\n ctx\n---old;\n+++new;\n end"),
        (1, 1)
    );
    assert_eq!(
        count_diff_lines(
            "diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n---old;\n+++new;\n\
             diff --git a/y b/y\nindex 3..4 100644\n--- a/y\n+++ b/y\n@@ -1 +1 @@\n-a\n+b"
        ),
        (2, 2)
    );
    assert_eq!(
        count_diff_lines(
            "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n--- a/y\n+++ b/y\n@@ -1 +1 @@\n-c\n+d"
        ),
        (2, 2)
    );
    assert_eq!(
        count_diff_lines(
            "--- a/x\n+++ b/x\n@@ -1 +1 @@\n--- old\n\\ No newline at end of file\n+++ new"
        ),
        (1, 1)
    );
    assert_eq!(count_diff_lines("---old;\n+++new;"), (1, 1));
    assert_eq!(count_diff_lines("---\n+++"), (1, 1));
    assert_eq!(count_diff_lines("---\ta/x\n+++\tb/x\n-a\n+b"), (1, 1));
}

#[test]
fn default_prefs_keep_diff_and_hide_payload() {
    let prefs = ToolDrawerPrefs::default();
    let item = edit(ToolCallStatus::Done);
    assert!(!prefs.summary_only(&item));
    assert_eq!(drawer_sections(&item, false, prefs), [S::Diff]);
    assert_eq!(
        drawer_sections(&command(), false, prefs),
        [S::Command, S::Output, S::Summary]
    );
}

#[test]
fn a_landed_edit_draws_no_path_under_its_diff() {
    let mut item = edit(ToolCallStatus::Done);
    item.summary_lines = vec!["/srv/notes/x".into()];
    assert_eq!(
        drawer_sections(&item, false, ToolDrawerPrefs::default()),
        [S::Diff]
    );
    let mut found = Vec::new();
    super::super::visit_open_drawer(&item, |t| found.push(t.to_owned()));
    assert_eq!(found, ["old", "new", "more", "ctx"]);
    super::super::visit_drawer_search_text(&item, true, |t| found.push(t.to_owned()));
    assert!(!found.iter().any(|t| t.contains("/srv")));
    item.status = ToolCallStatus::Error;
    assert_eq!(drawer_sections(&item, false, HIDE), [S::Summary]);
    let prefs = ToolDrawerPrefs::default();
    assert_eq!(drawer_sections(&item, false, prefs), [S::Diff, S::Summary]);
}

#[test]
fn hide_code_diffs_folds_edits_but_keeps_failure_explanations() {
    for name in ["edit_file", "patch", "write_file"] {
        for (status, folded) in [
            (ToolCallStatus::Done, true),
            (ToolCallStatus::Running, true),
            (ToolCallStatus::Error, false),
        ] {
            let mut item = edit(status);
            item.name = name.into();
            assert_eq!(HIDE.summary_only(&item), folded, "{name} {status:?}");
        }
    }
    let mut failed = edit(ToolCallStatus::Error);
    failed.stderr = Some("no match".into());
    assert_eq!(drawer_sections(&failed, false, HIDE), [S::Output]);
    // Technical mode never brings hidden code back.
    assert_eq!(drawer_sections(&failed, false, BOTH), [S::Output]);
    assert!(!HIDE.summary_only(&command()));
}

#[test]
fn hide_code_diffs_omits_diff_fields_from_failed_edit_raw_fallback() {
    let diff_only_payloads = [
        r#"{"ok":false,"diff":"-before\n+after"}"#,
        r#"{"success":false,"diff":"-before\n+after"}"#,
        r#"{"ok":false,"inline_diff":"-before\n+after","patch":"p","unified_diff":"u","old_string":"before","new_string":"after"}"#,
        r#"{"ok":false,"\u0064iff":"-before\n+after"}"#,
        r#"{"ok":false,"meta":{"diff":"-before\n+after"}}"#,
        r#"{"ok":false,"error":"  ","note":null,"diff":"-before\n+after"}"#,
        r#""{\"ok\":false,\"diff\":\"-before\\n+after\"}""#,
        r#"{"ok":false,"diff":"-truncated"#,
    ];
    let theme = Theme::dark();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    for name in ["edit_file", "patch", "write_file"] {
        for raw in diff_only_payloads {
            let mut failed = edit(ToolCallStatus::Error);
            failed.name = name.into();
            failed.inline_diff = Some("-before\n+after".into());
            failed.args_json = Some(r#"{"old_string":"before","new_string":"after"}"#.into());
            failed.result_json = Some(raw.into());
            for prefs in [HIDE, BOTH] {
                assert_eq!(
                    prefs.visible_result_json(&failed),
                    None,
                    "{name} {prefs:?} {raw}"
                );
                assert_eq!(
                    drawer_sections(&failed, false, prefs),
                    [],
                    "{name} {prefs:?} {raw}"
                );
                assert!(build_rich_sections_with_prefs(&failed, false, prefs, &theme).is_empty());
                let _ = build_tool_drawer_body_with_images(
                    &failed,
                    &HashMap::new(),
                    prefs,
                    &theme,
                    &handler,
                )
                .into_any_element();
            }
        }
    }

    let cases = [
        (
            r#"{"ok":false,"error":"no match","diff":"-before\n+after"}"#,
            r#"{"ok":false,"error":"no match"}"#,
        ),
        (
            r#"{"ok":false,"stderr":"permission denied","inline_diff":"-a","patch":"p","unified_diff":"u","old_string":"o","new_string":"n"}"#,
            r#"{"ok":false,"stderr":"permission denied"}"#,
        ),
        (
            r#"{"ok":false,"message":"hunk rejected","meta":{"diff":"-before","code":42}}"#,
            r#"{"ok":false,"message":"hunk rejected","meta":{"code":42}}"#,
        ),
        (
            r#""{\"ok\":false,\"error\":\"boom\",\"diff\":\"-before\\n+after\"}""#,
            r#"{"ok":false,"error":"boom"}"#,
        ),
    ];
    for (raw, expected) in cases {
        let mut failed = edit(ToolCallStatus::Error);
        failed.inline_diff = Some("-before\n+after".into());
        failed.result_json = Some(raw.into());
        for prefs in [HIDE, BOTH] {
            assert_eq!(
                prefs.visible_result_json(&failed).as_deref(),
                Some(expected),
                "{prefs:?} {raw}"
            );
            assert_eq!(drawer_sections(&failed, false, prefs), [S::RawJson]);
        }
        assert_eq!(
            ToolDrawerPrefs::default()
                .visible_result_json(&failed)
                .as_deref(),
            Some(raw)
        );
        assert_eq!(TECHNICAL.visible_result_json(&failed).as_deref(), Some(raw));
    }

    let mut cmd = command();
    cmd.result_json = Some(r#"{"ok":false,"diff":"-before\n+after"}"#.into());
    assert_eq!(
        HIDE.visible_result_json(&cmd).as_deref(),
        Some(r#"{"ok":false,"diff":"-before\n+after"}"#)
    );
}

#[test]
fn technical_shows_payload_in_place_of_the_output_it_duplicates() {
    let item = edit(ToolCallStatus::Done);
    assert_eq!(
        drawer_sections(&item, false, TECHNICAL),
        [S::Diff, S::RawJson]
    );
    let mut cmd = command();
    assert_eq!(drawer_sections(&cmd, false, TECHNICAL), [S::RawJson]);
    // No recorded result yet: the live output must not disappear.
    cmd.result_json = None;
    assert_eq!(
        drawer_sections(&cmd, false, TECHNICAL),
        [S::Command, S::Output, S::Summary, S::RawJson]
    );
    cmd.args_json = None;
    assert_eq!(
        drawer_sections(&cmd, false, TECHNICAL),
        [S::Command, S::Output, S::Summary]
    );
}

#[test]
fn active_prefs_drive_the_rendered_card() {
    assert_eq!(tool_drawer_prefs(), ToolDrawerPrefs::default());
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        // An expanded card draws a border; a folded one-line summary does not.
        for (prefs, status, open) in [
            (ToolDrawerPrefs::default(), ToolCallStatus::Done, true),
            (HIDE, ToolCallStatus::Done, false),
            (HIDE, ToolCallStatus::Error, true),
            (TECHNICAL, ToolCallStatus::Done, true),
            (BOTH, ToolCallStatus::Done, false),
        ] {
            set_tool_drawer_prefs(prefs);
            assert!(!set_tool_drawer_prefs(prefs));
            let item = edit(status);
            let mut card = render_tool_card(&item, &theme, |_, _, _| {});
            assert_eq!(card.style().border_widths.top.is_some(), open, "{prefs:?}");
            let _ = card.into_any_element();
            let body =
                build_tool_drawer_body_with_images(&item, &HashMap::new(), prefs, &theme, &handler);
            let _ = body.into_any_element();
        }
        let _ = build_diff_stats((2, 1), &theme).into_any_element();
    }
    assert!(set_tool_drawer_prefs(ToolDrawerPrefs::default()));
}
