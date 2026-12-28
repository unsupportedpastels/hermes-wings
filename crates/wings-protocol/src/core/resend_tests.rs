use super::*;
use crate::api::{Command, Connection, Event};
use tokio::sync::mpsc;

type Rx = mpsc::UnboundedReceiver<Command>;
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

pub(in crate::core) fn online(messages: Value) -> (Client, Rx) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "wss://example.test/api/ws".into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    client.event(Event::Connecting("wss://example.test/api/ws".into()));
    client.event(Event::Connected);
    client.reader.modern = true;
    client.install_snapshot(
        &json!({"session_id": "sess-1", "stored_session_id": "sess-1", "subscription_id": "sub-1",
            "execution_generation": 2, "messages": messages}),
        false,
    );
    while rx.try_recv().is_ok() {}
    (client, rx)
}

/// Requests sent since the last call that touch the chat.
pub(in crate::core) fn sent(rx: &mut Rx) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            out.push((id, method, params));
        }
    }
    out
}

fn rows() -> Value {
    json!([
        {"role": "user", "text": "Look", "row_id": 10,
         "media": [{"type": "image", "path": "/srv/a.png", "name": "a.png"}]},
        {"role": "assistant", "text": "A cat", "row_id": 11},
        {"role": "user", "text": "And now?", "row_id": 12},
    ])
}

fn png(name: &str) -> Attachment {
    Attachment::Bytes {
        name: name.into(),
        data: PNG.to_vec(),
    }
}

#[test]
fn pictures_are_uploaded_before_the_chat_is_cut() {
    let (mut c, mut rx) = online(rows());
    let view = c.view_id;
    assert!(c.resend_prompt(
        view,
        0,
        "Look closer".into(),
        vec![png("a.png"), png("b.png")],
        true
    ));
    assert_eq!(
        c.chat.rows.len(),
        3,
        "nothing is removed while files upload"
    );
    for path in ["/cache/a.png", "/cache/b.png"] {
        let calls = sent(&mut rx);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1, "image.attach_bytes");
        let ok = json!({"attached": true, "path": path, "mime": "image/png"});
        c.event(Event::Result {
            id: calls[0].0,
            result: Ok(ok),
        });
    }
    let cut = sent(&mut rx);
    assert_eq!((cut.len(), cut[0].1.as_str()), (1, "session.mutate"));
    assert_eq!(cut[0].2["payload"]["target_message_id"], 10);
    c.event(Event::Result {
        id: cut[0].0,
        result: Ok(json!({"operation": "rewind"})),
    });
    let submit = sent(&mut rx);
    let submit = submit.iter().find(|r| r.1 == "prompt.submit").unwrap();
    assert_eq!(submit.2["text"], "Look closer");
    assert_eq!(submit.2["attachments"][1]["path"], "/cache/b.png");
    assert_eq!((c.chat.rows.len(), c.chat.rows[0].media.len()), (1, 2));
}

#[test]
fn a_refused_picture_keeps_the_chat_and_the_edit() {
    let (mut c, mut rx) = online(rows());
    let view = c.view_id;
    assert!(!c.resend_prompt(view, 0, "Look closer".into(), Vec::new(), true));
    assert!(sent(&mut rx).is_empty(), "never sent without its picture");
    assert!(c.resend_prompt(view, 0, "Look closer".into(), vec![png("a.png")], true));
    let id = sent(&mut rx)[0].0;
    c.event(Event::Result {
        id,
        result: Err("too large".into()),
    });
    assert!(sent(&mut rx).is_empty());
    assert_eq!((c.chat.rows.len(), c.draft.as_str()), (3, "Look closer"));
    assert!(c.error.contains("a.png"));
}

#[test]
fn file_references_go_out_again() {
    let (mut c, mut rx) = online(json!([
        {"role": "user", "text": "Read", "row_id": 1,
         "media": [{"type": "file", "path": "docs/my plan.md"}]},
        {"role": "assistant", "text": "ok", "row_id": 2},
    ]));
    let view = c.view_id;
    assert!(c.resend_prompt(view, 0, "Read".into(), Vec::new(), false));
    let cut = sent(&mut rx);
    c.event(Event::Result {
        id: cut[0].0,
        result: Ok(json!({"operation": "rewind"})),
    });
    let submit = sent(&mut rx);
    let submit = submit.iter().find(|r| r.1 == "prompt.submit").unwrap();
    assert_eq!(submit.2["text"], "@file:`docs/my plan.md`\n\nRead");
}

/// From the first upload to the gateway's answer an edit is on the list of what is kept on disk.
#[test]
fn an_edit_with_a_picture_is_kept_until_the_gateway_has_it() {
    let (mut c, mut rx) = online(rows());
    let kept = |c: &Client| {
        let all = c.unsent().into_iter();
        all.map(|m| (m.text, m.files.len())).collect::<Vec<_>>()
    };
    let view = c.view_id;
    let pictures = || vec![png("a.png"), png("b.png")];
    assert!(c.resend_prompt(view, 0, "Look closer".into(), pictures(), true));
    let edit = [("Look closer".to_owned(), 2)];
    for path in ["/cache/a.png", "/cache/b.png"] {
        assert_eq!(kept(&c), edit, "before {path}");
        let id = sent(&mut rx)[0].0;
        let ok = json!({"attached": true, "path": path, "mime": "image/png"});
        c.event(Event::Result { id, result: Ok(ok) });
    }
    assert_eq!(kept(&c), edit, "while the chat is cut");
    // Running a prompt again writes nothing new, so nothing of it is kept while files upload.
    let (mut c, _rx) = online(rows());
    let view = c.view_id;
    assert!(c.resend_prompt(view, 0, "Look".into(), vec![png("a.png")], false));
    assert_eq!(kept(&c), []);
}

#[test]
fn an_added_file_goes_out_as_a_reference_and_can_go_again() {
    let (mut c, mut rx) = online(json!([
        {"role": "user", "text": "Read", "row_id": 1},
        {"role": "assistant", "text": "ok", "row_id": 2},
    ]));
    let view = c.view_id;
    let notes = Attachment::Bytes {
        name: "notes.txt".into(),
        data: b"hello".to_vec(),
    };
    assert!(c.resend_prompt(view, 0, "Read this".into(), vec![notes], true));
    let up = sent(&mut rx);
    assert_eq!((up.len(), up[0].1.as_str()), (1, "file.attach"));
    c.event(Event::Result {
        id: up[0].0,
        result: Ok(json!({"attached": true, "ref_text": "@file:/up/notes.txt"})),
    });
    let cut = sent(&mut rx);
    assert_eq!(cut[0].1, "session.mutate");
    c.event(Event::Result {
        id: cut[0].0,
        result: Ok(json!({"operation": "rewind"})),
    });
    let submit = sent(&mut rx);
    let submit = submit.iter().find(|r| r.1 == "prompt.submit").unwrap();
    assert_eq!(submit.2["text"], "@file:/up/notes.txt\n\nRead this");
    assert_eq!(c.chat.rows[0].media[0].src, "/up/notes.txt");
}
