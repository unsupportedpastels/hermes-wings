use super::*;

#[gpui::test]
fn escape_while_opening_discards_the_late_microphone(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.io.hold_open.store(true, Ordering::SeqCst);
    r.win
        .update(&mut r.vcx, |ws, w, cx| {
            w.activate_window();
            ws.restore_root_focus(Some(w), cx);
            ws.handle_composer_action(CA::ToggleVoice, cx);
        })
        .unwrap();
    assert!(r.ws(|ws, _| ws.workspace.composer.voice_active));
    r.vcx.simulate_keystrokes("escape");
    let late = r.io.waiting.lock().unwrap().pop().unwrap();
    let _ = late.try_send(Ok(r.io.mic()));
    r.assert_released("Escape before the microphone opens");
}

#[gpui::test]
fn a_lost_capture_worker_does_not_leave_a_recording_or_a_call_open(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.act(CA::ToggleVoice);
    assert_eq!(r.io.open(), 1);
    r.io.mics.lock().unwrap().clear();
    r.assert_released("dictation worker exited");
    r.talk();
    // A conversation gets one retry, like an explicit device error.
    r.io.mics.lock().unwrap().clear();
    r.vcx.run_until_parked();
    assert_eq!(r.io.open(), 1);
    assert_eq!(r.io.opened.load(Ordering::SeqCst), 3);
    r.io.mics.lock().unwrap().clear();
    r.assert_released("conversation worker exited twice");
}
