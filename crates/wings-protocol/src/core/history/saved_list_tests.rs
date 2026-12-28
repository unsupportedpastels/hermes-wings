use super::super::saved::forget_gateway;
use super::*;
use crate::api::{Command, Event};
use std::path::PathBuf;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

type Rx = UnboundedReceiver<Command>;
const URL: &str = "https://list.example.test";

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("wings-list-{}", uuid::Uuid::new_v4()));
        Self(dir)
    }
    /// The files that hold a list.
    fn lists(&self) -> Vec<PathBuf> {
        let dirs = |d: &PathBuf| -> Vec<PathBuf> {
            let all = std::fs::read_dir(d).into_iter().flatten().flatten();
            all.map(|e| e.path()).collect()
        };
        let files = dirs(&self.0).into_iter().flat_map(|g| dirs(&g));
        files
            .flat_map(|i| dirs(&i))
            .filter(|f| f.extension().is_some_and(|e| e == "list"))
            .collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn row(id: &str, title: &str, preview: &str, at: f64) -> Value {
    json!({"id": id, "title": title, "preview": preview, "last_active": at, "running": true,
           "message_count": 3, "model": "m", "source": "desktop", "unread": id == "s1"})
}

fn answer(c: &mut Client, rx: &mut Rx, rows: &Value) {
    while let Ok(cmd) = rx.try_recv() {
        let Command::Rpc { id, method, params } = cmd else {
            continue;
        };
        let result = match method.as_str() {
            "session.list" if params["scope"] == "stored" => json!({"sessions": rows}),
            "session.list" => json!({"sessions": []}),
            "profiles.list" => json!({"profiles": [{
                "name": "default", "display_name": "Ada", "is_default": true, "secret": "x",
                "canonical_session": {"preview": "said aloud"}, "worker_session": null,
                "last_session": {"title": "t"}
            }]}),
            _ => continue,
        };
        let result = Ok(result);
        c.event(Event::Result { id, result });
    }
}

/// A client that has read its lists.
fn used(folder: &Folder, rows: &Value) -> (Client, Rx) {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.keep_chats_in(folder.0.clone());
    c.connect(account(URL, "tok-sample"));
    c.event(Event::Connecting("d".into()));
    c.event(Event::Connected);
    answer(&mut c, &mut rx, rows);
    (c, rx)
}

fn account(url: &str, token: &str) -> Connection {
    Connection {
        url: url.into(),
        token: token.into(),
        ..Default::default()
    }
}

/// A client that has just been started.
fn starting(folder: &Folder, token: &str) -> (Client, Rx) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.keep_chats_in(folder.0.clone());
    c.connect(account(URL, token));
    (c, rx)
}

fn keep(c: &Client) -> Written {
    c.list_image(json!({"mine": 1})).unwrap().write(None)
}

fn rpcs(rx: &mut Rx) -> Vec<String> {
    let sent = std::iter::from_fn(|| rx.try_recv().ok());
    sent.filter_map(|c| match c {
        Command::Rpc { method, .. } => Some(method),
        _ => None,
    })
    .collect()
}

#[test]
fn the_list_is_back_at_once_without_any_message_and_nothing_runs() {
    let folder = Folder::new();
    let rows = json!([
        row("s1", "One", "hello there", 5.0),
        row("s2", "", "my secret plan", 3.0)
    ]);
    let (c, _rx) = used(&folder, &rows);
    keep(&c);
    let text = std::fs::read_to_string(&folder.lists()[0]).unwrap();
    for never in ["secret", "hello there", "said aloud", "tok-sample", URL] {
        assert!(!text.contains(never), "{never}");
    }

    let (mut c, mut rx) = starting(&folder, "tok-sample");
    assert_eq!(c.show_saved_list(), Some(json!({"mine": 1})));
    let shown: Vec<_> = c
        .sessions
        .iter()
        .map(|s| (&*s.id, &*s.title, s.busy))
        .collect();
    assert_eq!(
        shown,
        [("s1", "One", false), ("s2", "Untitled session", false)]
    );
    assert!(c.session_extras["s1"].unread);
    assert_eq!(c.effective_roster()[0].display_name, "Ada");
    assert!(c.list_unconfirmed() && !c.list_settled);
    assert!(
        c.list_image(Value::Null).is_none(),
        "not written before it is confirmed"
    );

    // The gateway is asked whether it still holds, not for all of it.
    c.event(Event::Connecting("d".into()));
    c.event(Event::Connected);
    let sent = rpcs(&mut rx);
    assert!(!sent.contains(&"session.list".to_owned()), "{sent:?}");
    assert!(c.take_list_check());
    assert!(c.confirm_list([("s2", "my secret plan")].into_iter()));
    assert_eq!(c.sessions[1].title, "my secret plan");
}

