use super::*;

#[gpui::test]
fn failed_restart_clears_seal_only_when_staged_build_changed(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        cx.set_global(State {
            seal: Some("abc".into()),
            confirming: true,
            ..State::default()
        });
        handle(
            Event::Failed("Another copy of Hermes Wings is open.".into()),
            cx,
        );
        let s = cx.global::<State>();
        assert_eq!(s.seal.as_deref(), Some("abc"));
        assert!(!s.confirming);
        assert!(s.error.is_some());

        handle(Event::Failed(super::super::install::CHANGED.into()), cx);
        let s = cx.global::<State>();
        assert!(
            s.seal.is_none(),
            "stale seal must clear so user can rebuild"
        );
        assert!(s.error.is_some());
    });
}

#[test]
fn terminal_worker_event_waits_for_full_channel_instead_of_dropping() {
    crate::install_test_guards();
    let (tx, rx) = async_channel::bounded(1);
    tx.try_send(Event::Step(BuildStep::plain("old"))).unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let sender = std::thread::spawn(move || {
        let ok = deliver_to(&tx, Event::Done(Ok("seal".into())));
        let _ = done_tx.send(ok);
    });
    std::thread::sleep(Duration::from_millis(40));
    assert!(matches!(rx.recv_blocking(), Ok(Event::Step(_))));
    let delivered = done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    sender.join().unwrap();
    assert!(delivered, "terminal worker event was dropped");
    assert!(matches!(rx.try_recv(), Ok(Event::Done(Ok(ref s))) if s == "seal"));
}

#[gpui::test]
fn failed_check_does_not_set_build_error_or_open_window(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        cx.set_global(State::default());
        handle(
            Event::Checked(json!({
                "error": "check-failed",
                "message": "Could not reach GitHub.",
                "retryAt": 5000
            })),
            cx,
        );
        assert!(cx.global::<State>().error.is_none());
        assert!(cx.windows().is_empty());
    });
}

#[gpui::test]
fn checked_event_does_not_overwrite_unread_build_or_recovery_error(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        cx.set_global(State {
            error: Some("The update was interrupted. Restored your previous Hermes Wings.".into()),
            ..State::default()
        });
        handle(
            Event::Checked(json!({"error": "check-failed", "message": "offline"})),
            cx,
        );
        assert_eq!(
            cx.global::<State>().error.as_deref(),
            Some("The update was interrupted. Restored your previous Hermes Wings.")
        );
        handle(Event::Checked(json!({"updateAvailable": false})), cx);
        assert_eq!(
            cx.global::<State>().error.as_deref(),
            Some("The update was interrupted. Restored your previous Hermes Wings.")
        );
    });
}

#[test]
fn next_check_delay_retries_sooner_and_respects_retry_at() {
    crate::install_test_guards();
    let mut s = State::default();
    assert_eq!(next_check_delay(&s, 1_000), DAILY_CHECK);

    s.check_error = Some("offline".into());
    assert!(can_auto_check(&s));
    assert_eq!(next_check_delay(&s, 1_000), RETRY_CHECK);

    s.retry_at = 1_000 + 60;
    assert_eq!(next_check_delay(&s, 1_000), RETRY_CHECK);

    s.retry_at = 1_000 + 7_200;
    assert_eq!(next_check_delay(&s, 1_000), Duration::from_secs(7_200));

    s.error = Some("build failed".into());
    assert!(!can_auto_check(&s));
}

#[gpui::test]
fn auto_check_skips_when_unread_error_and_records_check_error_separately(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        cx.set_global(State {
            error: Some("Build failed. Your installed Hermes Wings was not changed.".into()),
            ..State::default()
        });
        handle(Event::AutoCheck, cx);
        let s = cx.global::<State>();
        assert!(!s.checking);
        assert_eq!(
            s.error.as_deref(),
            Some("Build failed. Your installed Hermes Wings was not changed.")
        );

        cx.set_global(State::default());
        handle(
            Event::Checked(json!({
                "error": "check-failed",
                "message": "GitHub is limiting requests.",
                "retryAt": 9_000
            })),
            cx,
        );
        let s = cx.global::<State>();
        assert!(s.error.is_none());
        assert_eq!(
            s.check_error.as_deref(),
            Some("GitHub is limiting requests.")
        );
        assert_eq!(s.retry_at, 9_000);
        assert!(can_auto_check(s));

        handle(Event::Checked(json!({"updateAvailable": false})), cx);
        let s = cx.global::<State>();
        assert!(s.check_error.is_none());
        assert_eq!(s.retry_at, 0);
    });
}

