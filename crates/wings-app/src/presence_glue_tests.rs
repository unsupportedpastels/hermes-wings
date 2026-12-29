//! Deterministic unit and GPUI tests for `presence_glue` (`client.activity` `Page` basis).

use std::time::{Duration, Instant};

use gpui::{BorrowAppContext, VisualTestContext};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{ADMITTED_NOTHING, Command, Connection, Event};
use wings_protocol::core::{CLIENT_ACTIVITY_METHOD, Client, Phase, Tab};
use wings_shell::model::NavDestination;

use super::{
    PRESENCE_ACTIVE_SECONDS, PresenceState, on_sync, on_window_state, parse_rpc_error_code,
    sync_workspace_at, tick,
};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

// Unit cases inject a fresh page input or none. The window cases exercise the clock.
fn dispatch_client_presence(
    client: &mut Client,
    state: &mut PresenceState,
    generation: u64,
    visible: bool,
    active: bool,
    now: Instant,
) -> Option<super::DispatchedReport> {
    let evidence = super::Evidence::sample(None, active.then_some(now), now, active);
    super::dispatch_client_presence(client, state, generation, visible, evidence, now)
}

type Rpc = (u64, String, Value);
type Rx = UnboundedReceiver<Command>;

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn conn(profile: &str) -> Connection {
    Connection {
        url: "https://gw.example.invalid".into(),
        token: ["test", "tok", "pres"].join("-"),
        oauth: false,
        profile: profile.into(),
    }
}

fn online_client(profile: &str) -> (Client, Rx) {
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(conn(profile));
    client.event(Event::Connecting("dial".into()));
    client.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (client, rx)
}

fn set_caps(client: &mut Client, activity: bool, connection: bool) {
    client.event(Event::Notification {
        method: "native.capabilities".into(),
        params: json!({
            "client_activity": activity,
            "client_activity_connection": connection,
        }),
    });
}

fn drain_activity(rx: &mut Rx) -> Vec<Rpc> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && method == CLIENT_ACTIVITY_METHOD
        {
            out.push((id, method, params));
        }
    }
    out
}

fn reply(client: &mut Client, id: u64, result: Result<Value, String>) {
    client.event(Event::Result { id, result });
}

fn set_session(client: &mut Client, session_id: &str) {
    client.tabs[client.selected].chat.id = session_id.to_owned();
    client.tabs[client.selected].chat.stored = session_id.to_owned();
}

#[test]
fn skips_send_when_offline_or_unsupported_and_sends_page_basis_when_supported() {
    install_test_guards();
    let t0 = Instant::now();
    let mut state = PresenceState::default();

    // Offline client never emits.
    let (tx, mut off_rx) = unbounded_channel();
    let mut offline = Client::new(tx);
    assert!(dispatch_client_presence(&mut offline, &mut state, 1, true, true, t0).is_none());
    assert!(drain_activity(&mut off_rx).is_empty());

    // Online without `client_activity` capability never emits.
    let (mut client, mut rx) = online_client("default");
    set_session(&mut client, "sess-1");
    assert!(!client.supports_client_activity());
    assert!(dispatch_client_presence(&mut client, &mut state, 1, true, true, t0).is_none());
    assert!(drain_activity(&mut rx).is_empty());

    // Advertising `client_activity: true` emits a `Page`-basis payload with no `profile` or `connection_id`.
    set_caps(&mut client, true, false);
    assert!(client.supports_client_activity());
    assert!(!client.supports_client_activity_connection());
    let report = dispatch_client_presence(&mut client, &mut state, 1, true, true, t0)
        .expect("expected initial Page-basis report");
    let sent = drain_activity(&mut rx);
    assert_eq!(sent.len(), 1);
    let (rpc_id, method, params) = &sent[0];
    assert_eq!(method, CLIENT_ACTIVITY_METHOD);
    assert_eq!(
        *params,
        json!({
            "sessions": ["sess-1"],
            "idle_seconds": 0.0,
            "basis": "page",
            "can_alert": true,
        })
    );
    assert!(params.get("connection_id").is_none());
    assert!(params.get("profile").is_none());
    assert!(params.get("away").is_none());

    reply(&mut client, *rpc_id, Ok(json!({})));
    let res = report.rx.try_recv().expect("rpc result delivered");
    assert_eq!(state.record_settlement(report.token, res, t0), None);
    assert!(state.has_active_claim_for_test());
}

