//! Desktop sidebar parity for empty and untitled chats: the listing asks for
//! chats with at least one message (api/sessions.ts:297-307) and names an
//! untitled chat 'Untitled chat', never its id (lib/chat-runtime.ts:73-75;
//! i18n/redesign/en.ts:724).
use super::*;

const EMPTY: &str = "local-eb7903ec6c9cf5031c3759aa";

fn online() -> (Client, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "http://127.0.0.1:1".into(),
        token: "synthetic".into(),
        profile: "qa".into(),
        oauth: true,
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type":"gateway.ready","payload":{"session_authority":true,"resumed_handshake":true}}),
    });
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (c, rx)
}

/// Refresh the sidebar and answer its stored and live `session.list` reads.
fn refresh(
    c: &mut Client,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    stored: Value,
    live: Value,
) {
    while rx.try_recv().is_ok() {}
    // Retire the connect-time reads so this refresh is the one answered.
    c.pending
        .retain(|_, p| !matches!(p.action, Action::List { .. }));
    c.list(false);
    let mut asked = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && method == "session.list"
        {
            asked.push((id, params["scope"] == "stored"));
        }
    }
    assert_eq!(asked.len(), 2, "stored + live reads");
    for (id, is_stored) in asked {
        let rows = if is_stored { &stored } else { &live };
        c.event(Event::Result {
            id,
            result: Ok(json!({"sessions": rows, "next_cursor": ""})),
        });
    }
}

fn titles(c: &Client) -> Vec<(String, String)> {
    c.sessions
        .iter()
        .map(|s| (s.id.clone(), s.title.clone()))
        .collect()
}

#[test]
fn stored_listing_hides_empty_untitled_session() {
    let (mut c, mut rx) = online();
    refresh(
        &mut c,
        &mut rx,
        json!([
            {"session_id":EMPTY,"source":"gui","message_count":0,"title":"","preview":"","started_at":30.},
            {"session_id":"titled","title":"Trip plan","message_count":4,"started_at":20.},
        ]),
        json!([]),
    );
    assert_eq!(titles(&c), vec![("titled".into(), "Trip plan".into())]);
    assert!(c.sessions.iter().all(|s| !s.title.contains(EMPTY)));
}

#[test]
fn untitled_session_with_messages_reads_each_surfaces_desktop_fallback() {
    let (mut c, mut rx) = online();
    let id = "local-untitled-with-messages";
    refresh(
        &mut c,
        &mut rx,
        json!([{"session_id":id,"message_count":3,"title":"","preview":"","started_at":10.}]),
        json!([]),
    );
    // Sidebar row: persisted rows read sessionTitle
    // (simplified-session-list.tsx:704-706) -> 'Untitled session'. The
    // command palette labels sessions with the same `Session.title`
    // (command_palette.rs; Desktop command-palette/index.tsx:493).
    assert_eq!(titles(&c), vec![(id.into(), UNTITLED_SESSION.into())]);
    c.open_session(id);
    assert_eq!(c.chat.stored, id);
    // The placeholder is not adopted as the chat's title.
    assert!(c.chat.title.is_empty());
    let tab = &c.tabs[c.selected];
    // Tab strip: tileTitle -> 'Untitled chat' (session-tile.tsx:762-767).
    assert_eq!(tab.title(), UNTITLED);
    // Ctrl+Tab switcher: sessionTitle -> 'Untitled session' (session-switcher.tsx:77).
    assert_eq!(tab.session_title(), UNTITLED_SESSION);
    assert!(!tab.title().contains("local-") && !tab.session_title().contains("local-"));
    // A pinned row decoded from the REST rail and an agent-group row, too.
    assert_eq!(
        session_title(&json!({"id":id,"title":"  ","preview":""})),
        UNTITLED_SESSION
    );
    // Desktop falls back title -> preview.
    assert_eq!(
        session_title(&json!({"id":id,"title":"","preview":"first line\nsecond"})),
        "first line"
    );
}

