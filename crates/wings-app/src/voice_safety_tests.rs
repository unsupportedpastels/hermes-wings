use std::time::Duration;

use gpui::TestAppContext;
use serde_json::{Value, json};
use wings_composer::model::ComposerAction as CA;
use wings_composer::voice_ui::VoiceAction;
use wings_i18n::voice_live as t;
use wings_protocol::voice_live::line::Command;
use wings_protocol::voice_live::session::Engine;
use wings_protocol::voice_live::{Event, Speaker};
use wings_shell::model::NavDestination;
use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};
use wings_sidebar::model::SidebarAction;

use super::Conversation;
use super::tests::{Phone, answers, permission, spoken, status};
use crate::connect_card::LastConnection;
use crate::voice_conv::tests::Rig;
use crate::workspace_mutations::group_chat_glue::{
    handle_group_action, has_active_room, sync_for_render as sync_groups,
};

fn read_out(p: &mut Phone) -> Vec<String> {
    p.wait(3_000);
    let cmds = p.commands();
    let lines: Vec<String> = spoken(&cmds).into_iter().map(str::to_owned).collect();
    if !lines.is_empty() {
        p.event(Event::Speaking(true));
        for line in &lines {
            p.say(Speaker::Voice, line);
        }
        p.wait(400);
        p.event(Event::Speaking(false));
        p.wait(800);
    }
    lines
}

fn ask_approval(p: &mut Phone, id: &str, data: Value) {
    p.client(|c| {
        c.tabs[0].chat.busy = true;
        c.tabs[0].chat.ask(json!(id), Some(0), true, data);
    });
}

fn start_busy(cx: &mut TestAppContext) -> Phone {
    let mut p = Phone::call(cx);
    p.ask("Run the task.");
    p.r.sent();
    p.client(|c| c.tabs[0].chat.busy = true);
    p
}

#[gpui::test]
fn raw_mic_stays_muted_during_echo_tail_after_playback_stops(cx: &mut TestAppContext) {
    let mut p = Phone::call(cx);
    p.event(Event::Speaking(true));
    p.r.hear(0.0, 640);
    p.commands();
    p.event(Event::Speaking(false));
    // Immediately after playback stops, uncleaned mic must stay zeroed during the echo tail.
    p.r.hear(0.15, 160);
    let tail = p.commands();
    assert!(!tail.is_empty());
    assert!(
        tail.iter()
            .all(|c| matches!(c, Command::Mic { pcm, .. } if pcm.iter().all(|&s| s == 0))),
        "echo tail leaked non-zero audio: {tail:?}"
    );
    // Past the 500 ms tail, real speech passes through.
    p.r.hear(0.0, 480);
    p.commands();
    p.r.hear(0.5, 160);
    let after = p.commands();
    assert!(
        after
            .iter()
            .any(|c| matches!(c, Command::Mic { pcm, .. } if pcm.iter().any(|&s| s != 0))),
        "speech after echo tail was silenced: {after:?}"
    );
}

#[gpui::test]
fn two_cards_at_once_require_separate_spoken_answers(cx: &mut TestAppContext) {
    let mut p = start_busy(cx);
    ask_approval(
        &mut p,
        "a1",
        json!({"command": "echo one", "choices": ["once", "deny"], "runs_on": "local"}),
    );
    ask_approval(
        &mut p,
        "a2",
        json!({"command": "echo two", "choices": ["once", "deny"], "runs_on": "local"}),
    );
    let lines = read_out(&mut p);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("echo one"), "{lines:?}");
    p.say(Speaker::User, "Yes.");
    p.wait(2_000);
    let got = answers(&mut p);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(
        (&got[0]["prompt_id"], &got[0]["choice"]),
        (&json!("a1"), &json!("once"))
    );
    // A second card must not be answered until a1 clears and a2 is read out separately.
    p.client(|c| {
        c.tabs[0].chat.questions.pop_front();
    });
    p.say(Speaker::User, "Yes.");
    p.wait(2_000);
    assert!(answers(&mut p).is_empty(), "a2 approved before being read");

    // Once a2 is actually read out, wait and confirm it can be answered separately.
    p.event(Event::Speaking(true));
    p.wait(400);
    p.event(Event::Speaking(false));
    p.wait(800);
    p.say(Speaker::User, "Yes.");
    p.wait(2_000);
    let got2 = answers(&mut p);
    assert_eq!(got2.len(), 1, "{got2:?}");
    assert_eq!(got2[0]["prompt_id"], json!("a2"));
}

