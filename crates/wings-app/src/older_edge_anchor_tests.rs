//! Check the first layout with the new page, not just the settled scroll offset.
use super::*;
use wings_ui::{scale, work};

#[derive(Clone, Copy, Debug)]
enum Load {
    Release,
    Explicit,
    HeldWheel,
}

#[derive(Debug)]
struct Reading {
    id: String,
    body: f32,
    slot: f32,
    text: String,
    text_y: f32,
    reply: String,
    reply_y: f32,
}

fn reading(ws: &WingsWorkspace) -> Reading {
    let tr = &ws.workspace.transcript;
    let view = ws.transcript_scroll.bounds();
    let metrics = ws.transcript_follow.window_metrics.active().unwrap();
    let offset = scale::design(ws.transcript_scroll.offset().y);
    let i = (0..tr.messages.len())
        .find(|&i| metrics.row_top_offset(i + 1) + offset > 0.5)
        .unwrap();
    let msg = &tr.messages[i];
    let blocks = tr.selection.debug_block_bounds();
    let visible = blocks
        .iter()
        .filter(|(_, _, b)| b.bottom() > view.top() && b.top() < view.bottom());
    let (_, text, block) = visible
        .clone()
        .find(|(id, _, _)| id.msg_idx == i)
        .expect("first message text");
    let (_, reply, line) = visible
        .filter(|(id, _, _)| tr.messages[id.msg_idx].role == MessageRole::Assistant)
        .min_by_key(|(_, _, b)| b.top())
        .expect("reply on screen");
    Reading {
        id: msg.id.clone(),
        body: top(ws, &msg.id),
        slot: metrics.row_top_offset(i) + offset,
        text: text.lines().next().unwrap().into(),
        text_y: scale::design(block.top() - view.top()),
        reply: reply.clone(),
        reply_y: scale::design(line.top() - view.top()),
    }
}

impl Reading {
    fn check(&self, now: &Self) {
        assert_eq!(now.id, self.id);
        assert_eq!(now.text, self.text);
        assert_eq!(now.reply, self.reply);
        assert!((now.body - self.body).abs() < 1., "{self:?} -> {now:?}");
        assert!((now.text_y - self.text_y).abs() < 1., "{self:?} -> {now:?}");
        assert!(
            (now.reply_y - self.reply_y).abs() < 1.,
            "{self:?} -> {now:?}"
        );
    }
}

fn load(
    cx: &mut TestAppContext,
    trigger: Load,
    down: f32,
    row: fn(usize) -> serde_json::Value,
    width: f32,
) {
    let (w, mut v, listener) = mounted_with(cx, row, width);
    let at = held_at_top(&w, &mut v);
    match trigger {
        Load::Release => release(&w, &mut v, at),
        Load::Explicit => w
            .update(&mut v, |ws, _, cx| {
                let view = super::super::super::displayed_tab(ws, cx).unwrap().view_id;
                super::super::super::show_earlier(view, cx);
            })
            .unwrap(),
        Load::HeldWheel => wheel(&mut v, at, pixels(8.), false),
    }
    assert!(queued(&mut v));
    // Also exercise the final page, with no more history to request.
    let next = (!matches!(trigger, Load::Explicit)).then_some("another");
    let complete =
        v.update(|_, cx| request_page(&mut cx.global_mut::<Pcg>().0, &listener, true, row, next));
    let initial = w.read_with(&v, |ws, _| reading(ws)).unwrap();
    if down > 0. {
        wheel(&mut v, at, pixels(-down), false);
    }
    assert_eq!(scroll_pos(&w, &v).1, px(-down));
    let before = w.read_with(&v, |ws, _| reading(ws)).unwrap();
    // A small move scrolls the reply but leaves the pinned prompt on screen.
    if down > 0. && before.id == initial.id {
        assert_eq!(before.text_y, initial.text_y);
        assert_eq!(before.reply_y, initial.reply_y - down);
    }
    let work = work::so_far();
    let (first, done) = v.update(|win, app| {
        let ws = win.root::<WingsWorkspace>().flatten().unwrap();
        ws.update(app, |ws, cx| {
            complete(&mut cx.global_mut::<Pcg>().0);
            ws.project_client_now(cx);
            assert_eq!(ws.workspace.transcript.messages.len(), 150);
            cx.notify();
        });
        win.draw(app).clear(app);
        (reading(ws.read(app)), work::so_far())
    });
    eprintln!(
        "{trigger:?} down={down} width={width} GETs=1 builds={} projected={} planned={} built={} slot {} -> {} before {before:?} first {first:?}",
        done.window_builds - work.window_builds,
        done.rows_projected - work.rows_projected,
        done.rows_planned - work.rows_planned,
        done.rows_built - work.rows_built,
        before.slot,
        first.slot
    );
    v.run_until_parked();
    let settled = w.read_with(&v, |ws, _| reading(ws)).unwrap();
    eprintln!("settled {settled:?}");
    before.check(&first);
    before.check(&settled);
    if down == 0. {
        assert!(
            first.slot < before.slot,
            "the gap should now be above the reader"
        );
    }
    assert_eq!(done.window_builds - work.window_builds, 1);
    assert!((1..30).contains(&(done.rows_built - work.rows_built)));
    for _ in 0..2 {
        edit(&w, &mut v, grow);
        before.check(&w.read_with(&v, |ws, _| reading(ws)).unwrap());
    }
    if !matches!(trigger, Load::Release) {
        drag(&mut v, point(at.x - px(1.), at.y));
        release(&w, &mut v, at);
    }
    draw_frame(&mut v);
    before.check(&w.read_with(&v, |ws, _| reading(ws)).unwrap());
    v.update(|_, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        assert_eq!(c.history.has_older(), next.is_some());
        c.poll_history(|| {});
        assert!(!c.history.is_loading());
        assert!(listener.accept().is_err());
    });
}