#[test]
fn gates_connection_level_claim_on_client_activity_connection_and_never_emits_connection_id() {
    install_test_guards();
    let t0 = Instant::now();
    let (mut client, mut rx) = online_client("default");
    let mut state = PresenceState::default();

    // Session-only backend with no active session (draft) omits connection-level claim.
    set_caps(&mut client, true, false);
    assert!(dispatch_client_presence(&mut client, &mut state, 1, true, true, t0).is_none());
    assert!(drain_activity(&mut rx).is_empty());

    // Claim `sess-1`, then move to a draft tab: withdraws instead of issuing connection-level claim.
    set_session(&mut client, "sess-1");
    let r1 = dispatch_client_presence(&mut client, &mut state, 1, true, true, t0).unwrap();
    let _ = drain_activity(&mut rx);
    assert_eq!(state.record_settlement(r1.token, Ok(json!({})), t0), None);

    set_session(&mut client, "");
    let r2 = dispatch_client_presence(&mut client, &mut state, 1, true, true, t0 + ms(10))
        .expect("withdrawal expected on session-only backend when leaving session");
    let sent = drain_activity(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].2,
        json!({
            "sessions": [],
            "idle_seconds": PRESENCE_ACTIVE_SECONDS,
            "basis": "page",
            "can_alert": false,
        })
    );
    assert!(sent[0].2.get("connection_id").is_none());
    assert_eq!(
        state.record_settlement(r2.token, Ok(json!({})), t0 + ms(10)),
        None
    );
    assert!(!state.has_active_claim_for_test());

    // Once `client_activity_connection` is advertised, empty-session active claim is emitted
    // (still without a `connection_id` key, matching `ClientActivityParams`).
    set_caps(&mut client, true, true);
    let r3 = dispatch_client_presence(&mut client, &mut state, 1, false, true, t0 + ms(20))
        .expect("connection-level claim expected when advertised");
    let sent = drain_activity(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].2,
        json!({
            "sessions": [],
            "idle_seconds": 0.0,
            "basis": "page",
            "can_alert": true,
        })
    );
    assert!(sent[0].2.get("connection_id").is_none());
    assert_eq!(
        state.record_settlement(r3.token, Ok(json!({})), t0 + ms(20)),
        None
    );
    assert!(state.has_active_claim_for_test());

    // Dropping only `client_activity_connection` clears the connection-level claim cleanly.
    set_caps(&mut client, true, false);
    assert!(
        dispatch_client_presence(&mut client, &mut state, 1, false, true, t0 + ms(30)).is_none()
    );
    assert!(!state.has_active_claim_for_test());
    assert!(drain_activity(&mut rx).is_empty());
}

