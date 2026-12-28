use super::*;

fn at_edges(cx: &mut TestAppContext, count: usize) {
    let rows = (1..=count)
        .map(|id| {
            json!({"id":id,"role": if id%2==1 {"user"} else {"assistant"},
        "content":format!("message {id}"),"timestamp":id})
        })
        .collect();
    let (mut v, _server) = mount(cx, rows);
    let first = step(&mut v, 0., None);
    assert_eq!(first.max_y > 0., count > 2);
    let mut seq = 1;
    for dy in [250., -250.] {
        for n in 0..40 {
            let phase = if n == 0 {
                TouchPhase::Started
            } else {
                TouchPhase::Moved
            };
            let cur = step(&mut v, dy, Some(phase));
            assert!(cur.off_y <= 0.5 && cur.off_y >= -cur.max_y - 0.5);
            if n >= 30 {
                let expected = if dy > 0. { 0. } else { -cur.max_y };
                assert!(
                    (cur.off_y - expected).abs() < 0.6,
                    "{dy} {n} {} {expected}",
                    cur.off_y
                );
                assert!(!cur.blocks.is_empty());
                seq += 1;
                v.update(|win, app| {
                    app.global_mut::<Pcg>().0.event(Event::Notification {
                        method: "event".into(),
                        params: json!({"type":"message.delta","session_id":"rt:fling","seq":seq,
                            "subscription_id":"sub","replay_epoch":"ep","execution_generation":1,
                            "payload":{"text":format!(" delta{seq}")}}),
                    });
                    let ws = win.root::<WingsWorkspace>().flatten().unwrap();
                    ws.update(app, |ws, cx| ws.project_client_now(cx));
                });
            }
        }
        step(&mut v, 0., Some(TouchPhase::Ended));
    }
    v.update(|_, app| {
        let c = &app.global::<Pcg>().0;
        assert!(c.tabs[0].chat.rows.last().unwrap().text.contains("delta21"));
    });
}

#[gpui::test]
fn wheel_past_both_ends_while_streaming(cx: &mut TestAppContext) {
    at_edges(cx, 48);
}

#[gpui::test]
fn wheel_short_streaming_chat(cx: &mut TestAppContext) {
    at_edges(cx, 2);
}
