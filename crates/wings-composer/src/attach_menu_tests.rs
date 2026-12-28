//! Attach menu, attach dialog, and context menu behavior.

use std::rc::Rc;

use gpui::{ClipboardItem, Image, ImageFormat, IntoElement};

use super::dialogs::{build_snippets_card, build_url_card};
use super::*;
use crate::context_menu::{
    SpellingTarget, build_context_menu_surface, edit_rows, has_raster_image, take_raster_image,
};
use crate::model::record_click_actions;

fn noop() -> ActionHandler {
    Rc::new(|_, _, _| {})
}

fn act(a: AttachAction) -> ComposerAction {
    ComposerAction::Attach(a)
}

#[test]
fn attach_rows_match_desktop_order_copy_and_icons() {
    let rows = attach_rows(true, true);
    let got: Vec<_> = rows.iter().map(|r| (r.label, r.icon)).collect();
    assert_eq!(
        got,
        [
            ("Files…", Some(Icon::FileText)),
            ("Folder…", Some(Icon::Folder)),
            ("Images…", Some(Icon::Image)),
            ("Paste image", Some(Icon::Clipboard)),
            ("URL…", Some(Icon::Link)),
        ]
    );
    assert_eq!(snippets_row().icon, Some(Icon::MessageText));
    let labels: Vec<_> = plus_rows(true).into_iter().map(|r| r.label).collect();
    assert_eq!(labels, ["Files and photos", "Link", "Folder…"]);
    let simple_labels: Vec<_> = plus_rows(false).into_iter().map(|r| r.label).collect();
    assert_eq!(simple_labels, ["Files and photos", "Link"]);
    assert_eq!(tip_text_for(true, false), "@ for files, / for commands");
    assert_eq!(tip_text_for(true, true), "@ for files, / for commands");
    assert_eq!(tip_text_for(false, false), "Drag files or paste (Ctrl+V)");
    assert_eq!(tip_text_for(false, true), "Drag files or paste (\u{2318}V)");
    for theme in [Theme::dark(), Theme::light()] {
        let (mut surface, clicks) = record_click_actions(|| {
            build_attach_menu_surface(MenuAnchor::InPlace, true, &theme, &noop())
        });
        assert_eq!(
            clicks,
            [
                ComposerAction::AttachFile,
                act(AttachAction::OpenUrl),
                act(AttachAction::Folder),
            ]
        );
        assert_eq!(surface.style().size.width, Some(px(240.0).into()));
        let (_, simple_clicks) = record_click_actions(|| {
            build_attach_menu_surface(MenuAnchor::InPlace, false, &theme, &noop())
        });
        assert_eq!(
            simple_clicks,
            [ComposerAction::AttachFile, act(AttachAction::OpenUrl)]
        );
    }
}

#[test]
fn context_rows_disable_export_images_and_attach_when_unavailable() {
    let mut state = ComposerState::default();
    let enabled = |s: &ComposerState| edit_rows(&s.menu_ui.context).map(|r| r.enabled);
    assert_eq!(
        edit_rows(&state.menu_ui.context).map(|r| r.label),
        ["Cut", "Copy", "Paste", "Select all"]
    );
    assert_eq!(enabled(&state), [false, false, true, true]);
    state.menu_ui.context.has_selection = true;
    assert_eq!(enabled(&state), [true; 4]);
    state.menu_ui.context.masked = true;
    assert_eq!(enabled(&state), [false, false, true, true]);

    let theme = Theme::dark();
    let clicks = |s: &ComposerState| {
        record_click_actions(|| build_context_menu_surface(s, &theme, &noop())).1
    };
    // Paste, Select all, Files, Folder, Images, URL, Snippets; no clipboard image yet.
    assert_eq!(clicks(&state).len(), 7);
    assert!(!clicks(&state).contains(&act(AttachAction::PasteImage)));
    state.menu_ui.context.has_clipboard_image = true;
    assert!(clicks(&state).contains(&act(AttachAction::PasteImage)));
    state.send_disabled = true;
    assert_eq!(clicks(&state).len(), 3);
}

#[test]
fn url_reference_accepts_only_complete_http_urls() {
    for (raw, want) in [
        ("https://example.com", "@url:https://example.com"),
        (
            "  HTTP://example.com/a?b=c#d ",
            "@url:HTTP://example.com/a?b=c#d",
        ),
        (
            "https://example.com/a_(b)",
            "@url:`https://example.com/a_(b)`",
        ),
        (
            "https://example.com/@user",
            "@url:https://example.com/@user",
        ),
        ("http://[::1]:80/x", "@url:`http://[::1]:80/x`"),
        (
            "https://example.com:8080/docs",
            "@url:https://example.com:8080/docs",
        ),
    ] {
        assert_eq!(url_reference(raw).as_deref(), Some(want), "raw={raw}");
    }
    for raw in [
        "",
        "example.com",
        "https:example.com",
        "https://",
        "https:///path",
        "https://:80",
        "https://example.com:8o80/docs",
        "https://example.com:99999/docs",
        "https://example.com:80:80",
        "https://[bad",
        "javascript:alert(1)",
        "file:///tmp/x",
        "ftp://example.com",
        "https://user:pw@example.com",
        "https://@example.com",
        "https://:pw@example.com",
        "https://example.com\\@evil.test@x y",
        "https://example.com/a b",
        "https://example.com/\u{202E}gpj",
        "https://example.com/\u{0}",
        "https://example.com/`\"'",
    ] {
        assert_eq!(url_reference(raw), None, "raw={raw:?}");
    }
}