#[test]
fn dedupes_identical_payloads_and_updates_on_focus_visibility_and_session_changes() {
    install_test_guards();
    let t0 = Instant::now();
    let (mut client, mut rx) = online_client("default");
    set_caps(&mut client, true, true);
    set_session(&mut client, "sess-1");
    let mut state = PresenceState::default();

    // Unfocused or hidden before any active claim sends nothing.
    assert!(dispatch_client_presence(&mut client, &mut state, 1, true, false, t0).is_none());
    assert!(dispatch_client_presence(&mut client, &mut state, 1, false, false, t0).is_none());
    assert!(drain_activity(&mut rx).is_empty());

    // Focused claim sends once; identical consecutive in-flight & settled calls dedupe.
    let r1 = dispatch_client_presence(&mut client, &mut state, 1, true, true, t0).unwrap();
    assert!(dispatch_client_presence(&mut client, &mut state, 1, true, true, t0 + ms(5)).is_none());
    assert_eq!(
        state.record_settlement(r1.token, Ok(json!({})), t0 + ms(10)),
        None
    );
    assert!(
        dispatch_client_presence(&mut client, &mut state, 1, true, true, t0 + ms(5_000)).is_none()
    );
    assert_eq!(drain_activity(&mut rx).len(), 1);

    // Session switch emits the updated session id.
    set_session(&mut client, "sess-2");
    let r2 = dispatch_client_presence(&mut client, &mut state, 1, true, true, t0 + ms(5_010))
        .expect("session switch should emit");
    let sent = drain_activity(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].2["sessions"], json!(["sess-2"]));
    assert_eq!(sent[0].2["can_alert"], json!(true));
    assert_eq!(
        state.record_settlement(r2.token, Ok(json!({})), t0 + ms(5_020)),
        None
    );

    // Tab switch to another online tab with `sess-3` emits; retry tab reports connection claim.
    let mut tab2 = Tab::new(2);
    tab2.chat.id = "sess-3".into();
    client.tabs.push(tab2);
    client.select(1);
    let r3 = dispatch_client_presence(&mut client, &mut state, 1, true, true, t0 + ms(5_030))
        .expect("tab switch should emit");
    assert_eq!(drain_activity(&mut rx)[0].2["sessions"], json!(["sess-3"]));
    assert_eq!(
        state.record_settlement(r3.token, Ok(json!({})), t0 + ms(5_040)),
        None
    );

    // Blur withdraws once and dedupes consecutive blurs.
    let r4 = dispatch_client_presence(&mut client, &mut state, 1, true, false, t0 + ms(6_000))
        .expect("blur should withdraw active claim");
    assert!(
        dispatch_client_presence(&mut client, &mut state, 1, true, false, t0 + ms(6_100)).is_none()
    );
    let sent = drain_activity(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].2["sessions"], json!([]));
    assert_eq!(sent[0].2["can_alert"], json!(false));
    assert_eq!(
        state.record_settlement(r4.token, Ok(json!({})), t0 + ms(6_200)),
        None
    );
    assert!(
        dispatch_client_presence(&mut client, &mut state, 1, true, false, t0 + ms(7_000)).is_none()
    );

    // Refocus re-emits `sess-3`; hiding withdraws again.
    let r5 = dispatch_client_presence(&mut client, &mut state, 1, true, true, t0 + ms(8_000))
        .expect("refocus should emit");
    assert_eq!(drain_activity(&mut rx)[0].2["sessions"], json!(["sess-3"]));
    assert_eq!(
        state.record_settlement(r5.token, Ok(json!({})), t0 + ms(8_010)),
        None
    );

    let r6 = dispatch_client_presence(&mut client, &mut state, 1, false, false, t0 + ms(9_000))
        .expect("hide should withdraw");
    let sent = drain_activity(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].2["can_alert"], json!(false));
    let _ = r6;
}

