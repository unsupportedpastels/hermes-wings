use super::*;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};
use gpui::{
    FileDropEvent, Modifiers, MouseButton, Pixels, Point, TestAppContext, VisualTestContext,
    WindowHandle, point, size,
};
use std::path::PathBuf;
use wings_sidebar::model::session_drag::SessionDragPayload;

fn drag(id: &str, profile: Option<&str>) -> ScopedSessionDrag {
    ScopedSessionDrag {
        payload: SessionDragPayload {
            session_id: id.into(),
            label: "Release notes".into(),
            from_pinned: false,
            already_pinned: false,
            machine_key: "local".into(),
        },
        profile: profile.map(Into::into),
    }
}

#[test]
fn a_chat_becomes_a_reference_with_its_agent() {
    let refs = |id, profile| {
        let drag = drag(id, profile);
        let agent = drag.profile.as_deref().unwrap_or("default");
        session_ref(&drag.payload.session_id, agent)
    };
    assert_eq!(refs("s-1", None).as_deref(), Some("@session:default/s-1"));
    assert_eq!(
        refs("s-1", Some("ada")).as_deref(),
        Some("@session:ada/s-1")
    );
    assert_eq!(refs(" ", None), None);
    assert_eq!(refs("s 1\nx", None), None);
}

fn open(cx: &mut TestAppContext, width: f32) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        state_preset: Some("transcript-rich-dark".into()),
        ..RuntimeOptions::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let golden = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/golden-state.json"
    );
    let loaded = LoadedWorkspace::load_from_path(golden.as_ref()).unwrap();
    let win = cx.open_window(size(px(width), px(900.0)), |_, cx| {
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, opts, cx)
    });
    let mut v = VisualTestContext::from_window(win.into(), cx);
    draw(&mut v);
    (win, v)
}

fn draw(v: &mut VisualTestContext) {
    for _ in 0..3 {
        v.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear(cx);
        });
        v.run_until_parked();
    }
}

/// The shortest draft that gets its own row in a window this wide.
fn growth_point(cx: &mut TestAppContext, width: f32) -> usize {
    let (win, mut v) = open(cx, width);
    let height = |v: &mut VisualTestContext, chars: usize| {
        win.update(v, |ws, _, cx| {
            ws.workspace.composer.text = "a".repeat(chars);
            ws.sync_composer_input(cx);
        })
        .unwrap();
        draw(v);
        v.debug_bounds("portal-composer").unwrap().size.height
    };
    let rest = height(&mut v, 0);
    let grown = (1..400).find(|&n| height(&mut v, n) > rest).expect("grows");
    // A little shorter still keeps the row; much shorter gives it back.
    assert!(height(&mut v, grown - 1) > rest);
    assert_eq!(height(&mut v, grown / 2), rest);
    grown
}

#[gpui::test]
fn the_draft_gets_its_own_row_when_it_no_longer_fits(cx: &mut TestAppContext) {
    let (wide, narrow) = (growth_point(cx, 1440.0), growth_point(cx, 900.0));
    assert!(narrow < wide, "{narrow} {wide}");
}

#[gpui::test]
fn files_and_chats_dropped_on_the_transcript_reach_the_composer(cx: &mut TestAppContext) {
    let (win, mut v) = open(cx, 1440.0);
    let stage = v.debug_bounds(STAGE).expect("stage");
    let composer = v.debug_bounds("portal-composer").expect("composer");
    let over: Point<Pixels> = point(stage.center().x, stage.top() + px(150.0));
    assert!(!composer.contains(&over));

    let dir = std::env::temp_dir().join(format!("wings-drop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file: PathBuf = dir.join("notes.txt");
    std::fs::write(&file, "hello").unwrap();
    let paths = ExternalPaths([file].into_iter().collect());
    v.simulate_event(FileDropEvent::Entered {
        position: over,
        paths,
    });
    draw(&mut v);
    v.simulate_event(FileDropEvent::Submit { position: over });
    v.run_until_parked();
    let files = |v: &mut VisualTestContext| {
        let read = |ws: &WingsWorkspace, _: &gpui::App| ws.workspace.composer.attachments.len();
        win.read_with(v, read).unwrap()
    };
    assert_eq!(files(&mut v), 1);
    std::fs::remove_dir_all(&dir).unwrap();

    let id = win
        .read_with(&v, |ws, _| ws.workspace.sidebar.pinned[0].id.clone())
        .unwrap();
    let selector: &'static str = format!("sidebar-chat-row-{id}").leak();
    let row = v.debug_bounds(selector).expect("a chat row").center();
    let none = Modifiers::default();
    v.simulate_mouse_down(row, MouseButton::Left, none);
    v.simulate_mouse_move(row + point(px(20.0), px(0.0)), MouseButton::Left, none);
    v.simulate_mouse_move(over, MouseButton::Left, none);
    draw(&mut v);
    v.simulate_mouse_up(over, MouseButton::Left, none);
    v.run_until_parked();
    let text = win
        .read_with(&v, |ws, _| ws.workspace.composer.text.clone())
        .unwrap();
    assert!(
        text.contains(&format!("/{id}")) && text.contains("@session:"),
        "{text:?}"
    );
    let title = win
        .read_with(&v, |ws, _| ws.workspace.sidebar.pinned[0].title.clone())
        .unwrap();
    let reference = session_titles::references(&text)[0];
    assert_eq!(session_titles::shown(reference), title);
}

#[gpui::test]
fn a_restored_draft_shows_the_titles_of_its_chats(cx: &mut TestAppContext) {
    let (win, mut v) = open(cx, 1440.0);
    let (reference, title) = win
        .update(&mut v, |ws, _, cx| {
            let row = &ws.workspace.sidebar.pinned[0];
            // An agent of its own keeps this apart from what other tests looked up.
            let reference = format!("@session:restored/{}", row.id);
            let title = row.title.clone();
            assert_eq!(session_titles::shown(&reference), reference);
            ws.workspace.composer.text = format!("see {reference} please");
            ws.sync_composer_input(cx);
            (reference, title)
        })
        .unwrap();
    draw(&mut v);
    assert_eq!(session_titles::shown(&reference), title);
}
