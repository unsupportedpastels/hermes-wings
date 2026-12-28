use super::*;

#[gpui::test]
fn spoken_words_that_may_have_arrived_are_kept_and_said_so(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.talk();
    r.say("delete the old logs");
    assert_eq!(r.sent(), ["delete the old logs"]);
    let id = r.submitted.take().unwrap();
    r.vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let result = Err("Gateway request timed out; outcome unknown".into());
            g.0.event(Event::Result { id, result });
            let tab = &g.0.tabs[0];
            assert_eq!(tab.draft, "delete the old logs");
            assert!(tab.error.starts_with("Delivery unconfirmed"));
        });
    });
    r.sync();
    assert!(r.sent().is_empty(), "nothing repeats it by itself");
}