#[test]
fn respects_presence_tracker_backoff_2s_4s_8s_cap_and_permanent_codes() {
    install_test_guards();
    let t0 = Instant::now();
    let (mut client, mut rx) = online_client("default");
    set_caps(&mut client, true, true);
    set_session(&mut client, "sess-1");
    let mut state = PresenceState::default();

    // Initial send + 3 transient failures follow 2s / 4s / 8s schedule, then cap.
    let r0 = dispatch_client_presence(&mut client, &mut state, 1, true, true, t0).unwrap();
    assert_eq!(
        state.record_settlement(r0.token, Err("4503: busy".into()), t0),
        Some(2_000)
    );
    assert_eq!(state.tracker().retry_attempts(), 1);
    assert!(!state.has_active_claim_for_test());
    assert!(
        dispatch_client_presence(&mut client, &mut state, 1, true, true, t0 + ms(1_999)).is_none()
    );

    let r1 =
        dispatch_client_presence(&mut client, &mut state, 1, true, true, t0 + ms(2_000)).unwrap();
    assert_eq!(
        state.record_settlement(r1.token, Err("Gateway RPC failed".into()), t0 + ms(2_000)),
        Some(4_000)
    );
    assert_eq!(state.tracker().retry_attempts(), 2);
    assert!(
        dispatch_client_presence(&mut client, &mut state, 1, true, true, t0 + ms(5_999)).is_none()
    );

    let r2 =
        dispatch_client_presence(&mut client, &mut state, 1, true, true, t0 + ms(6_000)).unwrap();
    assert_eq!(
        state.record_settlement(
            r2.token,
            Err("Gateway request timed out; outcome unknown".into()),
            t0 + ms(6_000)
        ),
        Some(8_000)
    );
    assert_eq!(state.tracker().retry_attempts(), 3);
    assert!(
        dispatch_client_presence(&mut client, &mut state, 1, true, true, t0 + ms(13_999)).is_none()
    );

    let r3 =
        dispatch_client_presence(&mut client, &mut state, 1, true, true, t0 + ms(14_000)).unwrap();
    assert_eq!(
        state.record_settlement(r3.token, Err("4503: still busy".into()), t0 + ms(14_000)),
        None
    );
    assert_eq!(state.tracker().next_retry_at_ms(), None);
    assert!(
        dispatch_client_presence(&mut client, &mut state, 1, true, true, t0 + ms(120_000))
            .is_none()
    );
    assert_eq!(drain_activity(&mut rx).len(), 4);

    // Transient withdrawal failure retains `has_active_claim` so retry resends withdrawal.
    state.reset();
    let a1 = dispatch_client_presence(&mut client, &mut state, 1, true, true, t0).unwrap();
    assert_eq!(state.record_settlement(a1.token, Ok(json!({})), t0), None);
    let w1 =
        dispatch_client_presence(&mut client, &mut state, 1, true, false, t0 + ms(10)).unwrap();
    assert_eq!(
        state.record_settlement(w1.token, Err("temporary".into()), t0 + ms(10)),
        Some(2_000)
    );
    assert!(state.has_active_claim_for_test());
    assert!(
        dispatch_client_presence(&mut client, &mut state, 1, true, false, t0 + ms(2_009)).is_none()
    );
    let w2 = dispatch_client_presence(&mut client, &mut state, 1, true, false, t0 + ms(2_010))
        .expect("withdrawal retry due at 2s");
    assert_eq!(
        state.record_settlement(w2.token, Ok(json!({})), t0 + ms(2_010)),
        None
    );
    assert!(!state.has_active_claim_for_test());
    let _ = drain_activity(&mut rx);

    // Stripped permanent JSON-RPC errors skip retries cleanly.
    assert_eq!(parse_rpc_error_code("Method not found"), Some(-32_601));
    assert_eq!(
        parse_rpc_error_code("Method not found: client.activity"),
        Some(-32_601)
    );
    assert_eq!(parse_rpc_error_code("-32601: unsupported"), Some(-32_601));
    assert_eq!(parse_rpc_error_code("4000: unknown key"), Some(4_000));
    assert_eq!(
        parse_rpc_error_code(&format!(
            "invalid params for client.activity: foo: extra{ADMITTED_NOTHING}"
        )),
        Some(4_000)
    );
    assert_eq!(parse_rpc_error_code("4001: bad"), Some(4_001));
    assert_eq!(parse_rpc_error_code("invalid_params"), Some(4_001));
    assert_eq!(parse_rpc_error_code("40001: other"), None);
    assert_eq!(parse_rpc_error_code("40010: other"), None);
    assert_eq!(parse_rpc_error_code("4503: busy"), None);
    assert_eq!(
        parse_rpc_error_code("Gateway request timed out; outcome unknown (gateway)"),
        None
    );

    // `-32601` (via stripped message) disables the connection across sessions until reset.
    state.reset();
    let m1 = dispatch_client_presence(&mut client, &mut state, 1, true, true, t0).unwrap();
    assert_eq!(
        state.record_settlement(m1.token, Err("Method not found".into()), t0),
        None
    );
    assert_eq!(state.tracker().retry_attempts(), 0);
    set_session(&mut client, "sess-2");
    assert!(
        dispatch_client_presence(&mut client, &mut state, 1, true, true, t0 + ms(60_000)).is_none()
    );

    // `4000`/`4001` blocks only the rejected payload without retrying.
    for msg in ["4000: unknown key", "invalid_params"] {
        state.reset();
        set_session(&mut client, "sess-1");
        let b1 = dispatch_client_presence(&mut client, &mut state, 1, true, true, t0).unwrap();
        assert_eq!(state.record_settlement(b1.token, Err(msg.into()), t0), None);
        assert_eq!(state.tracker().retry_attempts(), 0);
        assert!(
            dispatch_client_presence(&mut client, &mut state, 1, true, true, t0 + ms(60_000))
                .is_none()
        );
        set_session(&mut client, "sess-2");
        assert!(
            dispatch_client_presence(&mut client, &mut state, 1, true, true, t0 + ms(60_000))
                .is_some()
        );
    }
}

