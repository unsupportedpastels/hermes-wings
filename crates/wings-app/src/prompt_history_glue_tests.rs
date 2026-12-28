//! Deterministic unit and GPUI tests for `prompt_history_glue`.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Client, Phase};
use wings_protocol::prompt_history::{
    PROMPT_HISTORY_ADD_METHOD, PROMPT_HISTORY_LIST_METHOD, PROMPT_HISTORY_MAX_CONNECTIONS,
    PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION, PROMPT_HISTORY_REFRESH_MS,
    PromptHistoryConnectionState, PromptHistoryStatus,
};

use super::{
    PromptHistoryState, ensure_loaded, ensure_loaded_at, on_phase_change, on_phase_change_at,
    record_submitted, record_submitted_unguarded,
};
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::prompt_suggestion_glue::{
    sync_composer_input_suggestion, take_composer_input_update_count,
};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

type Rpc = (u64, String, Value);
type Rx = UnboundedReceiver<Command>;

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn conn(profile: &str) -> Connection {
    Connection {
        url: "https://gw.example.invalid".into(),
        token: ["test", "tok", "hist"].join("-"),
        oauth: false,
        profile: profile.into(),
    }
}

fn connecting_client(profile: &str) -> (Client, Rx) {
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(conn(profile));
    client.event(Event::Connecting("dial".into()));
    while rx.try_recv().is_ok() {}
    (client, rx)
}

fn online_client(profile: &str) -> (Client, Rx) {
    let (mut client, mut rx) = connecting_client(profile);
    client.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (client, rx)
}

fn drain_history_rpcs(rx: &mut Rx) -> Vec<Rpc> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && matches!(
                method.as_str(),
                PROMPT_HISTORY_LIST_METHOD | PROMPT_HISTORY_ADD_METHOD
            )
        {
            out.push((id, method, params));
        }
    }
    out
}

fn reply(client: &mut Client, id: u64, result: Result<Value, String>) {
    client.event(Event::Result { id, result });
}

fn open_workspace(
    cx: &mut TestAppContext,
    client: Client,
    mode: ConnectionMode,
) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::new_for_options(opts, w, cx);
        ws.connection_mode = mode;
        ws
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx)
}

fn draw_and_read_ghost(
    win: WindowHandle<WingsWorkspace>,
    vcx: &mut VisualTestContext,
) -> Option<String> {
    vcx.update(|w, a| {
        w.refresh();
        w.draw(a).clear(a);
    });
    vcx.run_until_parked();
    win.read_with(vcx, |ws, cx| {
        ws.composer_input
            .read(cx)
            .history_ghost_suffix()
            .map(str::to_owned)
    })
    .expect("read history ghost suffix")
}