#[test]
fn chat_created_here_keeps_its_row_until_first_reply_lands() {
    let (mut c, mut rx) = online();
    let fresh = "local-fresh-from-this-window";
    // The window just created this chat and its first turn is in flight.
    c.chat.id = fresh.into();
    c.chat.stored = fresh.into();
    c.chat.busy = true;
    let empty =
        json!([{"session_id":fresh,"message_count":0,"title":"","preview":"","started_at":50.}]);
    refresh(&mut c, &mut rx, empty.clone(), json!([]));
    assert_eq!(titles(&c), vec![(fresh.into(), UNTITLED.into())]);
    // An unsent chat held open here is a provisional row: 'Untitled chat'
    // (provisional-chats.ts:140-162). The placeholder never overwrites the
    // tab's own name.
    assert!(c.chat.title.is_empty());
    // A different window's empty chat with the same shape stays hidden.
    refresh(
        &mut c,
        &mut rx,
        json!([
            {"session_id":fresh,"message_count":0,"title":"","preview":"","started_at":50.},
            {"session_id":EMPTY,"message_count":0,"title":"","preview":"","started_at":60.},
        ]),
        json!([]),
    );
    assert_eq!(titles(&c), vec![(fresh.into(), UNTITLED.into())]);
    // The first reply lands; the tab closes before the store counts it.
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type":"message.complete","session_id":fresh,"payload":{"text":"Here is the plan."}}),
    });
    assert!(
        c.recently_settled.contains_key(fresh),
        "message.complete marks the turn settled"
    );
    c.chat.busy = false;
    c.chat.id.clear();
    c.chat.stored.clear();
    refresh(&mut c, &mut rx, empty, json!([]));
    assert_eq!(
        titles(&c),
        vec![(fresh.into(), UNTITLED_SESSION.into())],
        "a just-settled turn keeps its row (session-states.ts:614-638); no open tile, \
         so it is no longer provisional and reads sessionTitle"
    );
    // Once persisted it is listed on its own merits, under its title.
    refresh(
        &mut c,
        &mut rx,
        json!([{"session_id":fresh,"message_count":2,"title":"","preview":"Plan the trip","started_at":50.}]),
        json!([]),
    );
    assert_eq!(titles(&c), vec![(fresh.into(), "Plan the trip".into())]);
}

#[test]
fn live_and_running_empty_rows_follow_desktop_keep_rules() {
    let (mut c, mut rx) = online();
    refresh(
        &mut c,
        &mut rx,
        json!([]),
        json!([
            {"session_id":"working","message_count":0,"running":true,"title":"","started_at":5.},
            {"session_id":"idle-empty","message_count":0,"title":"","started_at":6.},
            {"session_id":"no-count","title":"Legacy row","started_at":4.},
        ]),
    );
    let ids: Vec<_> = c.sessions.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["working", "no-count"]);
}

#[test]
fn search_matches_untitled_chat_by_id_like_desktop() {
    // Desktop's sessionMatchesSearch checks session.id (lib/session-search.ts:14-22).
    let (mut c, mut rx) = online();
    c.search = "untitled-needle".into();
    refresh(
        &mut c,
        &mut rx,
        json!([]),
        json!([{"session_id":"local-untitled-needle-1","message_count":2,"title":"","preview":"","started_at":1.}]),
    );
    assert_eq!(
        titles(&c),
        vec![("local-untitled-needle-1".into(), UNTITLED_SESSION.into())]
    );
}

// sidebar-042: only the sidebar's `in-place` intent spends the active pane
// (Desktop app/open-session.ts:6-15). Every other door (⌘K, notifications,
// rewind, mail, /resume) keeps the base open rules below.
const OPENED: &str = "20260412_101500_a1b2c3";

#[test]
fn non_sidebar_open_keeps_blank_tab_with_model_pick_and_opens_new_tab() {
    let (mut c, _rx) = online();
    c.chat.model.model = "anthropic/claude-sonnet-4.5".into();
    assert_eq!(c.tabs.len(), 1);
    c.open_session(OPENED);
    assert_eq!(c.tabs.len(), 2, "a blank tab with a model pick is kept");
    assert_eq!(c.chat.stored, OPENED);
    assert_eq!(
        c.chat.model.model, "",
        "opened chat must not inherit the stale model pick"
    );
}

#[test]
fn non_sidebar_open_replaces_erased_editor_with_fresh_view() {
    let (mut c, _rx) = online();
    let before = c.view_id;
    c.draft = "half a thought".into();
    c.draft.clear();
    c.open_session(OPENED);
    assert_eq!(c.tabs.len(), 1);
    assert_eq!(c.chat.stored, OPENED);
    assert_ne!(
        c.view_id, before,
        "never share an undo stack or transcript cache with the erased editor"
    );
}

#[test]
fn sidebar_in_place_open_spends_blank_tab_with_fresh_view() {
    let (mut c, _rx) = online();
    let before = c.view_id;
    c.chat.model.model = "anthropic/claude-sonnet-4.5".into();
    c.open_session_in_place(OPENED);
    assert_eq!(c.tabs.len(), 1, "sidebar click navigates in place");
    assert_eq!(c.chat.stored, OPENED);
    assert_ne!(c.view_id, before);
    assert_eq!(c.chat.model.model, "");
}