#[test]
fn folder_reference_quotes_spaces_and_rejects_controls() {
    assert_eq!(
        folder_reference("/srv/my dir").as_deref(),
        Some("@folder:`/srv/my dir`")
    );
    assert_eq!(
        folder_reference("/srv/src").as_deref(),
        Some("@folder:/srv/src")
    );
    assert_eq!(folder_reference(""), None);
    assert_eq!(folder_reference("/srv/a\nb"), None);
}

#[test]
fn dialogs_offer_exact_snippets_and_gate_url_submit() {
    let theme = Theme::dark();
    let (_, clicks) = record_click_actions(|| build_snippets_card(&theme, &noop()));
    let mut want = vec![act(AttachAction::CloseDialog)];
    want.splice(
        0..0,
        PromptSnippet::ALL.map(|s| act(AttachAction::InsertSnippet(s))),
    );
    assert_eq!(clicks.len(), want.len());
    assert!(want.iter().all(|a| clicks.contains(a)));
    assert_eq!(
        PromptSnippet::ALL.map(PromptSnippet::label),
        ["Code review", "Implementation plan", "Explain this"]
    );
    assert_eq!(
        PromptSnippet::CodeReview.text(),
        "Please review this for bugs, regressions, and missing tests."
    );
    let submit = act(AttachAction::SubmitUrl);
    for (value, ok) in [
        ("", false),
        ("example.com", false),
        ("https://example.com:8o80/docs", false),
        ("https://user:pw@example.com", false),
        ("https://a.test", true),
    ] {
        let (_, clicks) = record_click_actions(|| {
            build_url_card(div().into_any_element(), value, &theme, &noop())
        });
        assert_eq!(clicks.contains(&submit), ok, "value={value}");
    }
}

#[test]
fn attach_actions_move_between_menu_and_dialog() {
    let mut s = ComposerState::default();
    assert!(s.apply_action(ComposerAction::ToggleMenu(ComposerMenu::Attach)));
    assert!(s.apply_action(act(AttachAction::OpenUrl)));
    assert_eq!(s.open_menu, ComposerMenu::None);
    assert_eq!(s.menu_ui.modal, ComposerModal::Url);
    s.menu_ui.modal_scope = Some("chat".into());
    assert!(s.apply_action(act(AttachAction::CloseDialog)));
    assert_eq!(s.menu_ui, AttachUiState::default());
    assert!(!s.apply_action(act(AttachAction::CloseDialog)));

    let at = |x| act(AttachAction::OpenContext(point(px(x), px(9.0))));
    assert!(s.apply_action(at(4.0)));
    assert_eq!(s.open_menu, ComposerMenu::Context);
    // A second right-click moves the menu instead of toggling it closed.
    assert!(s.apply_action(at(8.0)));
    assert_eq!(s.open_menu, ComposerMenu::Context);
    assert_eq!(s.menu_ui.context.position, point(px(8.0), px(9.0)));
    assert!(s.apply_action(ComposerAction::DismissMenu));
}

#[test]
fn clipboard_raster_detection_skips_unsupported_and_empty_images() {
    let item = |f, b: &[u8]| ClipboardItem::from(Image::from_bytes(f, b.to_vec()));
    let png = item(ImageFormat::Png, b"\x89PNG");
    assert!(has_raster_image(&png));
    assert_eq!(
        take_raster_image(png),
        Some(("image/png", b"\x89PNG".to_vec()))
    );
    for bad in [
        item(ImageFormat::Svg, b"<svg/>"),
        item(ImageFormat::Png, b""),
        ClipboardItem::new_string("text".into()),
    ] {
        assert!(!has_raster_image(&bad));
        assert_eq!(take_raster_image(bad), None);
    }
}

#[test]
fn spelling_suggestions_lead_the_context_menu() {
    let mut state = ComposerState::default();
    state.menu_ui.context.spelling = Some(SpellingTarget {
        range: 0..3,
        word: "teh".into(),
        suggestions: vec!["the".into(), "ten".into()],
    });
    let (_, clicks) =
        record_click_actions(|| build_context_menu_surface(&state, &Theme::dark(), &noop()));
    let replace = |to: &str| {
        act(AttachAction::ReplaceWord {
            range: 0..3,
            word: "teh".into(),
            replacement: to.into(),
        })
    };
    assert_eq!(clicks[..2], [replace("the"), replace("ten")]);
}