#[gpui::test]
fn first_prompt_on_release(cx: &mut TestAppContext) {
    load(cx, Load::Release, 0., message, 1280.);
}

#[gpui::test]
fn first_prompt_on_explicit_show_earlier(cx: &mut TestAppContext) {
    load(cx, Load::Explicit, 0., message, 1280.);
}

#[gpui::test]
fn pinned_prompt_on_held_wheel(cx: &mut TestAppContext) {
    load(cx, Load::HeldWheel, 16., message, 1280.);
}

#[gpui::test]
fn reader_beyond_the_first_turn(cx: &mut TestAppContext) {
    load(
        cx,
        Load::HeldWheel,
        600.,
        |id| {
            let mut m = message(id);
            m["content"] = json!(
                (1..=8)
                    .map(|part| format!("Message {id} part {part}.\n\n"))
                    .collect::<String>()
            );
            m
        },
        1280.,
    );
}

#[gpui::test]
fn first_answer_without_its_prompt(cx: &mut TestAppContext) {
    load(
        cx,
        Load::Release,
        0.,
        |id| {
            let mut m = message(id);
            m["role"] = json!(if id % 2 == 1 { "assistant" } else { "user" });
            m
        },
        900.,
    );
}

#[gpui::test]
fn wrapped_prompt_at_large_chat_size(cx: &mut TestAppContext) {
    struct Reset(u16);
    impl Drop for Reset {
        fn drop(&mut self) {
            scale::set_chat_text_percent(self.0);
        }
    }
    let _reset = Reset(scale::chat_text_percent());
    scale::set_chat_text_percent(150);
    load(
        cx,
        Load::HeldWheel,
        0.,
        |id| {
            let mut m = message(id);
            if id == 121 {
                m["content"] = json!(
                    "First wrapped prompt: follow this line of text across a narrow pane. "
                        .repeat(5)
                );
            }
            m
        },
        720.,
    );
    assert_eq!(scale::chat_text_percent(), 150);
}

/// A coalesced leading row leaves a measured offset on the first survivor.
#[gpui::test]
fn first_survivor_keeps_its_existing_inset(cx: &mut TestAppContext) {
    install_test_guards();
    let chat = long_transcript_workspace("join", 60);
    let (w, mut v) = open_ws(chat, ConnectionMode::Connected, (1120., 760.), cx);
    draw_frame(&mut v);
    edit(&w, &mut v, |ws| {
        let metrics = ws.transcript_follow.window_metrics.active().unwrap();
        ws.transcript_follow
            .jump_to_offset(&ws.transcript_scroll, metrics.row_body_top(1));
    });
    let before = w.read_with(&v, |ws, _| reading(ws)).unwrap();
    assert_eq!(before.id, "m-1");
    assert!(before.body > before.slot);
    let first = frame(
        &mut v,
        |ws| {
            ws.workspace.transcript.messages.splice(..1, older(100));
        },
        reading,
    );
    eprintln!("coalesced: {before:?} -> {first:?}");
    before.check(&first);
    before.check(&w.read_with(&v, |ws, _| reading(ws)).unwrap());
}
