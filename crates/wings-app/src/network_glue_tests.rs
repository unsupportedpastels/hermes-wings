use super::*;
use crate::globals::register_globals;
use crate::{RuntimeOptions, install_test_guards};
use gpui::TestAppContext;
use wings_protocol::api::{Connection, Event};

const URL: &str = "https://offline.example.test";

fn phase(cx: &mut TestAppContext) -> Phase {
    cx.update(|cx| cx.global::<Pcg>().0.phase)
}

fn see(cx: &mut TestAppContext, last: u8, seconds: u64, at: Instant) {
    let address = Some(IpAddr::from([192, 0, 2, last]));
    let at = at + Duration::from_secs(seconds);
    cx.update(|cx| apply(URL.into(), address, at, cx));
}

#[gpui::test]
fn only_another_way_to_the_gateway_makes_a_new_connection(cx: &mut TestAppContext) {
    install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Route::default());
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        std::mem::forget(rx);
        let mut client = wings_protocol::core::Client::new(tx);
        client.connect(Connection {
            url: URL.into(),
            token: "synthetic".into(),
            ..Default::default()
        });
        client.event(Event::Connecting("d".into()));
        client.event(Event::Connected);
        cx.set_global(Pcg(client));
    });
    let t = Instant::now();
    see(cx, 1, 0, t);
    assert_eq!(phase(cx), Phase::Online, "the first look only remembers");
    see(cx, 1, 20, t);
    assert_eq!(phase(cx), Phase::Online, "a VPN beside it changes nothing");
    cx.update(|cx| apply(URL.into(), None, t, cx));
    assert_eq!(
        phase(cx),
        Phase::Online,
        "no network at all: nothing to try"
    );
    see(cx, 2, 40, t);
    assert_eq!(phase(cx), Phase::Connecting, "it was not lost by the gap");
}