#[test]
fn failure_notes_state_installed_version_status_without_raw_swap_errors() {
    crate::install_test_guards();
    assert!(
        unchanged_note("Another copy of Wings is updating.".into())
            .ends_with("Your installed Hermes Wings was not changed.")
    );
    assert_eq!(
        unchanged_note("Update canceled. Your installed app is unchanged.".into()),
        "Update canceled. Your installed app is unchanged."
    );
    assert_eq!(
        recovery_note("The update was interrupted. Restored your previous Hermes Wings.".into()),
        "The update was interrupted. Restored your previous Hermes Wings."
    );
    assert_eq!(
        recovery_note("Cannot verify the previous Hermes Wings. Kept both copies.".into()),
        "Cannot verify the previous Hermes Wings. Kept both copies."
    );
    let swap_err = recovery_note("Update failed. Access is denied (os error 5)".into());
    assert!(swap_err.contains("not changed or was restored"));
    assert!(swap_err.contains("Open log"));
    assert!(!swap_err.contains("os error 5"));
}

#[test]
fn update_window_size_scales_with_zoom_and_fits_display() {
    crate::install_test_guards();
    let prev = wings_ui::scale::interface_scale();
    wings_ui::scale::set_interface_scale(1.0);
    let s100 = window_size(None);
    assert_eq!((s100.width, s100.height), (gpui::px(560.), gpui::px(520.)));
    wings_ui::scale::set_interface_scale(1.5);
    let s150 = window_size(Some(size(gpui::px(1920.), gpui::px(1080.))));
    assert_eq!((s150.width, s150.height), (gpui::px(840.), gpui::px(780.)));
    wings_ui::scale::set_interface_scale(2.0);
    let clamped = window_size(Some(size(gpui::px(1000.), gpui::px(700.))));
    assert_eq!(
        (clamped.width, clamped.height),
        (gpui::px(900.), gpui::px(630.))
    );
    wings_ui::scale::set_interface_scale(prev);
}

#[test]
fn compiled_news_number_matches_repository_news_file() {
    crate::install_test_guards();
    let news = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../NEWS.md"),
    )
    .expect("NEWS.md must exist at repository root");
    let latest = wings_protocol::source_update::latest_number(&news)
        .expect("NEWS.md must contain at least one numbered section");
    assert_eq!(super::super::installed_news_number(), Some(latest));
    assert_eq!(view_body::toggle_label(84, false), "Show all changes (84)");
    assert_eq!(view_body::toggle_label(84, true), "Hide all changes (84)");
}

#[gpui::test]
fn toggle_commits_flips_and_resets_only_when_target_changes(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        cx.set_global(State {
            status: json!({"targetSha": "a".repeat(40), "behind": 3}),
            ..State::default()
        });
        assert!(!cx.global::<State>().show_commits);
        handle(Event::ToggleCommits, cx);
        assert!(cx.global::<State>().show_commits);
        handle(
            Event::Checked(json!({"targetSha": "a".repeat(40), "behind": 3})),
            cx,
        );
        assert!(cx.global::<State>().show_commits);
        handle(
            Event::Checked(json!({"targetSha": "b".repeat(40), "behind": 4})),
            cx,
        );
        assert!(!cx.global::<State>().show_commits);
    });
}

#[gpui::test]
fn update_window_follows_live_zoom_change_while_open(cx: &mut gpui::TestAppContext) {
    let prev = wings_ui::scale::interface_scale();
    cx.update(|cx| {
        cx.set_global(Theme::light());
        crate::bootstrap::window_zoom::set_zoom(1.0, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        open_view_for_test(cx);
    });
    cx.run_until_parked();
    let before = cx.update(|cx| {
        let win = cx
            .windows()
            .into_iter()
            .find_map(|w| w.downcast::<View>())
            .expect("update window should be open");
        win.update(cx, |_, w, _| (w.bounds().size, w.rem_size()))
            .unwrap()
    });
    assert_eq!(before.0, size(gpui::px(560.), gpui::px(520.)));

    cx.update(|cx| {
        crate::bootstrap::window_zoom::set_zoom(1.5, cx);
    });
    cx.run_until_parked();
    let after = cx.update(|cx| {
        let win = cx
            .windows()
            .into_iter()
            .find_map(|w| w.downcast::<View>())
            .expect("update window should remain open");
        win.update(cx, |_, w, _| (w.bounds().size, w.rem_size()))
            .unwrap()
    });
    wings_ui::scale::set_interface_scale(prev);
    assert!(
        (f32::from(after.1) - f32::from(before.1) * 1.5).abs() < 0.25,
        "rem_size did not follow zoom: before={:?} after={:?}",
        before.1,
        after.1
    );
    assert!(
        f32::from(after.0.width) > 750.0,
        "window bounds did not resize with zoom: {:?}",
        after.0
    );
}

#[test]
fn offer_title_includes_change_count() {
    crate::install_test_guards();
    assert_eq!(
        view_body::offer_title(&json!({"behind": 1})),
        "A new version is available (1 change)"
    );
    assert_eq!(
        view_body::offer_title(&json!({"behind": 84})),
        "A new version is available (84 changes)"
    );
    assert_eq!(
        view_body::offer_title(&json!({"behind": null, "message": "Custom"})),
        "Custom"
    );
}