#[test]
fn resets_on_disconnect_generation_change_capability_drop_and_isolates_owners() {
    install_test_guards();
    let t0 = Instant::now();
    let (mut client_a, mut rx_a) = online_client("default");
    let (mut client_b, mut rx_b) = online_client("default");
    set_caps(&mut client_a, true, true);
    set_caps(&mut client_b, true, true);
    set_session(&mut client_a, "sess-a");
    set_session(&mut client_b, "sess-b");

    let mut state_a = PresenceState::default();
    let mut state_b = PresenceState::default();
    let ra = dispatch_client_presence(&mut client_a, &mut state_a, 1, true, true, t0).unwrap();
    let rb = dispatch_client_presence(&mut client_b, &mut state_b, 1, true, true, t0).unwrap();
    assert_eq!(state_a.record_settlement(ra.token, Ok(json!({})), t0), None);
    assert_eq!(state_b.record_settlement(rb.token, Ok(json!({})), t0), None);
    assert_eq!(drain_activity(&mut rx_a).len(), 1);
    assert_eq!(drain_activity(&mut rx_b).len(), 1);

    // Resetting workspace A leaves workspace B deduplicated.
    let gen_before = state_a.generation();
    state_a.reset();
    assert_ne!(state_a.generation(), gen_before);
    assert!(!state_a.has_active_claim_for_test());
    assert!(state_b.has_active_claim_for_test());
    assert!(
        dispatch_client_presence(&mut client_b, &mut state_b, 1, true, true, t0 + ms(5)).is_none()
    );
    assert!(
        dispatch_client_presence(&mut client_a, &mut state_a, 1, true, true, t0 + ms(5)).is_some()
    );
    let _ = drain_activity(&mut rx_a);

    // Disconnect resets state and allows immediate re-send after reconnect + capabilities.
    client_a.event(Event::Disconnected(
        "Gateway closed the connection (code 1011)".into(),
    ));
    assert!(
        dispatch_client_presence(&mut client_a, &mut state_a, 1, true, true, t0 + ms(10)).is_none()
    );
    assert!(!state_a.has_active_claim_for_test());

    client_a.reconnect();
    while rx_a.try_recv().is_ok() {}
    client_a.event(Event::Connecting(String::new()));
    client_a.event(Event::Connected);
    set_session(&mut client_a, "sess-a");
    assert!(
        dispatch_client_presence(&mut client_a, &mut state_a, 1, true, true, t0 + ms(20)).is_none()
    );
    set_caps(&mut client_a, true, true);
    let ra2 = dispatch_client_presence(&mut client_a, &mut state_a, 1, true, true, t0 + ms(30))
        .expect("reconnected client should resend");
    assert_eq!(drain_activity(&mut rx_a).len(), 1);

    // Connection generation bump resets tracker and bumps presence generation.
    let gen_mid = ra2.generation;
    let ra3 = dispatch_client_presence(&mut client_a, &mut state_a, 2, true, true, t0 + ms(40))
        .expect("new connection generation should reset and resend");
    assert_ne!(ra3.generation, gen_mid);
    assert_eq!(drain_activity(&mut rx_a).len(), 1);

    // Capability drop resets tracker and ignores late pre-drop failure.
    set_caps(&mut client_a, false, false);
    assert!(
        dispatch_client_presence(&mut client_a, &mut state_a, 2, true, true, t0 + ms(50)).is_none()
    );
    assert_eq!(
        state_a.record_settlement(ra3.token, Err("Method not found".into()), t0 + ms(55)),
        None
    );
    set_caps(&mut client_a, true, true);
    assert!(
        dispatch_client_presence(&mut client_a, &mut state_a, 2, true, true, t0 + ms(60)).is_some()
    );
    let _ = drain_activity(&mut rx_a);

    // `for_offline` preserves monotonic generation bump.
    let offline_state = state_a.for_offline();
    assert_ne!(offline_state.generation(), state_a.generation());
    assert!(!offline_state.has_active_claim_for_test());
}