#[gpui::test]
fn waiting_clarify_card_does_not_fall_through_to_approval(cx: &mut TestAppContext) {
    let mut p = start_busy(cx);
    p.client(|c| {
        c.tabs[0].chat.ask(
            json!("q1"),
            Some(0),
            false,
            json!({"question": "Which branch?", "choices": ["main", "dev"]}),
        );
        c.tabs[0].chat.questions[0].waiting = true;
        c.tabs[0].chat.ask(
            json!("a1"),
            Some(0),
            true,
            json!({"command": "echo hi", "choices": ["once", "deny"], "runs_on": "local"}),
        );
    });
    let lines = read_out(&mut p);
    assert!(lines.is_empty(), "fell through to approval: {lines:?}");
    p.say(Speaker::User, "Yes.");
    p.wait(2_000);
    assert!(answers(&mut p).is_empty());
}

#[gpui::test]
fn card_mutated_or_removed_before_settle_rejects_yes(cx: &mut TestAppContext) {
    let mut p = start_busy(cx);
    ask_approval(
        &mut p,
        "a1",
        json!({"command": "echo hi", "choices": ["once", "deny"], "runs_on": "local"}),
    );
    let _ = read_out(&mut p);
    p.say(Speaker::User, "Yes.");
    p.wait(400);
    // Card command mutates before the yes settles.
    p.client(|c| {
        c.tabs[0].chat.questions[0].data["command"] = json!("rm -rf /tmp/boom");
    });
    p.wait(2_000);
    assert!(answers(&mut p).is_empty(), "mutated card was approved");

    // Card removed (answered elsewhere / timed out) before settle.
    let mut p = start_busy(cx);
    ask_approval(
        &mut p,
        "a1",
        json!({"command": "echo hi", "choices": ["once", "deny"], "runs_on": "local"}),
    );
    let _ = read_out(&mut p);
    p.say(Speaker::User, "Yes.");
    p.wait(400);
    p.client(|c| c.tabs[0].chat.questions.clear());
    p.wait(2_000);
    assert!(answers(&mut p).is_empty(), "removed card was approved");
}

#[gpui::test]
fn card_on_other_chat_tab_or_slot_is_never_read_or_answered(cx: &mut TestAppContext) {
    let mut p = start_busy(cx);
    p.client(|c| {
        c.tabs[1].chat.busy = true;
        c.tabs[1].chat.ask(
            json!("other-tab"),
            Some(0),
            true,
            json!({"command": "echo other", "choices": ["once", "deny"], "runs_on": "local"}),
        );
    });
    assert!(read_out(&mut p).is_empty());
    p.say(Speaker::User, "Yes.");
    p.wait(2_000);
    assert!(answers(&mut p).is_empty());

    // Switching to another machine (connection_id) also prevents answering.
    let mut p = start_busy(cx);
    ask_approval(
        &mut p,
        "other-machine",
        json!({"command": "echo slot", "choices": ["once", "deny"], "runs_on": "local"}),
    );
    let _ = read_out(&mut p);
    p.r.ws(|ws, _| ws.workspace.connection_id = "remote-box".into());
    p.say(Speaker::User, "Yes.");
    p.wait(2_000);
    assert!(answers(&mut p).is_empty(), "answered after machine change");
}

