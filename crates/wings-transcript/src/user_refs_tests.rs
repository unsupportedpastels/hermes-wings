use std::rc::Rc;

use gpui::{Context, Modifiers, Render, TestAppContext, VisualTestContext, Window, size};

use super::*;

fn kinds(text: &str) -> Vec<(Kind, &str, &str)> {
    let found = find(text).into_iter();
    found.map(|r| (r.kind, r.value, &text[r.range])).collect()
}

#[test]
fn references_are_found_as_the_composer_writes_them() {
    let text = "See @session:default/20261222_1, @file:`a b.rs` and @url:\"https://e.com/x\".";
    let want = [
        (
            Kind::Session,
            "default/20261222_1",
            "@session:default/20261222_1",
        ),
        (Kind::File, "a b.rs", "@file:`a b.rs`"),
        (Kind::Url, "https://e.com/x", "@url:\"https://e.com/x\""),
    ];
    assert_eq!(kinds(text), want);
    assert_eq!(
        kinds("/work fix /tmp/x and /clean"),
        [
            (Kind::Skill, "work", "/work"),
            (Kind::Skill, "clean", "/clean"),
        ]
    );
    for plain in [
        "me@session.com",
        "@session:",
        "@file:``",
        "a/b",
        "1 / 2",
        "@everyone",
        "\u{e9}/x",
    ] {
        assert!(kinds(plain).is_empty(), "{plain}");
    }
}

#[test]
fn a_chat_is_named_by_its_title_or_a_short_id() {
    let text = "@session:default/20261222_191405_8c38d8";
    let read = || label(&find(text)[0]);
    assert_eq!(read(), "20261222\u{2026}");
    assert_eq!(take_drawn_chats(), ["default/20261222_191405_8c38d8"]);
    assert!(take_drawn_chats().is_empty());
    let chat = "default/20261222_191405_8c38d8";
    assert!(!set_chat_title(chat, " \n"), "no title is not a title");
    assert!(set_chat_title(chat, "Fix the\nlogin \u{7} page"));
    assert!(!set_chat_title(chat, "Fix the login page"), "unchanged");
    assert_eq!(read(), "Fix the login page");
    assert_eq!(chat_id(chat), "20261222_191405_8c38d8");
    let url = "@url:https://www.example.com/docs/?a=1#top";
    assert_eq!(label(&find(url)[0]), "example.com/docs/?a=1");
}

struct Page(ActionHandler);

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let text = "@session:default/abc\nthen `code` and words";
        div().size_full().child(crate::user_text::render_user_text(
            text,
            &Theme::dark(),
            &self.0,
        ))
    }
}

#[gpui::test]
fn a_click_opens_the_chat(cx: &mut TestAppContext) {
    let opened = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&opened);
    let handler: ActionHandler = Rc::new(move |action, _, _| log.borrow_mut().push(action));
    let win = cx.open_window(size(px(400.0), px(200.0)), |_, _| Page(handler));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    let at = vcx
        .debug_bounds("transcript-user-reference")
        .expect("reference");
    vcx.simulate_click(at.center(), Modifiers::default());
    assert_eq!(
        *opened.borrow(),
        [TranscriptAction::OpenSession("abc".into())]
    );
}
