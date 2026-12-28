//! A chat is opened with one short read; more is read only when somebody needs it.
use std::io::Read;
use std::net::TcpListener;

use gpui::{point, px};

use super::*;
use crate::workspace::workspace_scroll::older::{self, AfterWhole};

type Asked = Arc<Mutex<Vec<(String, usize)>>>;

/// Serves chats of 300 messages page by page, and notes what was asked for.
fn paged_gateway() -> (String, Asked) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let asked = Asked::default();
    let log = Arc::clone(&asked);
    std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let (mut head, mut byte) = (Vec::new(), [0]);
            while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|n| n == 1) {
                head.push(byte[0]);
            }
            let head = String::from_utf8_lossy(&head).into_owned();
            let path = head.split_whitespace().nth(1).unwrap_or_default();
            let mut parts = path.split(['?', '&']);
            let route = parts.next().unwrap_or_default();
            let mut params = parts.filter_map(|p| p.split_once('='));
            let sid = route
                .strip_prefix("/api/sessions/")
                .and_then(|r| r.strip_suffix("/messages"));
            let (status, body) = if let Some(sid) = sid {
                let query: std::collections::HashMap<_, _> = params.by_ref().collect();
                let limit: usize = query["limit"].parse().unwrap();
                let end: usize = query
                    .get("before_cursor")
                    .map_or(300, |c| c[1..].parse().unwrap());
                let start = end.saturating_sub(limit);
                log.lock().unwrap().push((sid.to_owned(), limit));
                let row = |n: usize| {
                    let role = ["user", "assistant"][n % 2];
                    json!({"id": n + 1, "role": role, "content": format!("message number {n}."), "timestamp": 1000 + n})
                };
                let rows: Vec<_> = (start..end).map(row).collect();
                let more = start > 0;
                let page = json!({"session_id": sid, "profile": "default", "messages": rows,
                    "pagination": {"limit": limit, "order": "latest", "returned": end - start,
                        "has_more": more, "next_cursor": more.then(|| format!("c{start}"))}});
                (200, page.to_string())
            } else {
                (404, "{}".to_owned())
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status} Reply\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (url, asked)
}

struct App {
    win: WindowHandle<WingsWorkspace>,
    vcx: VisualTestContext,
    rx: UnboundedReceiver<Command>,
    asked: Asked,
}

