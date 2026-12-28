//! Connects the agent the pointer rests on, so that the click finds it ready
//! (Desktop `use-profile-prewarm.ts`).

use std::time::{Duration, Instant};

use gpui::{BorrowAppContext, Context};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace;

/// Resting on an agent this long means it (`PREWARM_DWELL_MS`), sweeping over it does not.
const DWELL: Duration = Duration::from_millis(120);

/// The pointer came to `profile`, or left the agent it was on.
pub(crate) fn point_at(
    ws: &mut WingsWorkspace,
    profile: Option<String>,
    cx: &mut Context<WingsWorkspace>,
) {
    ws.live.pointed += 1;
    let (seen, Some(profile)) = (ws.live.pointed, profile) else {
        return;
    };
    if !ws.is_live_mode() {
        return;
    }
    cx.spawn(async move |weak, cx| {
        cx.background_executor().timer(DWELL).await;
        let _ = weak.update(cx, |this, cx| {
            if this.live.pointed == seen && cx.has_global::<Pcg>() {
                cx.update_global::<Pcg, _>(|g, _| g.0.prepare_agent(&profile, Instant::now()));
            }
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::sync::mpsc::unbounded_channel;
    use wings_protocol::api::{Command, Connection, Event};
    use wings_protocol::core::Client;
    use wings_sidebar::model::SidebarAction;

    use super::*;
    use crate::fixture_loader::LoadedWorkspace;
    use crate::workspace::ConnectionMode;

    #[gpui::test]
    fn resting_on_an_agent_connects_it_and_sweeping_over_it_does_not(
        cx: &mut gpui::TestAppContext,
    ) {
        crate::install_test_guards();
        let (tx, mut rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "http://127.0.0.1:18649".into(),
            token: "tok-syn".into(),
            ..Default::default()
        });
        c.event(Event::Connecting(String::new()));
        let ready = json!({"type": "gateway.ready", "payload": {
            "change_events": true, "skin_profile": "default"}});
        c.event(Event::Notification {
            method: "event".into(),
            params: ready,
        });
        c.event(Event::Connected);
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { id, method, .. } = cmd
                && method == "profiles.list"
            {
                let row = |name| {
                    json!({"name": name, "last_session": null, "worker_session": null,
                           "canonical_session": null})
                };
                let result = Ok(json!({"profiles": (["default", "one", "two"].map(row))}));
                c.event(Event::Result { id, result });
            }
        }
        let opts = crate::RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        let own = opts.clone();
        cx.update(|cx| {
            crate::register_globals(cx, opts, None);
            cx.set_global(Pcg(c));
        });
        let window = cx.add_window(|_, cx| {
            let empty = LoadedWorkspace::empty(None);
            WingsWorkspace::from_loaded(empty, ConnectionMode::Connected, own, cx)
        });
        let mut point = |agent: &str, over: bool, wait: u64| {
            window
                .update(cx, |ws, window, cx| {
                    let action = SidebarAction::PointAtAgent(agent.into(), over);
                    crate::live_project::subagent_sidebar_sync::dispatch_sidebar_action(
                        ws, action, window, cx,
                    );
                })
                .unwrap();
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(wait));
            cx.run_until_parked();
            let commands = std::iter::from_fn(|| rx.try_recv().ok());
            commands
                .filter(|c| matches!(c, Command::Fork { .. }))
                .count()
        };
        assert_eq!(point("one", true, 60), 0);
        assert_eq!(point("one", false, 200), 0, "only passed over");
        assert_eq!(point("two", true, 119), 0);
        assert_eq!(point("two", false, 0), 0);
        assert_eq!(point("one", true, 121), 1);
        assert_eq!(point("one", true, 500), 0, "once");
    }
}