#[gpui::test]
fn workspace_hooks_respect_isolation_fixture_and_disconnect_lifecycle(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let t0 = Instant::now();
    let (mut client, mut rx) = online_client("default");
    set_caps(&mut client, true, false);
    set_session(&mut client, "sess-1");
    cx.update(|cx| cx.set_global(Pcg(client)));

    let win = cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.live.last_phase = Some(Phase::Online);
        ws
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);

    // Under `install_test_guards()`, public runtime hooks stay silent.
    win.update(&mut vcx, |ws, w, cx| {
        on_sync(ws, w, cx);
        tick(ws, w, cx);
        on_window_state(ws, w, cx);
        assert!(drain_activity(&mut rx).is_empty());

        // Fixture mode and `state_preset` also suppress sends inside `sync_workspace_at`.
        ws.connection_mode = ConnectionMode::Fixture;
        assert!(!sync_workspace_at(ws, true, true, t0, w, cx));
        ws.connection_mode = ConnectionMode::Connected;
        ws.options.state_preset = Some("01-empty".into());
        assert!(!sync_workspace_at(ws, true, true, t0, w, cx));
        ws.options.state_preset = None;
        assert!(drain_activity(&mut rx).is_empty());

        ws.live.presence.last_input = Some(t0);
        // Connected live workspace sends `Page`-basis report; duplicate is suppressed.
        assert!(sync_workspace_at(ws, true, true, t0, w, cx));
        assert!(!sync_workspace_at(ws, true, true, t0 + ms(10), w, cx));
    })
    .expect("workspace sync");

    let sent = drain_activity(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].2["sessions"], json!(["sess-1"]));
    assert_eq!(sent[0].2["basis"], json!("page"));
    let rpc_id = sent[0].0;

    // Settle RPC via `Client::event` and confirm active claim recorded asynchronously.
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| reply(&mut g.0, rpc_id, Ok(json!({}))));
    });
    vcx.run_until_parked();

    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.live.presence.has_active_claim_for_test());

        // Switching to a secondary non-native route withdraws on session-only backend.
        ws.shell.active_nav = NavDestination::Settings;
        assert!(sync_workspace_at(ws, true, true, t0 + ms(20), w, cx));
        let sent = drain_activity(&mut rx);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].2["sessions"], json!([]));
        assert_eq!(sent[0].2["can_alert"], json!(false));

        // Collapsed drop resets presence state immediately.
        ws.shell.active_nav = NavDestination::Chats;
        let gen_before = ws.live.presence.generation();
        ws.record_collapsed_drop(Phase::Lost, true);
        assert_ne!(ws.live.presence.generation(), gen_before);
        assert!(!ws.live.presence.has_active_claim_for_test());

        // `reset_for_offline` and `disconnect` also clear and bump generation.
        ws.connection_mode = ConnectionMode::Connected;
        ws.live.last_phase = Some(Phase::Online);
        assert!(sync_workspace_at(ws, true, true, t0 + ms(30), w, cx));
        let _ = drain_activity(&mut rx);
        ws.live.presence.last_input = Some(t0);
        let gen_before_off = ws.live.presence.generation();
        ws.disconnect(cx);
        assert_ne!(ws.live.presence.generation(), gen_before_off);
        assert!(!ws.live.presence.has_active_claim_for_test());
    })
    .expect("workspace lifecycle");
}