#[test]
fn an_unchanged_list_is_not_written_again_and_an_empty_one_goes() {
    let folder = Folder::new();
    let (mut c, mut rx) = used(&folder, &json!([row("s1", "One", "", 5.0)]));
    let written = keep(&c);
    std::fs::remove_file(&folder.lists()[0]).unwrap();
    let written = c
        .list_image(json!({"mine": 1}))
        .unwrap()
        .write(Some(written));
    assert!(folder.lists().is_empty(), "the same again");
    let written = c
        .list_image(json!({"mine": 2}))
        .unwrap()
        .write(Some(written));
    assert_eq!(folder.lists().len(), 1);
    c.list(false);
    answer(&mut c, &mut rx, &json!([]));
    c.list_image(json!({"mine": 2}))
        .unwrap()
        .write(Some(written));
    assert!(folder.lists().is_empty());
}

#[test]
fn nobody_else_sees_it_and_damage_or_signing_out_ends_it() {
    let folder = Folder::new();
    let rows = json!([row("s1", "One", "", 5.0)]);
    let (c, _rx) = used(&folder, &rows);
    keep(&c);
    assert!(starting(&folder, "tok-other").0.show_saved_list().is_none());
    let file = folder.lists().remove(0);
    let good = std::fs::read(&file).unwrap();
    std::fs::write(&file, &good[..good.len() - 9]).unwrap();
    assert!(
        starting(&folder, "tok-sample")
            .0
            .show_saved_list()
            .is_none()
    );
    assert!(!file.exists());

    keep(&c);
    let removed = SavedChats::new(folder.0.clone());
    forget_gateway_in(&removed);
    assert!(
        starting(&folder, "tok-sample")
            .0
            .show_saved_list()
            .is_none()
    );
    // The real sign-out takes the same way for the folder of the app.
    forget_gateway(URL);
}

fn forget_gateway_in(saved: &SavedChats) {
    let place = saved.list_place(&account(URL, "tok-sample")).unwrap();
    std::fs::remove_dir_all(place.path().parent().unwrap().parent().unwrap()).unwrap();
}

#[test]
fn a_difference_found_while_connecting_loads_the_list_at_once() {
    let folder = Folder::new();
    let (c, _rx) = used(&folder, &json!([row("s1", "One", "", 5.0)]));
    keep(&c);
    let (mut c, mut rx) = starting(&folder, "tok-sample");
    c.show_saved_list().unwrap();
    c.early_check_started();
    assert!(!c.early_check_done(true));
    c.event(Event::Connecting("d".into()));
    c.event(Event::Connected);
    assert!(!c.take_list_check());
    answer(&mut c, &mut rx, &json!([row("s9", "Nine", "", 9.0)]));
    assert_eq!(c.sessions[0].id, "s9");
    assert!(!c.list_unconfirmed());

    // Connected first: the comparison under way is waited for.
    let (mut c, mut rx) = starting(&folder, "tok-sample");
    c.show_saved_list().unwrap();
    c.early_check_started();
    c.event(Event::Connecting("d".into()));
    c.event(Event::Connected);
    assert!(!c.take_list_check() && !rpcs(&mut rx).contains(&"session.list".to_owned()));
    assert!(c.early_check_done(false) && c.take_list_check());
}
