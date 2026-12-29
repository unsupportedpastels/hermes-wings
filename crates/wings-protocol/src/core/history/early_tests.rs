//! A chat of an agent that is still connecting: seen at once, read once, and only looked at.
use super::older_tests::{Gateway, loaded_from, settle};
use super::slow_load_tests::{modern_client, omitted_resume, take_rpc};
use super::*;
use crate::api::{Command, Event};
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

type Commands = UnboundedReceiver<Command>;

/// Wings right after its start: dialing, with what an earlier run left on disk.
fn dialing(gw: &Gateway, dir: &std::path::Path) -> (Client, Commands) {
    let (mut c, mut rx) = modern_client(&gw.base, "default");
    c.phase = Phase::Lost;
    c.one_use = false;
    c.dial();
    assert!(c.phase == Phase::Connecting);
    c.reader.saved = Some(Arc::new(saved::SavedChats::new(dir.to_owned())));
    c.event(Event::Connecting("dial".into()));
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn online(c: &mut Client, rx: &mut Commands, total: u64) {
    c.event(Event::Connected);
    c.reader.modern = true;
    let id = take_rpc(rx, "session.resume");
    c.event(Event::Result {
        id,
        result: Ok(omitted_resume("a", 1, 1, total, false, Value::Null)),
    });
}

fn until(c: &mut Client, done: impl Fn(&Client) -> bool) {
    for _ in 0..1_000 {
        c.poll_history(|| {});
        if done(c) {
            return;
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    panic!("did not happen");
}

struct Dir(std::path::PathBuf);
impl Dir {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("wings-early-{}", uuid::Uuid::new_v4())))
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A gateway with a chat of 300 messages that was open before, and its copy on disk.
fn seen_before() -> (Gateway, Dir) {
    let (gw, dir) = (Gateway::start(300), Dir::new());
    gw.tags.store(true, Ordering::SeqCst);
    let (mut c, mut rx) = dialing(&gw, &dir.0);
    c.open_session_in_place("a");
    until(&mut c, |c| {
        !c.history.is_loading() && !c.chat.rows.is_empty()
    });
    online(&mut c, &mut rx, 300);
    settle(&mut c);
    for _ in 0..500 {
        let files = std::fs::read_dir(&dir.0).into_iter().flatten().flatten();
        let deep = files.flat_map(|g| std::fs::read_dir(g.path()).unwrap().flatten());
        let mut chats = deep.flat_map(|i| std::fs::read_dir(i.path()).unwrap().flatten());
        if chats.any(|f| f.path().extension().is_some_and(|e| e == "chat")) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    crate::http_proxy::clear_conditional_cache_for_origin(&gw.base);
    (gw, dir)
}

fn whole_pages(gw: &Gateway) -> usize {
    gw.asked().iter().filter(|(n, _)| *n > 1).count()
}

#[test]
fn copy_on_disk_shows_while_connecting_and_the_early_read_is_the_only_one() {
    let (gw, dir) = seen_before();
    let before = whole_pages(&gw);
    let (mut c, mut rx) = dialing(&gw, &dir.0);
    let quiet = gw.hold.lock().unwrap();
    c.open_session_in_place("a");
    until(&mut c, |c| !c.chat.rows.is_empty());
    assert!(c.phase == Phase::Connecting && c.history.is_unconfirmed());
    assert_eq!(loaded_from(&c), 270);

    // Looked at only: no question, nothing goes out, nothing older is asked for.
    assert!(!c.show_question() && c.approval_cards().is_empty());
    let view = c.view_id;
    c.start_rewind(0, "again".into(), "edit");
    assert!(!c.read_older(view) && rx.try_recv().is_err());
    let keys = |c: &Client| c.chat.rows.iter().map(|r| r.key).collect::<Vec<_>>();
    let shown = (keys(&c), c.chat.timeline_revision);

    drop(quiet);
    until(&mut c, |c| !c.history.is_loading());
    assert!(c.phase == Phase::Connecting && !c.history.is_unconfirmed());
    assert_eq!(shown, (keys(&c), c.chat.timeline_revision), "no repaint");
    assert_eq!(gw.sent.lock().unwrap().last(), Some(&(304, 0)));
    online(&mut c, &mut rx, 300);
    settle(&mut c);
    assert_eq!(
        whole_pages(&gw) - before,
        1,
        "one read for click and connection"
    );
    assert_eq!(keys(&c), shown.0);
    assert!(c.history.has_older() && c.history.error.is_none());
}

#[test]
fn early_read_that_is_still_under_way_is_kept_when_the_agent_comes_online() {
    let (gw, dir) = (Gateway::start(300), Dir::new());
    let (mut c, mut rx) = dialing(&gw, &dir.0);
    let quiet = gw.hold.lock().unwrap();
    c.open_session_in_place("a");
    until(&mut c, |_| !gw.asked().is_empty());
    online(&mut c, &mut rx, 300);
    drop(quiet);
    settle(&mut c);
    assert_eq!(whole_pages(&gw), 1);
    assert_eq!(loaded_from(&c), 270);
}

#[test]
fn old_copy_is_replaced_even_when_the_connection_needed_two_tries() {
    let (gw, dir) = seen_before();
    let (mut c, mut rx) = dialing(&gw, &dir.0);
    let quiet = gw.hold.lock().unwrap();
    c.open_session_in_place("a");
    until(&mut c, |c| !c.chat.rows.is_empty());
    c.event(Event::Disconnected("connection reset".into()));
    assert!(c.phase == Phase::Lost);
    c.poll_history(|| {});
    assert_eq!(loaded_from(&c), 270, "still there to read");
    *gw.stored.lock().unwrap() = (303, 1, "edited");
    drop(quiet);
    c.dial();
    c.event(Event::Connecting("dial".into()));
    online(&mut c, &mut rx, 303);
    assert!(c.history.is_unconfirmed(), "until the gateway has answered");
    c.start_rewind(0, "again".into(), "edit");
    assert_eq!(c.chat.rows[0].text, "message 270", "not yet");
    settle(&mut c);
    let now: Vec<_> = c.chat.rows.iter().map(|r| r.text.clone()).collect();
    let want: Vec<_> = (273..303).map(|n| format!("edited {n}")).collect();
    assert_eq!(now, want);
    assert!(!c.history.is_unconfirmed());
}

#[test]
fn failed_early_read_says_nothing_and_the_opening_reads_again() {
    let (gw, dir) = (Gateway::start(300), Dir::new());
    let (mut c, mut rx) = dialing(&gw, &dir.0);
    gw.down.store(true, Ordering::SeqCst);
    c.open_session_in_place("a");
    until(&mut c, |c| {
        !gw.asked().is_empty() && !c.history.is_loading()
    });
    assert!(c.history.error.is_none() && c.chat.rows.is_empty());
    let asked = gw.asked().len();
    for _ in 0..5 {
        c.poll_history(|| {});
    }
    assert_eq!(gw.asked().len(), asked, "not again before it is online");
    gw.down.store(false, Ordering::SeqCst);
    online(&mut c, &mut rx, 300);
    settle(&mut c);
    assert_eq!(loaded_from(&c), 270);
}

#[test]
fn early_read_names_the_agent_the_chat_belongs_to() {
    let gw = Gateway::start(0);
    let (mut c, _rx) = modern_client(&gw.base, "default");
    c.agents = vec!["default".into(), "birch".into()];
    assert!(c.open_agent_session_in_place("birch", "a"));
    assert!(c.phase == Phase::Connecting && c.profile() == "birch");
    until(&mut c, |_| !gw.asked().is_empty());
    assert!(gw.heads.lock().unwrap()[0].contains("profile=birch"));
}

/// The prompt of a turn that runs while the chat is loaded again is shown once, whether the page
/// that arrives has it already or not.
#[test]
fn prompt_sent_around_a_reload_shows_exactly_once() {
    const PROMPT: &str = "message 300";
    let shown = |c: &Client| c.chat.rows.iter().filter(|r| r.text == PROMPT).count();
    for stored in [300, 301] {
        let (gw, dir) = seen_before();
        let (mut c, mut rx) = dialing(&gw, &dir.0);
        let quiet = gw.hold.lock().unwrap();
        c.open_session_in_place("a");
        until(&mut c, |c| !c.chat.rows.is_empty());
        c.draft = PROMPT.into();
        assert!(!c.send_checked(), "not while connecting");
        online(&mut c, &mut rx, 300);
        assert!(!c.send_checked(), "not on a copy nobody confirmed");
        assert_eq!((c.draft.as_str(), shown(&c)), (PROMPT, 0));
        drop(quiet);
        settle(&mut c);
        while rx.try_recv().is_ok() {}

        assert!(c.send_checked() && c.draft.is_empty());
        let sent: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|cmd| match cmd {
                Command::Rpc { method, params, .. } if method == "prompt.submit" => Some(params),
                _ => None,
            })
            .collect();
        assert_eq!((sent.len(), shown(&c)), (1, 1));

        // The connection drops before the gateway has said anything about it.
        c.event(Event::Disconnected("connection reset".into()));
        gw.stored.lock().unwrap().0 = stored;
        c.dial();
        c.event(Event::Connecting("dial".into()));
        c.event(Event::Connected);
        c.reader.modern = true;
        let id = take_rpc(&mut rx, "session.events.since");
        c.event(Event::Result {
            id,
            result: Err("snapshot required".into()),
        });
        let id = take_rpc(&mut rx, "session.resume");
        let pending = json!([{"id": "p-1", "admission_id": "adm-1",
            "input_id": sent[0]["submission_id"],
            "status": "started", "role": "user", "text": PROMPT}]);
        c.event(Event::Result {
            id,
            result: Ok(omitted_resume("a", 2, 5, stored as u64, true, pending)),
        });
        for _ in 0..150 {
            assert_eq!(shown(&c), 1, "{stored} stored");
            c.poll_history(|| {});
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(c.chat.rows.last().unwrap().text, PROMPT);
        assert!(c.draft.is_empty() && c.queue.entries.is_empty());
        let again = std::iter::from_fn(|| rx.try_recv().ok())
            .any(|cmd| matches!(cmd, Command::Rpc { method, .. } if method == "prompt.submit"));
        assert!(!again, "sent once");
    }
}

/// While a saved copy is unconfirmed — even after `session.resume` arrives — no approval,
/// question or password prompt is shown or answerable, and edit, react and send are blocked.
/// Once the gateway confirms the page, the waiting prompts appear without being dropped.
#[test]
fn unconfirmed_copy_blocks_prompts_and_actions_until_confirmed() {
    use crate::core::reactions::ReactionStore;
    use crate::core::secret_prompts::SecretAnswer;
    use crate::secret::SecretText;

    let (gw, dir) = seen_before();
    let (mut c, mut rx) = dialing(&gw, &dir.0);
    let quiet = gw.hold.lock().unwrap();
    c.open_session_in_place("a");
    until(&mut c, |c| !c.chat.rows.is_empty());
    let view = c.view_id;
    assert!(c.history.is_unconfirmed());
    // Saved data cannot show or stop a running turn before the server confirms it.
    assert!(!c.chat.busy);
    c.stop();
    assert!(!c.queue.parked && rx.try_recv().is_err());

    // Bring the agent online and attach the session while the HTTP tail is still held.
    online(&mut c, &mut rx, 300);
    while rx.try_recv().is_ok() {}
    assert!(c.phase == Phase::Online && c.chat.id == "rt:a" && c.history.is_unconfirmed());

    // Raise a live approval, a clarify question, and a session-scoped secret prompt.
    let exec_gen = c.chat.generation;
    c.chat.ask(
        json!("appr-1"),
        Some(exec_gen),
        true,
        json!({"command": "echo hi", "choices": ["once", "deny"]}),
    );
    c.chat.ask(
        json!("clar-1"),
        Some(exec_gen),
        false,
        json!({"question": "Proceed?"}),
    );
    let dec = c.decision().expect("question exists in tab");
    c.event(Event::Request {
        id: json!("sec-1"),
        method: "sudo".into(),
        params: json!({"session_id": "rt:a", "profile_key": "default", "command": "apt update"}),
    });
    let sec_key = c
        .secret_prompts()
        .next()
        .expect("secret prompt stored")
        .key
        .clone();

    // Nothing is shown or actionable while the copy is unconfirmed.
    assert!(c.approval_cards().is_empty());
    assert!(!c.show_question());
    assert!(c.secret_prompt_for(Some(view)).is_none());
    assert!(!c.answer_for(&dec, "once"));
    c.approve_with_scope("appr-1", "once");
    let mut pw = SecretText::from("synthetic-pw".to_owned());
    assert_eq!(
        c.answer_secret_prompt(&sec_key, &mut pw),
        SecretAnswer::Offline
    );
    c.start_rewind(0, "edit attempt".into(), "edit");
    c.draft = "draft kept".into();
    assert!(!c.send_checked());
    assert_eq!(c.draft, "draft kept");
    assert!(!c.submit_hidden("hidden".into()));
    let (scope, rows) = c.reaction_rows(view).expect("reaction rows");
    let mut rstore = ReactionStore::default();
    if let Some(row) = rows.first().copied()
        && let Some(write) = rstore.begin(&scope, row, "👍")
    {
        assert!(c.send_reaction(view, &write).try_recv().unwrap().is_err());
    }
    assert!(
        rx.try_recv().is_err(),
        "no RPC may leave on unconfirmed copy"
    );

    // Even if the tail stops loading while unconfirmed (simulated failure), send stays blocked.
    c.history.pending = None;
    c.history.running = None;
    assert!(!c.send_checked());
    assert_eq!(c.draft, "draft kept");

    // Confirming the page clears `is_unconfirmed` and keeps the secret prompt + cards intact.
    c.history.replace_all(false);
    drop(quiet);
    assert!(!c.approval_cards().is_empty());
    assert!(c.show_question());
    assert!(c.secret_prompt_for(Some(view)).is_some());
}

#[test]
fn chat_open_first_frame_has_the_saved_copy_and_reads_past_the_fold() {
    let (gw, dir) = seen_before();
    let (mut c, mut rx) = dialing(&gw, &dir.0);
    let quiet = gw.hold.lock().unwrap();
    c.open_session_in_place("a");
    assert!(
        c.history.is_unconfirmed(),
        "before the first poll or socket reply"
    );
    assert_eq!(loaded_from(&c), 270);
    drop(quiet);
    settle(&mut c);
    let view = c.view_id;
    assert!(
        c.read_older(view),
        "the short folded page can grow before hello"
    );
    settle(&mut c);
    assert_eq!(loaded_from(&c), 150);
    online(&mut c, &mut rx, 300);
    settle(&mut c);
    assert_eq!(loaded_from(&c), 150);
}

#[test]
fn chat_open_during_backoff_reads_without_waiting_for_a_dial() {
    let gw = Gateway::start(79);
    let (mut c, _rx) = modern_client(&gw.base, "default");
    c.lost("Gateway connection reset by peer".into());
    c.open_session_in_place("a");
    assert_eq!(c.phase, Phase::Connecting);
    settle(&mut c);
    assert_eq!(loaded_from(&c), 49);
}

#[test]
fn chat_open_when_the_handshake_does_not_offer_omission_still_reads() {
    let gw = Gateway::start(79);
    let (mut c, mut rx) = modern_client(&gw.base, "default");
    c.reader.modern = false;
    c.open_session_in_place("a");
    let id = take_rpc(&mut rx, "session.resume");
    settle(&mut c);
    assert_eq!(c.chat.rows.len(), 30);
    c.event(Event::Result {
        id,
        result: Ok(json!({"session_id":"a", "messages":[{"role":"user","content":"inline"}]})),
    });
    assert_eq!(c.chat.rows.len(), 1);
    assert_eq!(c.chat.rows[0].text, "inline");
}

#[test]
fn chat_open_resume_does_not_cancel_the_page_unfolding_the_chat() {
    let gw = Gateway::start(79);
    let (mut c, mut rx) = modern_client(&gw.base, "default");
    c.open_session_in_place("a");
    c.history.listed = Some(79);
    let id = take_rpc(&mut rx, "session.resume");
    settle(&mut c);
    let quiet = gw.hold.lock().unwrap();
    let view = c.view_id;
    assert!(c.read_older(view));
    until(&mut c, |_| gw.asked().len() == 2);
    c.event(Event::Result {
        id,
        result: Ok(omitted_resume("a", 1, 1, 79, true, json!([]))),
    });
    drop(quiet);
    settle(&mut c);
    assert_eq!(gw.asked(), [(30, None), (120, Some(49))]);
    assert_eq!(loaded_from(&c), 0);
}

#[test]
fn chat_open_reads_past_the_fold_before_resume() {
    let gw = Gateway::start(79);
    let (mut c, mut rx) = modern_client(&gw.base, "default");
    c.open_session_in_place("a");
    let id = take_rpc(&mut rx, "session.resume");
    settle(&mut c);
    assert!(c.opening() && c.history.has_older());
    let view = c.view_id;
    assert!(c.read_older(view));
    settle(&mut c);
    assert_eq!(loaded_from(&c), 0);
    c.event(Event::Result {
        id,
        result: Ok(omitted_resume("a", 1, 1, 79, true, json!([]))),
    });
    settle(&mut c);
    assert_eq!(loaded_from(&c), 0);
    assert_eq!(gw.asked(), [(30, None), (120, Some(49))]);
}

/// The tabs of the last run wait asleep, also while Wings connects.
#[test]
fn sleeping_tabs_read_nothing_while_connecting() {
    use crate::core::saved_tabs::SavedTab;
    let (gw, dir) = (Gateway::start(300), Dir::new());
    let (mut c, _rx) = dialing(&gw, &dir.0);
    let saved = ["a", "b"].map(|chat| SavedTab {
        agent: "default".into(),
        chat: chat.into(),
        ..SavedTab::default()
    });
    assert!(c.restore_tabs(&saved).iter().all(Option::is_some));
    for _ in 0..20 {
        c.poll_history(|| {});
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(gw.asked().is_empty());
    c.select(1);
    until(&mut c, |c| !c.chat.rows.is_empty());
    assert_eq!(gw.asked().len(), 1, "only the one that is looked at");
}