#[gpui::test]
fn focus_without_input_never_claims_a_session(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (sent, heard) = std::sync::mpsc::channel();
    let url = wings_protocol::remote_rpc::stub::serve(Box::new(move |method, params| {
        if method == CLIENT_ACTIVITY_METHOD {
            let _ = sent.send(params.clone());
        }
        json!({})
    }));
    let (tx, events) = wings_protocol::transport::start(|| {});
    let mut client = Client::new(tx);
    client.connect(Connection {
        url,
        ..conn("default")
    });
    loop {
        let event = events.recv_timeout(Duration::from_secs(5)).unwrap();
        let ready =
            matches!(&event, Event::Notification { method, .. } if method == "native.capabilities");
        client.event(event);
        if ready {
            break;
        }
    }
    set_caps(&mut client, true, false);
    set_session(&mut client, "session");
    cx.update(|cx| cx.set_global(Pcg(client)));
    let win = cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.live.last_phase = Some(Phase::Online);
        ws
    });
    win.update(cx, |ws, w, cx| {
        let now = Instant::now();
        if sync_workspace_at(ws, true, true, now, w, cx) {
            panic!(
                "Focus alone sent {}",
                heard.recv_timeout(Duration::from_secs(5)).unwrap()
            );
        }
    })
    .unwrap();
    let mut v = VisualTestContext::from_window(win.into(), cx);
    v.simulate_mouse_move(
        gpui::point(gpui::px(224.), gpui::px(311.)),
        None,
        Default::default(),
    );
    let report = || heard.recv_timeout(Duration::from_secs(5)).unwrap();
    win.update(&mut v, |ws, w, cx| {
        let now = ws
            .live
            .presence
            .last_input
            .expect("the window recorded the pointer move");
        assert!(sync_workspace_at(ws, true, true, now + ms(1250), w, cx));
        assert_eq!(
            report(),
            json!({
                "basis":"page", "idle_seconds":1.25, "can_alert":true, "sessions":["session"]
            })
        );
        assert!(!sync_workspace_at(ws, true, true, now + ms(2000), w, cx));
        // A stale sample alone causes no further report. The server ages the claim.
        assert!(!sync_workspace_at(ws, true, true, now + ms(60_000), w, cx));
        let mut state = PresenceState::default();
        cx.update_global::<Pcg, _>(|g, _| {
            let mut sample = |system, page, at| {
                let when = now + ms(at);
                let evidence = super::Evidence::sample(Some(system), page, when, true);
                super::dispatch_client_presence(&mut g.0, &mut state, 1, true, evidence, when)
                    .is_some()
            };
            assert!(!sample(60., None, 0));
            assert!(sample(12., None, 1000));
            assert_eq!(
                report(),
                json!({
                    "basis":"system", "idle_seconds":12., "can_alert":true, "sessions":["session"]
                })
            );
            assert!(!sample(13., None, 2000));
            assert!(sample(65., Some(now + ms(30_900)), 31_000));
            assert_eq!(report()["idle_seconds"], json!(0.1));
        });
    })
    .unwrap();
}

#[gpui::test]
fn an_embedded_page_never_claims_the_chat_behind_it(cx: &mut gpui::TestAppContext) {
    use crate::workspace_actions::session_actions::session_move_fallback::wire::Wire;
    let mut wire = Wire::open(cx, json!({}));
    wire.cx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            set_caps(&mut g.0, true, true);
            set_session(&mut g.0, "behind");
        });
    });
    wire.win
        .update(&mut wire.cx, |ws, w, cx| {
            ws.navigate_to(NavDestination::Settings, Instant::now(), w, cx);
            assert!(!sync_workspace_at(ws, true, true, Instant::now(), w, cx));
        })
        .unwrap();
    wire.cx.simulate_mouse_move(
        gpui::point(gpui::px(24.), gpui::px(31.)),
        None,
        Default::default(),
    );
    wire.win
        .update(&mut wire.cx, |ws, w, cx| {
            let now = ws.live.presence.last_input.unwrap();
            assert_eq!(ws.shell.active_nav, NavDestination::Settings);
            assert!(sync_workspace_at(ws, true, true, now + ms(700), w, cx));
            assert!(!sync_workspace_at(ws, true, true, now + ms(900), w, cx));
        })
        .unwrap();
    wire.wait(|s| !s.peer.calls(CLIENT_ACTIVITY_METHOD).is_empty());
    assert_eq!(
        wire.peer.calls(CLIENT_ACTIVITY_METHOD),
        [json!({
            "basis":"page", "idle_seconds":0.7, "can_alert":true, "sessions":[]
        })]
    );
}