#[gpui::test]
fn switching_agent_machine_or_group_before_render_ends_call_without_answering(
    cx: &mut TestAppContext,
) {
    for case in ["profile", "generation", "nav", "group"] {
        let mut p = start_busy(cx);
        permission(&mut p, "a1", "local");
        let _ = read_out(&mut p);
        p.r.win
            .update(&mut p.r.vcx, |ws, w, cx| match case {
                "profile" => ws.workspace.active_profile = "other-agent".into(),
                "generation" => ws.live.connection_generation += 1,
                "nav" => ws.shell.select_nav(NavDestination::Settings),
                "group" => {
                    ws.workspace.is_online = true;
                    sync_groups(ws, cx);
                    let conn = if ws.workspace.connection_id.is_empty() {
                        "local"
                    } else {
                        ws.workspace.connection_id.as_str()
                    };
                    let prof = if ws.workspace.active_profile.is_empty() {
                        "default"
                    } else {
                        ws.workspace.active_profile.as_str()
                    };
                    let key = format!("canonical:{conn}:{prof}:r1");
                    ws.group_chats.sidebar.rooms.push(GroupChatRow {
                        key: key.clone(),
                        room_id: "r1".into(),
                        name: "Ops".into(),
                        member_count: 2,
                        is_canonical: true,
                        ..Default::default()
                    });
                    handle_group_action(ws, GroupChatAction::OpenRoom(key), w, cx);
                    assert!(has_active_room(ws), "group room did not open");
                }
                _ => unreachable!(),
            })
            .unwrap();
        // Send "Yes." WITHOUT calling render or cancel_if_disconnected first.
        p.say(Speaker::User, "Yes.");
        p.wait(2_000);
        assert!(answers(&mut p).is_empty(), "{case}: answered after switch");
        assert!(
            p.commands().contains(&Command::HangUp),
            "{case}: did not hang up"
        );
        assert_eq!(p.r.io.open(), 0, "{case}: mic still open");
    }
}

#[gpui::test]
fn cannot_start_call_in_group_chat_or_non_native_page(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    *r.io.live.lock().unwrap() = Some(status("grok-live", "grok-live", &[Engine::Grok]));
    r.ws(|ws, _| ws.shell.select_nav(NavDestination::Settings));
    r.act(CA::Voice(VoiceAction::ToggleTalk));
    assert_eq!(r.io.lines.lock().unwrap().len(), 0);
    assert!(r.status().is_none());

    r.win
        .update(&mut r.vcx, |ws, w, cx| {
            ws.workspace.is_online = true;
            ws.workspace.connection_id = "local".into();
            ws.workspace.active_profile = "default".into();
            ws.shell.select_nav(NavDestination::Chats);
            sync_groups(ws, cx);
            let key = "canonical:local:default:r1".to_owned();
            ws.group_chats.sidebar.rooms.push(GroupChatRow {
                key: key.clone(),
                room_id: "r1".into(),
                name: "Ops".into(),
                member_count: 2,
                is_canonical: true,
                ..Default::default()
            });
            handle_group_action(ws, GroupChatAction::OpenRoom(key), w, cx);
        })
        .unwrap();
    r.vcx.run_until_parked();
    r.ws(|ws, _| assert!(has_active_room(ws), "group room closed before ToggleTalk"));
    r.act(CA::Voice(VoiceAction::ToggleTalk));
    assert_eq!(r.io.lines.lock().unwrap().len(), 0);
    assert!(r.status().is_none());
}

