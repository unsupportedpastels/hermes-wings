use std::sync::{Arc, Mutex};

use gpui::{TestAppContext, VisualTestContext as Vcx, WindowHandle};
use serde_json::json;
use wings_protocol::core::elsewhere::Attention;
use wings_protocol::remote_rpc::stub;

use super::*;
use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::fleet_machines::tests::window;
use crate::workspace_actions::session_actions::archive_undo::tests::wait_until;

fn look(win: WindowHandle<WingsWorkspace>, vcx: &mut Vcx, now: Instant) {
    win.update(vcx, |ws, _, cx| tick(ws, now, cx)).unwrap();
    vcx.run_until_parked();
}

fn heard(vcx: &Vcx) -> Option<Option<Attention>> {
    vcx.read(|cx| {
        let machines = cx.global::<Pcg>().0.machines();
        let lab = machines.get("lab")?;
        Some(lab.first().map(|(_, s)| s.attention))
    })
}

#[gpui::test]
fn a_question_on_another_machine_is_heard_over_one_socket_and_forgotten_when_it_is_gone(
    cx: &mut TestAppContext,
) {
    let asked = Arc::new(Mutex::new(0));
    let count = Arc::clone(&asked);
    let url = stub::serve(Box::new(move |_, _| {
        *count.lock().unwrap() += 1;
        json!({"sessions": [{"id": "s1", "session_key": "s1", "status": "waiting"}]})
    }));
    let (win, mut vcx) = window(cx, &url, "http://127.0.0.1:9");
    let (tx, _) = tokio::sync::mpsc::unbounded_channel();
    vcx.update(|_, cx| cx.set_global(Pcg(wings_protocol::core::Client::new(tx))));
    assert_eq!(heard(&vcx), None, "nothing is known yet");
    let now = Instant::now();
    look(win, &mut vcx, now);
    wait_until(&mut vcx, |vcx| heard(vcx) == Some(Some(Attention::Input)));
    let agents = win
        .read_with(&vcx, |ws, _| wanted(ws)["lab"].len())
        .unwrap();
    for _ in 0..20 {
        look(win, &mut vcx, now);
    }
    assert_eq!(*asked.lock().unwrap(), agents, "one question per agent");
    assert_eq!(vcx.read(|cx| traffic("lab", cx)).asked, agents);
    // The list says the machine is offline: what it said is not shown any more.
    win.update(&mut vcx, |ws, _, _| {
        for group in &mut ws.workspace.sidebar.fleet_groups {
            group.status = HostConnectionState::Disconnected;
        }
    })
    .unwrap();
    look(win, &mut vcx, now);
    assert_eq!(heard(&vcx), None);
}

#[test]
fn a_lost_machine_is_tried_ever_less_often_and_not_all_at_once() {
    let waits: Vec<u64> = (0..8).map(|n| retry_after("lab", n).as_secs()).collect();
    assert!(
        waits[0] >= 10 && waits.windows(2).all(|w| w[1] >= w[0] || w[0] >= 300),
        "{waits:?}"
    );
    assert!(waits.iter().all(|s| *s <= 375));
    assert_ne!(retry_after("lab", 1), retry_after("nas", 1));
}

#[test]
fn a_notification_names_another_machine_only_when_wings_wrote_it() {
    use crate::live_bridge::native_notify::NativeNotifyKind;
    let key = encode_fleet_agent_target("lab", "ops");
    let mut req = NativeNotifyRequest::new(NativeNotifyKind::Input, "t", "b");
    req.profile = Some(key.clone());
    assert_eq!(own_key(&req), Some(key));
    req.from_webview = true;
    assert_eq!(own_key(&req), None);
    (req.from_webview, req.profile) = (false, Some("ops".into()));
    assert_eq!(own_key(&req), None);
}