impl App {
    fn start(cx: &mut TestAppContext) -> Self {
        let (url, asked) = paged_gateway();
        install_test_guards();
        let conn = Connection {
            url,
            token: "synthetic-token".into(),
            profile: "default".into(),
            ..Default::default()
        };
        let (handle, rx, _events, _wake) = synth_runtime();
        let opts = RuntimeOptions::default();
        cx.update(|cx| register_globals(cx, opts.clone(), Some(handle)));
        let size = gpui::size(px(1280.0), px(900.0));
        let win = cx.open_window(size, |w, cx| {
            WingsWorkspace::new_for_options(opts.clone(), w, cx)
        });
        let vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.background_executor.allow_parking();
        let mut app = Self {
            win,
            vcx,
            rx,
            asked,
        };
        app.update(|ws, w, cx| {
            ws.connect_connection(conn, w, cx);
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Connecting("dial".into()));
                let ready = json!({"type": "gateway.ready", "payload": {"change_events": true,
                    "gateway_protocol": 1, "capabilities": {"supports_prompt_fold": true}}});
                g.0.event(Event::Notification {
                    method: "event".into(),
                    params: ready,
                });
                g.0.event(Event::Connected);
            });
            ws.sync_from_client(w, cx);
        });
        reply(&mut app.vcx, &mut app.rx, &live(false));
        app
    }

    fn update(
        &mut self,
        change: impl FnOnce(&mut WingsWorkspace, &mut gpui::Window, &mut gpui::Context<WingsWorkspace>),
    ) {
        self.win.update(&mut self.vcx, change).unwrap();
    }

    fn see<R>(&self, read: impl FnOnce(&WingsWorkspace) -> R) -> R {
        self.win.read_with(&self.vcx, |ws, _| read(ws)).unwrap()
    }

    /// Lets reads arrive and draws, until nothing has been asked for a while.
    fn settle(&mut self) {
        let mut quiet = 0;
        while quiet < 15 {
            let reading = self.vcx.update(|w, cx| {
                let reading = cx.update_global::<Pcg, _>(|g, _| {
                    g.0.poll_history(|| {});
                    g.0.tabs[g.0.selected].history.is_loading()
                });
                w.refresh();
                w.draw(cx).clear(cx);
                reading
            });
            self.update(|ws, w, cx| ws.sync_from_client(w, cx));
            self.vcx.run_until_parked();
            quiet = if reading { 0 } else { quiet + 1 };
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn open(&mut self, sid: &str) {
        self.update(|ws, w, cx| {
            cx.update_global::<Pcg, _>(|g, _| g.0.open_session_in_place(sid));
            ws.sync_from_client(w, cx);
        });
        for (id, method, _) in drain_rpcs(&mut self.rx) {
            if method == "session.resume" {
                let snapshot = json!({"session_id": format!("rt:{sid}"), "stored_session_id": sid,
                    "profile": "default", "subscription_id": format!("sub:{sid}"), "replay_epoch": "ep",
                    "last_sequence": 1, "revision": 1, "execution_generation": 1, "message_count": 300,
                    "messages": [], "messages_omitted": true, "running": false});
                self.vcx.update(|_, cx| {
                    cx.update_global::<Pcg, _>(|g, _| {
                        g.0.event(Event::Result {
                            id,
                            result: Ok(snapshot),
                        });
                    });
                });
            }
        }
        self.settle();
    }

    /// Page sizes asked for `sid`, without the check of the newest message.
    fn pages(&self, sid: &str) -> Vec<usize> {
        let asked = self.asked.lock().unwrap();
        let mine = asked.iter().filter(|(s, n)| s == sid && *n > 1);
        mine.map(|(_, n)| *n).collect()
    }

    fn count(&self) -> usize {
        self.see(|ws| ws.workspace.transcript.messages.len())
    }
}

#[gpui::test]
fn opening_is_one_read_and_scrolling_up_reads_page_by_page(cx: &mut TestAppContext) {
    let mut app = App::start(cx);
    app.open("a");
    assert_eq!((app.pages("a"), app.count()), (vec![30], 30));

    // Reading on reaches the first message without ever asking twice.
    for _ in 0..200 {
        app.update(|ws, _, cx| {
            let at = ws.transcript_scroll.offset();
            let y = (at.y + px(400.0)).min(px(0.0));
            ws.transcript_scroll.set_offset(point(at.x, y));
            cx.notify();
        });
        app.settle();
        if app.count() == 300 {
            break;
        }
    }
    assert_eq!(
        (app.pages("a"), app.count()),
        (vec![30, 120, 120, 120], 300)
    );
}

#[gpui::test]
fn find_select_all_and_reply_read_whole_but_rail_hover_does_not(cx: &mut TestAppContext) {
    let mut app = App::start(cx);
    let whole = vec![30, 500];

    app.open("find");
    app.update(|ws, w, cx| {
        crate::workspace::find_glue::open_or_refocus(ws, w, cx);
        crate::workspace::find_glue::apply_query(ws, "number 7.".into(), true, cx);
    });
    app.settle();
    assert_eq!((app.pages("find"), app.count()), (whole.clone(), 300));
    let hits = app.see(|ws| ws.workspace.transcript.find.matches.len());
    assert_eq!(hits, 1, "it is in the part that was not loaded");

    app.open("all");
    app.update(|ws, _, cx| {
        let tr = &ws.workspace.transcript;
        assert!(tr.selection.select_all(&tr.messages));
        older::want_whole(ws, Some(AfterWhole::SelectAll), cx);
    });
    app.settle();
    assert_eq!(app.pages("all"), whole);
    let text = app.see(|ws| {
        let tr = &ws.workspace.transcript;
        tr.selection.selected_text(&tr.messages)
    });
    assert!(text.contains("message number 0.") && text.contains("message number 299."));

    app.open("rail");
    app.update(|ws, _, _| {
        ws.workspace.transcript.timeline.set_hovered_index(Some(0));
    });
    app.settle();
    assert_eq!((app.pages("rail"), app.count()), (vec![30], 30));

    // This gateway has no timeline endpoint. Its first tick still exposes one
    // earlier page, and the newly revealed first prompt is a real jump target.
    let click = |app: &mut App, tick: f32| {
        let rail = app.vcx.debug_bounds("thread-timeline").unwrap();
        let pos = point(rail.center().x, rail.origin.y + px(7.0 * tick + 3.5));
        app.vcx
            .simulate_mouse_move(pos, None, gpui::Modifiers::default());
        app.vcx.simulate_click(pos, gpui::Modifiers::default());
        app.settle();
    };
    click(&mut app, 0.0);
    assert_eq!((app.pages("rail"), app.count()), (vec![30, 120], 150));
    assert_eq!(
        app.see(|ws| ws.workspace.transcript.messages[0].content.clone()),
        "message number 150."
    );
    assert!(app.see(|ws| ws.transcript_scroll.offset().y < px(0.0)));
    click(&mut app, 1.0);
    assert_eq!(app.see(|ws| ws.transcript_scroll.offset().y), px(0.0));
    assert_eq!((app.pages("rail"), app.count()), (vec![30, 120], 150));

    app.open("reply");
    app.update(|ws, _, cx| {
        let target = "history-synthetic-reply-row-6";
        crate::workspace_actions::reply_glue::jump_to_reply(ws, target, cx);
    });
    app.settle();
    assert_eq!((app.pages("reply"), app.count()), (whole, 300));
}
