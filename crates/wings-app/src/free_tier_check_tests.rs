use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::Client;

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::live_client::direct_conn;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

const PAGE: &str = "https://portal.nousresearch.com/challenge/abc";

struct Rig {
    win: WindowHandle<Ws>,
    calls: UnboundedReceiver<Command>,
    cx: VisualTestContext,
}

impl Rig {
    fn new(cx: &mut TestAppContext) -> Self {
        install_test_guards();
        let (tx, calls) = unbounded_channel();
        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            let mut client = Client::new(tx);
            client.connect(direct_conn("http://127.0.0.1:9".into(), "tok".into()));
            client.event(Event::Connecting(String::new()));
            client.event(Event::Connected);
            cx.set_global(Pcg(client));
        });
        let base = LoadedWorkspace::empty(None);
        let win = cx.add_window(|_, cx| Ws::from_loaded(base, ConnectionMode::Connected, opts, cx));
        let cx = VisualTestContext::from_window(win.into(), cx);
        cx.run_until_parked();
        Self { win, calls, cx }
    }

    /// The gateway's event, through the same way every event takes.
    fn event(&mut self, payload: Value) {
        let params =
            json!({ "type": "free_tier.challenge", "profile": "default", "payload": payload });
        self.cx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Notification {
                    method: "event".into(),
                    params,
                });
            });
        });
        let win = self.win;
        self.cx.cx.update(|cx| {
            let events = cx.global::<Pcg>().0.take_upstream_events();
            crate::provider_setup::on_wake(&events, false, &[win], cx);
        });
        self.cx.run_until_parked();
    }

    fn update<R>(&mut self, f: impl FnOnce(&mut Ws, &mut Window, &mut Context<Ws>) -> R) -> R {
        let out = self.win.update(&mut self.cx, f).unwrap();
        self.cx.run_until_parked();
        out
    }

    /// Moves the page to `url` and lets the window look.
    fn goes_to(&mut self, url: &str) {
        self.update(|ws, _, _| {
            let running = ws.live.free_tier_check.running.as_mut().expect("a check");
            running.view.backend_mut().unwrap().load_url(url).unwrap();
        });
        self.look(Duration::ZERO);
    }

    fn look(&mut self, later: Duration) {
        self.update(|ws, _, cx| step(ws, Instant::now() + later, cx));
    }

    fn placed(&mut self) -> (Bounds<Pixels>, bool) {
        self.update(|_, _, cx| cx.notify());
        let placed = |ws: &mut Ws| ws.live.free_tier_check.running.as_ref()?.placed;
        self.update(|ws, _, _| placed(ws)).expect("placed")
    }

    fn running(&mut self) -> bool {
        self.update(|ws, _, _| ws.live.free_tier_check.running.is_some())
    }

    fn told(&mut self) -> Vec<Value> {
        std::iter::from_fn(|| self.calls.try_recv().ok())
            .filter_map(|c| match c {
                Command::Rpc { method, params, .. } if method == "free_tier.challenge_result" => {
                    Some(params)
                }
                _ => None,
            })
            .collect()
    }
}

#[gpui::test]
fn a_check_that_passes_out_of_sight_is_reported_once(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let asked = json!({ "type": "browser", "url": PAGE, "required": true, "attempt": 2 });
    rig.event(asked.clone());
    rig.goes_to(&format!("{PAGE}#working"));
    assert!(rig.running());
    assert!(
        rig.cx.debug_bounds("free-tier-check").is_none(),
        "nothing to show"
    );
    let (page, _) = rig.placed();
    assert!(page.right() <= px(0.0), "beside the window: {page:?}");
    assert!(rig.told().is_empty());
    rig.goes_to(&format!("{PAGE}#done"));
    assert!(!rig.running());
    let told = rig.told();
    let want = json!({ "profile": "default", "url": PAGE, "attempt": 2, "outcome": "done" });
    assert_eq!(told, [want]);
    // The same attempt is not run again, only answered.
    rig.event(asked);
    assert!(!rig.running());
    assert_eq!(rig.told().len(), 1);
}

#[gpui::test]
fn it_shows_only_when_it_needs_the_person_and_can_be_closed(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.event(json!({ "type": "browser", "url": PAGE }));
    rig.goes_to(&format!("{PAGE}#interactive"));
    assert!(rig.cx.debug_bounds("free-tier-check").is_some());
    let covered = rig.update(|ws, _, _| crate::secondary_fallback::workspace_blocks_secondary(ws));
    assert!(covered, "no other page is drawn over it");
    let covered =
        rig.update(|ws, _, _| crate::inline_preview_glue::workspace_blocks_shared_overlays(ws));
    assert!(covered, "nor the browser pane");
    let (page, visible) = rig.placed();
    let card = rig.cx.debug_bounds("free-tier-check").unwrap();
    assert!(visible && page.origin.x >= card.origin.x && page.size.width == px(WIDTH));
    rig.look(HIDDEN_LIMIT + Duration::from_secs(1));
    assert!(rig.running(), "the person has the ticket's own life");
    rig.update(|ws, _, cx| finish(ws, "closed", cx));
    assert!(rig.cx.debug_bounds("free-tier-check").is_none());
    assert_eq!(rig.told()[0]["outcome"], "closed");

    // One that only measures is never shown.
    rig.event(json!({ "type": "browser", "url": PAGE, "required": false }));
    rig.goes_to(&format!("{PAGE}#interactive"));
    assert!(!rig.running());
    assert_eq!(rig.told()[0]["outcome"], "failed");
}

#[gpui::test]
fn only_the_portals_check_pages_are_opened(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    for url in [
        "https://evil.example.test/challenge/abc",
        "https://portal.nousresearch.com/account",
        "https://portal.nousresearch.com/challengers",
        "https://me:pw@portal.nousresearch.com/challenge",
        "http://portal.nousresearch.com/challenge",
        "file:///etc/hosts",
        "not an address",
    ] {
        rig.event(json!({ "type": "browser", "url": url }));
        assert!(!rig.running(), "{url}");
        assert_eq!(rig.told()[0]["outcome"], "refused", "{url}");
    }
    // Leaving the portal ends it, whatever the other page claims.
    rig.event(json!({ "type": "browser", "url": PAGE }));
    rig.goes_to("https://evil.example.test/#interactive");
    assert!(!rig.running());
    assert_eq!(rig.told()[0]["outcome"], "failed");
    let block = host(PORTAL.to_owned()).block_navigation.unwrap();
    assert!(block("https://evil.example.test/") && !block(PAGE));
}

#[gpui::test]
fn its_web_view_has_no_bridge_and_its_own_storage(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.event(json!({ "type": "browser", "url": PAGE }));
    let partition = rig.update(|ws, _, _| {
        let running = ws.live.free_tier_check.running.as_ref().unwrap();
        running.view.partition()
    });
    let page = wings_webview::bridge::PORTAL_PARTITION;
    let pane = PreviewWebViewHost::new().partition();
    assert!(partition != page && partition != pane, "{partition}");
    rig.look(HIDDEN_LIMIT + Duration::from_secs(1));
    assert_eq!(rig.told()[0]["outcome"], "timeout");
}