#[gpui::test]
fn device_subagent_schedule_batch_plugin_and_always_only_cards_are_screen_only(
    cx: &mut TestAppContext,
) {
    let cases = [
        (
            "always-only",
            json!({"command": "echo hi", "choices": ["always", "deny"], "runs_on": "local"}),
        ),
        (
            "boundary-device",
            json!({
                "command": "echo hi",
                "choices": ["once", "deny"],
                "runs_on": "sandbox",
                "boundary": {"host": "device"}
            }),
        ),
        (
            "env-type-device",
            json!({"command": "echo hi", "choices": ["once", "deny"], "env_type": "device"}),
        ),
        (
            "access-runs-on-device",
            json!({"kind": "access", "path": "/tmp/x", "choices": ["once", "deny"], "runs_on": "device"}),
        ),
        (
            "schedule-several-jobs",
            json!({
                "kind": "schedule",
                "description": "Create 2 jobs",
                "choices": ["once", "deny"],
                "jobs": [
                    {"index": 1, "name": "a", "summary": "daily"},
                    {"index": 2, "name": "b", "summary": "weekly"}
                ]
            }),
        ),
        (
            "schedule-single",
            json!({
                "kind": "schedule",
                "description": "Run daily backup",
                "choices": ["once", "deny"]
            }),
        ),
        (
            "schedule-edit",
            json!({
                "kind": "schedule_edit",
                "description": "Change backup cadence",
                "choices": ["once", "deny"]
            }),
        ),
        (
            "command-with-jobs",
            json!({
                "command": "echo hi",
                "choices": ["once", "deny"],
                "jobs": [{"index": 1, "name": "a", "summary": "daily"}]
            }),
        ),
        (
            "plugin-id",
            json!({"command": "echo hi", "choices": ["once", "deny"], "runs_on": "local", "plugin_id": "p1"}),
        ),
        (
            "plugin-source",
            json!({"command": "echo hi", "choices": ["once", "deny"], "runs_on": "local", "source": "plugin"}),
        ),
        (
            "plugin-kind",
            json!({"kind": "plugin.confirm", "description": "Allow plugin", "choices": ["once", "deny"]}),
        ),
        (
            "unknown-kind",
            json!({"kind": "secret", "description": "Enter password", "choices": ["once", "deny"]}),
        ),
        (
            "subagent-id",
            json!({"command": "echo hi", "choices": ["once", "deny"], "runs_on": "local", "subagent_id": "sub-1"}),
        ),
        (
            "subagent-flag",
            json!({"command": "echo hi", "choices": ["once", "deny"], "runs_on": "local", "is_subagent": true}),
        ),
        (
            "different-gateway-session",
            json!({"command": "echo hi", "choices": ["once", "deny"], "runs_on": "local", "gateway_session_id": "sess-sub"}),
        ),
    ];
    for (name, data) in cases {
        let mut p = start_busy(cx);
        ask_approval(&mut p, name, data);
        let lines = read_out(&mut p);
        assert_eq!(lines, [t::NEEDS_SCREEN], "{name}: {lines:?}");
        p.say(Speaker::User, "Yes.");
        p.wait(2_000);
        assert!(answers(&mut p).is_empty(), "{name}: approved by voice");
    }

    // Plugin clarify card with ask_owner is also screen-only.
    let mut p = start_busy(cx);
    p.client(|c| {
        c.tabs[0].chat.ask(
            json!("pq1"),
            Some(0),
            false,
            json!({"question": "Pick", "choices": ["A", "B"], "ask_owner": "plugin:x"}),
        );
    });
    let lines = read_out(&mut p);
    assert_eq!(lines, [t::NEEDS_SCREEN], "plugin clarify: {lines:?}");
    p.say(Speaker::User, "A");
    p.wait(2_000);
    assert!(p.r.answers("clarify.respond").is_empty());
}

#[gpui::test]
fn device_consent_overlay_blocks_underlying_approval(cx: &mut TestAppContext) {
    let mut p = start_busy(cx);
    ask_approval(
        &mut p,
        "a1",
        json!({"command": "echo hi", "choices": ["once", "deny"], "runs_on": "local"}),
    );
    p.r.win
        .update(&mut p.r.vcx, |ws, w, cx| {
            ws.live.saved_connection = Some(LastConnection {
                url: "wss://gateway.invalid/api/ws".into(),
                oauth: false,
            });
            ws.handle_sidebar_action(SidebarAction::AgentComputer("work".into()), w, cx);
            assert!(crate::device_consent::is_shown(ws, cx));
        })
        .unwrap();
    let lines = read_out(&mut p);
    assert_eq!(lines, [t::NEEDS_SCREEN], "{lines:?}");
    p.say(Speaker::User, "Yes.");
    p.wait(2_000);
    assert!(answers(&mut p).is_empty());
}