#[test]
fn bounds_connections_and_scopes_and_rejects_stale_tokens() {
    install_test_guards();
    let t0 = Instant::now();
    let mut state = PromptHistoryState::default();

    // Fill `PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION` loaded scopes and add one more to evict.
    let first_batch = state.on_phase_at("conn-a", "s-00", Phase::Online, t0);
    assert_eq!(first_batch.lists.len(), 1);
    let first_gen = first_batch.lists[0].generation;
    assert!(state.complete_list_at(
        first_batch.lists[0].token,
        first_gen,
        Ok(vec!["p0".into()]),
        t0
    ));
    for i in 1..PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION {
        let prof = format!("s-{i:02}");
        let batch = state.ensure_loaded_state("conn-a", &prof, t0 + ms(i as u64));
        assert_eq!(batch.lists.len(), 1);
        assert!(state.complete_list_at(
            batch.lists[0].token,
            batch.lists[0].generation,
            Ok(vec![format!("p{i}")]),
            t0 + ms(i as u64),
        ));
    }
    assert_eq!(
        state.tracked_scope_count("conn-a"),
        PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION
    );
    let overflow = state.ensure_loaded_state("conn-a", "s-overflow", t0 + ms(500));
    assert_eq!(overflow.lists.len(), 1);
    assert_eq!(
        state.tracked_scope_count("conn-a"),
        PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION
    );
    assert!(state.entries("conn-a", "s-00").is_empty());
    assert!(state.complete_list_at(
        overflow.lists[0].token,
        overflow.lists[0].generation,
        Ok(vec!["po".into()]),
        t0 + ms(501),
    ));

    // Fill `PROMPT_HISTORY_MAX_CONNECTIONS` and ensure cache map stays bounded.
    for i in 0..(PROMPT_HISTORY_MAX_CONNECTIONS + 4) {
        let cid = format!("c-{i:03}");
        let _ = state.on_phase_at(
            &cid,
            "default",
            Phase::Connecting,
            t0 + ms(1_000 + i as u64),
        );
    }
    assert!(state.tracked_connection_count() <= PROMPT_HISTORY_MAX_CONNECTIONS);
    // Single-connection switch via `on_phase_at` disconnected prior connections cleanly.
    assert_eq!(state.tracked_connection_count(), 1);

    // Independent `ensure_connection_cache` cap check via `PromptHistoryState` direct helper.
    for i in 0..(PROMPT_HISTORY_MAX_CONNECTIONS + 5) {
        let _ = state.ensure_connection_cache(&format!("pool-{i:03}"));
    }
    assert_eq!(
        state.tracked_connection_count(),
        PROMPT_HISTORY_MAX_CONNECTIONS
    );

    // Stale token after reset and generation mismatch are ignored.
    let active = state.on_phase_at("local", "default", Phase::Online, t0 + ms(2_000));
    let stale_tok = active.lists[0].token;
    let stale_gen = active.lists[0].generation;
    state.reset();
    assert_ne!(state.generation(), stale_gen);
    let _ = state.on_phase_at("local", "default", Phase::Online, t0 + ms(2_010));
    assert!(!state.complete_list_at(
        stale_tok,
        stale_gen,
        Ok(vec!["late".into()]),
        t0 + ms(2_020)
    ));
    assert!(!state.complete_list_at(
        stale_tok,
        state.generation(),
        Ok(vec!["late".into()]),
        t0 + ms(2_020),
    ));
    assert!(state.entries("local", "default").is_empty());

    // `for_offline` preserves monotonic slot/generation counters and clears cache.
    let _ = state.record_add("local", "default", "keep-before-offline");
    let before_stamp = state.scope_stamp("local", "default").expect("cached stamp");
    let offline = state.for_offline();
    assert_ne!(offline.generation(), state.generation());
    assert!(offline.entries("local", "default").is_empty());
    let mut reopened = offline;
    let _ = reopened.on_phase_at("local", "default", Phase::Online, t0 + ms(3_000));
    let _ = reopened.record_add("local", "default", "keep-before-offline");
    let after_stamp = reopened
        .scope_stamp("local", "default")
        .expect("reopened stamp");
    assert_ne!(before_stamp.0, after_stamp.0);
}

