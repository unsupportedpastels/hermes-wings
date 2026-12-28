use super::{
    CHAT_OVERLAY_HANDLER, CHAT_OVERLAY_SCRIPT, OverlayActivity, OverlayComposer, OverlayEffectMode,
    OverlayMessage, OverlayPane, OverlaySnapshot, overlay_activity_script, overlay_update_script,
};

#[test]
fn scripts_escape_ids_and_carry_no_other_text() {
    let snapshot = OverlaySnapshot {
        paused: false,
        panes: vec![OverlayPane {
            id: "a</script>\u{2028}\"".into(),
            session_id: None,
            composer: OverlayComposer {
                left: 1.0,
                top: 2.5,
                width: 3.0,
            },
            ..OverlayPane::default()
        }],
    };
    let script = overlay_update_script(&snapshot).expect("script");
    assert!(!script.contains("</script>") && !script.contains('\u{2028}'));
    for key in [
        "\"sessionId\":null",
        "\"scrolledUp\":false",
        "\"composer\":{\"left\":1.0,\"top\":2.5,\"width\":3.0}",
    ] {
        assert!(script.contains(key), "{key} missing in {script}");
    }
    let act = |a| overlay_activity_script("p", a).expect("script");
    let point = act(OverlayActivity::Pointer { x: 4.0, y: 5.0 });
    assert!(point.contains(r#"{"type":"pointer","x":4.0,"y":5.0}"#));
    assert!(act(OverlayActivity::Input).contains(r#"{"type":"input"}"#));
    assert!(act(OverlayActivity::Leave).contains(r#"{"type":"leave"}"#));
    assert!(CHAT_OVERLAY_SCRIPT.contains(&format!("\"{CHAT_OVERLAY_HANDLER}\"")));
}

#[test]
fn page_messages_parse_and_bad_ones_are_refused() {
    let parse = OverlayMessage::parse;
    assert_eq!(
        parse(r#"{"type":"mounted"}"#),
        Some(OverlayMessage::Mounted)
    );
    assert_eq!(
        parse(r#"{"type":"clearance","pane":"p","pixels":40}"#),
        Some(OverlayMessage::Clearance {
            pane: "p".into(),
            pixels: 40.0
        })
    );
    assert_eq!(
        parse(
            r#"{"type":"textEffect","pane":"p","id":7,"mode":"scatter","x":1,"y":2,"radius":null,"durationMs":900}"#
        ),
        Some(OverlayMessage::TextEffect {
            pane: "p".into(),
            id: 7,
            mode: OverlayEffectMode::Scatter,
            x: 1.0,
            y: 2.0,
            radius: None,
            duration_ms: Some(900.0),
        })
    );
    let too_many = format!(
        r#"{{"type":"regions","regions":[{}]}}"#,
        vec!["[0,0,1,1]"; 65].join(",")
    );
    let huge = format!(
        r#"{{"type":"focusComposer","pane":"{}"}}"#,
        "x".repeat(20_000)
    );
    for bad in [
        "",
        "null",
        r#"{"type":"unknown"}"#,
        r#"{"type":"clearance","pane":"","pixels":40}"#,
        r#"{"type":"clearance","pane":"p","pixels":1e999}"#,
        r#"{"type":"regions","regions":[[0,0,0,5]]}"#,
        r#"{"type":"regions","regions":[[0,0,5]]}"#,
        r#"{"type":"textEffect","pane":"p","id":-1,"mode":"ripple","x":1,"y":2}"#,
        r#"{"type":"textEffect","pane":"p","id":1,"mode":"melt","x":1,"y":2}"#,
        r#"{"type":"textEffect","pane":"p","id":1,"mode":"ripple","x":1,"y":2,"radius":-3}"#,
        &too_many,
        &huge,
    ] {
        assert_eq!(parse(bad), None, "{}", &bad[..bad.len().min(80)]);
    }
}
