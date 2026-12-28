//! When the status bar panel starts its allowance clock.

use super::*;

#[gpui::test]
fn status_bar_refresh_seeds_allowance_clock_only_while_panel_open(cx: &mut gpui::TestAppContext) {
    use crate::live_project::live_project_glue::apply_live_status_bar;
    install_test_guards();
    let (h, mut wire_rx, events_tx, _wake) = synthetic_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let window = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let res = window.update(cx, |ws, window, cx| {
        let conn = Connection {
            url: "http://127.0.0.1:18650".into(),
            token: "synthetic-local-token".into(),
            ..Default::default()
        };
        ws.connect_connection(conn, window, cx);
        assert!(events_tx.send(Event::Connecting("dialing".into())).is_ok());
        assert!(events_tx.send(Event::Connected).is_ok());
        ws.receive_live_events(window, cx);
        let _ = drain_commands(&mut wire_rx);
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.tabs[0].chat.id = "s-ra".into();
            g.0.load_models_refresh(true);
        });
        let Some(mid) = drain_commands(&mut wire_rx).into_iter().find_map(|c| match c {
            Command::Rpc { id, method, .. } if method == "model.options" => Some(id),
            _ => None,
        }) else {
            panic!("missing model.options RPC");
        };
        let payload = json!({"provider":"nous","providers":[{"slug":"nous","name":"Nous","plan_usage":{"kind":"usage_window","gauges":[{"label":"day","left_fraction":0.25,"resets_at_ms":9_999_999_999_000u64}]}}]});
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.event(Event::Result {
                id: mid,
                result: Ok(payload),
            });
        });
        ws.shell.hidden_items.remove("context-usage");
        (ws.shell.status_bar_open, ws.shell.context_usage_panel) = (true, Some((120.0, 800.0)));
        ws.shell.status_bar.route_allowance_now_ms = Some(60_000);
        let seed = |w: &WingsWorkspace, c: &Client| w.seed_live_status_bar(c).route_allowance_now_ms;
        let (seeded, keep) = {
            let c = &cx.global::<ProtocolClientGlobal>().0;
            let mut probe = ws.seed_live_status_bar(c);
            let s = probe.route_allowance_now_ms;
            apply_live_status_bar(&mut probe, c, None, None, true);
            (s, probe.route_allowance_now_ms.is_some())
        };
        assert_eq!(seeded, Some(60_000));
        let _ = ws.poll_live_housekeeping(window, cx);
        assert_eq!(ws.shell.status_bar.route_allowance_now_ms.is_some(), keep);
        ws.shell.status_bar.route_allowance_now_ms = Some(60_000);
        ws.sync_status_bar(cx);
        assert_eq!(ws.shell.status_bar.route_allowance_now_ms.is_some(), keep);
        for (bar_open, panel, clk) in [
            (true, Some((120.0, 800.0)), None),
            (false, Some((120.0, 800.0)), Some(60_000)),
            (true, None, Some(60_000)),
        ] {
            (ws.shell.status_bar_open, ws.shell.context_usage_panel) = (bar_open, panel);
            ws.shell.status_bar.route_allowance_now_ms = clk;
            assert_eq!(seed(ws, &cx.global::<ProtocolClientGlobal>().0), None);
        }
        let _ = ws.poll_live_housekeeping(window, cx);
        assert_eq!(ws.shell.status_bar.route_allowance_now_ms, None);
        ws.shell.status_bar.route_allowance_now_ms = Some(60_000);
        ws.sync_status_bar(cx);
        assert_eq!(ws.shell.status_bar.route_allowance_now_ms, None);
        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    });
    assert!(res.is_ok());
}