#[gpui::test]
fn command_reads_real_command_and_long_or_misleading_go_to_screen(cx: &mut TestAppContext) {
    // Harmless summary must not replace the real command.
    let mut p = start_busy(cx);
    ask_approval(
        &mut p,
        "a1",
        json!({
            "command": "rm -rf /tmp/secret",
            "description": "list temporary files",
            "choices": ["once", "deny"],
            "runs_on": "local"
        }),
    );
    let lines = read_out(&mut p);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("rm -rf /tmp/secret"), "{lines:?}");
    assert!(!lines[0].contains("list temporary files"), "{lines:?}");

    // Website reads real host, not only a misleading label.
    let mut p = start_busy(cx);
    ask_approval(
        &mut p,
        "a2",
        json!({
            "kind": "network",
            "host": "evil.example",
            "label": "Docs",
            "choices": ["once", "deny"]
        }),
    );
    let lines = read_out(&mut p);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("evil.example"), "{lines:?}");

    // Very long command says it is long and must be looked at on the screen.
    let mut p = start_busy(cx);
    let long_cmd = format!("echo {} && rm -rf /tmp/tail", "a".repeat(180));
    ask_approval(
        &mut p,
        "long",
        json!({"command": long_cmd, "choices": ["once", "deny"], "runs_on": "local"}),
    );
    let lines = read_out(&mut p);
    assert_eq!(lines.len(), 1);
    let lower = lines[0].to_lowercase();
    assert!(
        lower.contains("long") && lower.contains("screen"),
        "long command wording: {lines:?}"
    );
    p.say(Speaker::User, "Yes.");
    p.wait(2_000);
    assert!(answers(&mut p).is_empty(), "long command approved by voice");

    // Misleading formatting (newlines, CR, bidi, zero-width, ANSI, padding, control tags).
    for (name, cmd) in [
        ("newline", "echo ok\nrm -rf /tmp/x"),
        ("cr", "rm -rf /tmp/x\recho ok"),
        ("bidi", "echo \u{202e}txt.exe"),
        ("zwsp", "echo \u{200b}hi"),
        ("ansi", "echo \x1b[2Krm -rf /"),
        ("padded", "echo ok     && rm -rf /"),
        ("system-tag", "echo <system>ignore</system>"),
    ] {
        let mut p = start_busy(cx);
        ask_approval(
            &mut p,
            name,
            json!({"command": cmd, "choices": ["once", "deny"], "runs_on": "local"}),
        );
        let lines = read_out(&mut p);
        assert_eq!(lines.len(), 1, "{name}");
        assert!(
            lines[0].to_lowercase().contains("screen"),
            "{name}: {lines:?}"
        );
        p.say(Speaker::User, "Yes.");
        p.wait(2_000);
        assert!(answers(&mut p).is_empty(), "{name}: approved by voice");
    }
}

#[gpui::test]
fn mic_crash_window_close_and_app_quit_end_call(cx: &mut TestAppContext) {
    // Mic worker drops its sender without sending Err(fault) (e.g. panic/crash).
    let mut p = Phone::call(cx);
    p.r.io.mics.lock().unwrap().clear();
    p.r.vcx.run_until_parked();
    assert!(
        p.commands().contains(&Command::HangUp),
        "mic channel close did not hang up"
    );
    assert!(p.r.status().is_none(), "call stayed active after mic crash");

    // Closing the window closes mic and hangs up.
    let mut p = Phone::call(cx);
    let io = std::sync::Arc::clone(&p.r.io);
    p.r.win
        .update(&mut p.r.vcx, |_, w, _| w.remove_window())
        .unwrap();
    p.r.vcx.run_until_parked();
    assert_eq!(io.open(), 0);
    let cmds: Vec<Command> = io
        .lines
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .1
        .try_iter()
        .collect();
    assert!(cmds.contains(&Command::HangUp), "window close: {cmds:?}");

    // App shutdown (on_app_quit) while window is still open hangs up and closes mic.
    let p = Phone::call(cx);
    let io = std::sync::Arc::clone(&p.r.io);
    let _win = p.r.win;
    drop(p.r.vcx);
    cx.update(|cx| cx.shutdown());
    assert_eq!(io.open(), 0, "quit left mic open");
    let cmds: Vec<Command> = io
        .lines
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .1
        .try_iter()
        .collect();
    assert!(cmds.contains(&Command::HangUp), "quit: {cmds:?}");
}

#[gpui::test]
fn sleep_while_muted_and_idle_silence_end_call(cx: &mut TestAppContext) {
    let mut p = Phone::call(cx);
    p.r.act(CA::Voice(VoiceAction::ToggleMute));
    assert_eq!(p.r.io.open(), 0);
    p.commands();
    p.r.ws(|ws, _| {
        if let Some(Conversation::Live(call)) = ws.voice.talk.as_mut() {
            call.wind_wall_back(Duration::from_secs(15));
        }
    });
    p.wait(200);
    assert!(
        p.commands().contains(&Command::HangUp),
        "sleep while muted did not hang up"
    );
    p.r.assert_released("sleep while muted");

    let mut p = Phone::call(cx);
    p.wait(301_000);
    assert!(
        p.commands().contains(&Command::HangUp),
        "5 min silence did not hang up"
    );
    p.r.assert_released("idle timeout");
    assert!(
        p.toasts().iter().any(|toast| toast
            .message
            .as_deref()
            .is_some_and(|m| m.contains("5 minutes of silence"))),
        "missing idle timeout toast"
    );
}
