use super::*;
use gpui::BorrowAppContext;
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;

use crate::fixture_loader::LoadedWorkspace;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::subagent_glue::tick_polls_at;
use crate::workspace::{ConnectionMode, WingsWorkspace};

const SEC: Duration = Duration::from_secs(1);

#[gpui::test]
fn repair_checks_run_four_times_less_often_on_battery(cx: &mut gpui::TestAppContext) {
    let t0 = Instant::now();
    cx.update(|cx| {
        assert_eq!(repair_gap(SEC, true, cx), SEC);
        read_battery_with(t0, || true, cx);
        assert_eq!(repair_gap(SEC, true, cx), SEC * 4);
        assert_eq!(
            repair_gap(SEC, false, cx),
            SEC,
            "the only source of changes"
        );
        // The system is asked every half minute, not at every tick.
        read_battery_with(t0 + SEC * 29, || unreachable!(), cx);
        read_battery_with(t0 + SEC * 30, || false, cx);
        assert_eq!(repair_gap(SEC, true, cx), SEC);
    });
}

#[gpui::test]
fn an_hour_on_battery_asks_a_quarter_as_often(cx: &mut gpui::TestAppContext) {
    let mut asked = |battery: bool| {
        crate::install_test_guards();
        let (tx, mut rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: format!("http://127.0.0.1:{}", 18_640 + u16::from(battery)),
            token: "tok-syn".into(),
            ..Default::default()
        });
        c.event(Event::Connecting(String::new()));
        c.event(Event::Connected);
        c.mail.pushes = true;
        let opts = crate::RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        let own = opts.clone();
        cx.update(|cx| {
            crate::register_globals(cx, opts, None);
            cx.set_global(Pcg(c));
            cx.set_global(Battery {
                in_use: battery,
                read_at: None,
            });
        });
        let window = cx.add_window(|_, cx| {
            let empty = LoadedWorkspace::empty(None);
            WingsWorkspace::from_loaded(empty, ConnectionMode::Connected, own, cx)
        });
        let t0 = Instant::now();
        let mut rosters = 0;
        window
            .update(cx, |ws, _, cx| {
                ws.live.last_phase = Some(wings_protocol::core::Phase::Online);
                for sec in (0_u32..3600).step_by(10) {
                    tick_polls_at(ws, true, t0 + SEC * sec, i64::from(sec) * 1000, cx);
                    while let Ok(cmd) = rx.try_recv() {
                        if let Command::Rpc { id, method, .. } = cmd
                            && method == "subagent.roster"
                        {
                            rosters += 1;
                            let result = Ok(serde_json::json!({"sessions": []}));
                            cx.update_global::<Pcg, _>(|g, _| {
                                g.0.event(Event::Result { id, result });
                            });
                        }
                    }
                }
            })
            .unwrap();
        rosters
    };
    assert_eq!((asked(false), asked(true)), (12, 3));
}