#[gpui::test]
fn list_populates_cache_updates_ghost_notifies_only_on_change_and_ignores_stale(
    cx: &mut TestAppContext,
) {
    let t0 = Instant::now();
    let (client, mut rx) = online_client("default");
    let (win, mut vcx) = open_workspace(cx, client, ConnectionMode::Connected);
    let notify_count = Rc::new(Cell::new(0usize));
    let nc = notify_count.clone();
    let entity = win.entity(&vcx).expect("workspace entity");
    let _sub = vcx.update(|_, cx| cx.observe(&entity, move |_, _| nc.set(nc.get() + 1)));

    // Under `install_test_guards()`, public hooks and offline/fixture modes send zero RPCs.
    win.update(&mut vcx, |ws, _, cx| {
        on_phase_change(ws, Phase::Connecting, cx);
        on_phase_change(ws, Phase::Online, cx);
        ensure_loaded(ws, cx);
        record_submitted(ws, "should not send", cx);
        assert!(drain_history_rpcs(&mut rx).is_empty());

        ws.connection_mode = ConnectionMode::Fixture;
        assert_eq!(on_phase_change_at(ws, Phase::Online, t0, cx), 0);
        ws.connection_mode = ConnectionMode::Connected;
        ws.options.state_preset = Some("01-empty".into());
        assert_eq!(ensure_loaded_at(ws, t0, cx), 0);
        ws.options.state_preset = None;
        ws.options.headless_smoke = true;
        assert_eq!(record_submitted_unguarded(ws, "nope", cx), 0);
        ws.options.headless_smoke = false;
        assert!(drain_history_rpcs(&mut rx).is_empty());
    })
    .expect("verify isolation guards");

    // Initial online transition sends `prompt.history.list` once; second call is AlreadyPending.
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.live.last_phase = Some(Phase::Online);
        ws.workspace.composer.prompt_suggestion = None;
        ws.composer_input
            .update(cx, |input, cx| input.set_text("deploy rel", cx));
        ws.workspace.composer.text = "deploy rel".into();
        ws.focus_composer(w, cx);
        assert_eq!(on_phase_change_at(ws, Phase::Online, t0, cx), 1);
        assert_eq!(ensure_loaded_at(ws, t0 + ms(5), cx), 0);
        assert_eq!(
            ws.live
                .prompt_history
                .sync()
                .status("local", Some("default")),
            PromptHistoryStatus::Pending
        );
    })
    .expect("start initial list");
    let rpcs = drain_history_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0].1, PROMPT_HISTORY_LIST_METHOD);
    assert_eq!(rpcs[0].2, json!({ "profile": "default" }));
    let list_id_1 = rpcs[0].0;

    // Reply populates cache, notifies once, and drives composer ghost suffix via `prompt_suggestion_glue`.
    vcx.run_until_parked();
    notify_count.set(0);
    let _ = take_composer_input_update_count();
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            reply(
                &mut g.0,
                list_id_1,
                Ok(json!({
                    "entries": ["deploy release candidate", "   ", "deploy release candidate", 42]
                })),
            );
        });
    });
    vcx.run_until_parked();
    assert!(notify_count.get() >= 1);
    assert_eq!(take_composer_input_update_count(), 1);
    assert_eq!(
        draw_and_read_ghost(win, &mut vcx).as_deref(),
        Some("ease candidate")
    );

    // Identical repeated sync skips `composer_input` update.
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(
            ws.live.prompt_history.entries("local", "default"),
            &["deploy release candidate"]
        );
        let _ = take_composer_input_update_count();
        sync_composer_input_suggestion(ws, cx);
        assert_eq!(take_composer_input_update_count(), 0);
    })
    .expect("check noop sync");

    // Refresh after `PROMPT_HISTORY_REFRESH_MS` returning identical entries does NOT notify.
    let t_refresh = t0 + ms(PROMPT_HISTORY_REFRESH_MS + 5_000);
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(ensure_loaded_at(ws, t_refresh, cx), 1);
    })
    .expect("refresh after ttl");
    let refresh_rpcs = drain_history_rpcs(&mut rx);
    assert_eq!(refresh_rpcs.len(), 1);
    vcx.run_until_parked();
    notify_count.set(0);
    let _ = take_composer_input_update_count();
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            reply(
                &mut g.0,
                refresh_rpcs[0].0,
                Ok(json!({ "entries": ["deploy release candidate"] })),
            );
        });
    });
    vcx.run_until_parked();
    assert_eq!(notify_count.get(), 0);
    assert_eq!(take_composer_input_update_count(), 0);

    // Switching profile triggers a fresh fetch; original profile's cache does not bleed over.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.active_profile = "work".into();
        assert_eq!(ensure_loaded_at(ws, t_refresh + ms(10), cx), 1);
        sync_composer_input_suggestion(ws, cx);
    })
    .expect("switch profile");
    assert_eq!(draw_and_read_ghost(win, &mut vcx), None);
    let work_rpcs = drain_history_rpcs(&mut rx);
    assert_eq!(work_rpcs.len(), 1);
    assert_eq!(work_rpcs[0].2, json!({ "profile": "work" }));
    let stale_work_rpc = work_rpcs[0].0;

    // Collapsed drop clears cache & bumps generation; late reply for `work` is ignored.
    win.update(&mut vcx, |ws, _, cx| {
        ws.record_collapsed_drop(Phase::Lost, true);
        assert!(
            ws.live
                .prompt_history
                .entries("local", "default")
                .is_empty()
        );
        assert_eq!(
            ws.live.prompt_history.connection_state("local"),
            PromptHistoryConnectionState::Disconnected
        );
        ws.connection_mode = ConnectionMode::Connected;
        ws.live.last_phase = Some(Phase::Online);
        assert_eq!(
            on_phase_change_at(ws, Phase::Online, t_refresh + ms(20), cx),
            1
        );
    })
    .expect("collapsed reconnect");
    let _ = drain_history_rpcs(&mut rx);
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            reply(
                &mut g.0,
                stale_work_rpc,
                Ok(json!({ "entries": ["stale entry"] })),
            );
        });
    });
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, _| {
        assert!(ws.live.prompt_history.entries("local", "work").is_empty());
    })
    .expect("verify stale ignored");

    // Disconnect clears scope even via the public `on_phase_change` hook under test isolation.
    win.update(&mut vcx, |ws, _, cx| {
        on_phase_change(ws, Phase::Lost, cx);
        assert_eq!(
            ws.live.prompt_history.connection_state("local"),
            PromptHistoryConnectionState::Disconnected
        );
    })
    .expect("disconnect clears");
}

#[gpui::test]
fn record_submitted_queues_while_connecting_flushes_on_connect_dedupes_and_skips_blank(
    cx: &mut TestAppContext,
) {
    let t0 = Instant::now();
    let (client, mut rx) = connecting_client("default");
    let (win, mut vcx) = open_workspace(cx, client, ConnectionMode::Connecting);

    // While connecting: queue list + deduped adds, ignore whitespace-only, send zero RPCs.
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(on_phase_change_at(ws, Phase::Connecting, t0, cx), 0);
        assert_eq!(record_submitted_unguarded(ws, "   \n\t  ", cx), 0);
        assert_eq!(record_submitted_unguarded(ws, "  first prompt ", cx), 0);
        assert_eq!(record_submitted_unguarded(ws, "second prompt", cx), 0);
        assert_eq!(record_submitted_unguarded(ws, "first prompt", cx), 0);
        assert!(drain_history_rpcs(&mut rx).is_empty());
        assert_eq!(
            ws.live.prompt_history.entries("local", "default"),
            &["first prompt", "second prompt"]
        );
        // Repeated `Connecting` preserves queued entries.
        assert_eq!(
            on_phase_change_at(ws, Phase::Connecting, t0 + ms(10), cx),
            0
        );
        assert_eq!(
            ws.live.prompt_history.entries("local", "default"),
            &["first prompt", "second prompt"]
        );
    })
    .expect("queue while connecting");

    // Transitioning to Online flushes the queued list and deduplicated adds (oldest-to-newest).
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Connected));
    });
    while rx.try_recv().is_ok() {}
    win.update(&mut vcx, |ws, _, cx| {
        ws.connection_mode = ConnectionMode::Connected;
        assert_eq!(on_phase_change_at(ws, Phase::Online, t0 + ms(20), cx), 3);
    })
    .expect("flush on connect");
    let rpcs = drain_history_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 3);
    assert_eq!(rpcs[0].1, PROMPT_HISTORY_LIST_METHOD);
    assert_eq!(rpcs[1].1, PROMPT_HISTORY_ADD_METHOD);
    assert_eq!(
        rpcs[1].2,
        json!({ "profile": "default", "text": "second prompt" })
    );
    assert_eq!(rpcs[2].1, PROMPT_HISTORY_ADD_METHOD);
    assert_eq!(
        rpcs[2].2,
        json!({ "profile": "default", "text": "first prompt" })
    );

    // Initial list snapshot lands while preserving flushed prompts ahead of older ones.
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            reply(
                &mut g.0,
                rpcs[0].0,
                Ok(json!({ "entries": ["older prompt", "second prompt"] })),
            );
        });
    });
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(
            ws.live.prompt_history.entries("local", "default"),
            &["first prompt", "second prompt", "older prompt"]
        );
        // Connected submit updates local cache immediately and emits `prompt.history.add`.
        assert_eq!(record_submitted_unguarded(ws, "   ", cx), 0);
        assert_eq!(record_submitted_unguarded(ws, "third prompt", cx), 1);
        assert_eq!(
            ws.live.prompt_history.entries("local", "default"),
            &[
                "third prompt",
                "first prompt",
                "second prompt",
                "older prompt"
            ]
        );
    })
    .expect("connected submit");
    let add_rpcs = drain_history_rpcs(&mut rx);
    assert_eq!(add_rpcs.len(), 1);
    assert_eq!(add_rpcs[0].1, PROMPT_HISTORY_ADD_METHOD);
    assert_eq!(
        add_rpcs[0].2,
        json!({ "profile": "default", "text": "third prompt" })
    );

    // Gateway rejection (`remembered: false`) evicts the optimistic entry from local cache.
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            reply(&mut g.0, add_rpcs[0].0, Ok(json!({ "remembered": false })));
        });
    });
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(
            ws.live.prompt_history.entries("local", "default"),
            &["first prompt", "second prompt", "older prompt"]
        );
        // `disconnect` clears local cache via `reset_for_offline`.
        let gen_before = ws.live.prompt_history.generation();
        ws.disconnect(cx);
        assert_ne!(ws.live.prompt_history.generation(), gen_before);
        assert!(
            ws.live
                .prompt_history
                .entries("local", "default")
                .is_empty()
        );
    })
    .expect("reject and disconnect");
}
