//! Which answers an approval card draws, what it says, and the measured button geometry.
use super::*;
use crate::approval_facts_view::{boundary_facts, effect_facts, fill, runs_on_line, why_parts};
use wings_protocol::core::approval_facts::{
    ApprovalBoundary, ApprovalEffect, Availability, EffectAction, FactSource, FileScope,
    NetworkPolicy,
};

fn card() -> ApprovalCardModel {
    ApprovalCardModel::command_card("a1", "rsync -a --delete dist/ web:/srv", "recursive delete")
}

fn boundary() -> ApprovalBoundary {
    ApprovalBoundary {
        on_device: false,
        availability: Availability::Configured,
        files: FileScope::Listed {
            paths: Some(vec!["/work".into()]),
            more: 2,
        },
        files_source: FactSource::Configured,
        host_access: true,
        network: NetworkPolicy::On,
        network_source: FactSource::Verified,
    }
}

#[test]
fn the_menu_holds_only_what_is_offered_then_reject() {
    use ApprovalChoice::{Always, Deny, Session};
    let mut m = card();
    for (session, always, want) in [
        (true, true, vec![Session, Always, Deny]),
        (true, false, vec![Session, Deny]),
        (false, true, vec![Always, Deny]),
        (false, false, vec![]),
    ] {
        (m.facts.allow_session, m.facts.allow_always) = (session, always);
        assert_eq!(m.menu_choices(), want);
        assert_eq!((m.offers(Session), m.offers(Always)), (session, always));
        assert!(m.offers(Deny));
    }
    // A folder or a site has no "for this chat" answer.
    m.facts.kind = ApprovalKind::Folder;
    m.facts.allow_session = true;
    assert!(!m.offers(Session));
}

#[test]
fn always_only_asks_and_every_other_choice_names_its_card() {
    let m = card();
    let id = "a1".to_owned();
    let ask = TranscriptAction::ApprovalUi(Ua::AskAlways(id.clone()));
    assert_eq!(answer(&m, ApprovalChoice::Always), ask);
    assert_eq!(
        answer(&m, ApprovalChoice::Once),
        TranscriptAction::Approve(id.clone())
    );
    let session = TranscriptAction::ApproveSession(id.clone());
    assert_eq!(answer(&m, ApprovalChoice::Session), session);
    assert_eq!(answer(&m, ApprovalChoice::Deny), TranscriptAction::Deny(id));
}

#[test]
fn wording_is_desktops() {
    let label = |choice| choice_label(ApprovalKind::Command, choice);
    assert_eq!(label(ApprovalChoice::Once), "Run");
    assert_eq!(label(ApprovalChoice::Session), "Allow for this chat");
    assert_eq!(label(ApprovalChoice::Always), "Always allow…");
    assert_eq!(label(ApprovalChoice::Deny), "Reject");
    let text = fill("assistant.approval.alwaysDescription", "recursive delete");
    assert!(
        text.contains("recursive delete") && !text.contains('{'),
        "{text}"
    );
}

#[test]
fn a_label_that_is_no_command_gives_way_to_the_description() {
    let mut m = card();
    assert_eq!(m.details(), "rsync -a --delete dist/ web:/srv");
    m.facts.command = "<send_mail> (plugin approval rule)".into();
    assert!(m.shows_description());
    assert_eq!(m.details(), "recursive delete");
    m.facts.command = "<in.txt sort".into();
    assert!(!m.shows_description());
}

#[test]
fn a_site_never_hides_its_host_behind_a_name() {
    let mut m = card();
    m.facts.kind = ApprovalKind::Website;
    m.facts.host = "evil.example".into();
    assert_eq!(m.target(), ("evil.example", None));
    m.facts.label = Some("Weather".into());
    assert_eq!(m.target(), ("Weather", Some("evil.example")));
}

#[test]
fn where_a_command_runs_is_said_unless_it_is_the_agents_own_machine() {
    assert_eq!(runs_on_line(None), None);
    assert_eq!(runs_on_line(Some("local")), None);
    let (label, _, device) = runs_on_line(Some("device")).expect("device");
    assert_eq!((label.as_str(), device), ("Runs on your computer", true));
    let (label, ..) = runs_on_line(Some("daytona")).expect("sandbox");
    assert_eq!(label, "Runs in the agent’s cloud sandbox");
    let (label, ..) = runs_on_line(Some("podman")).expect("other");
    assert!(label.contains("podman") && !label.contains('{'), "{label}");
}

#[test]
fn boundary_lines_say_what_is_reachable_and_how_that_is_known() {
    let [_, available, files, network] = boundary_facts(&boundary());
    assert_eq!(
        (available.0, available.1.as_str()),
        ("Available", "Configured, not checked yet")
    );
    assert!(
        files.1.starts_with("/work, ") && files.1.contains('2'),
        "{}",
        files.1
    );
    assert!(files.1.ends_with("host access enabled"));
    assert_eq!(files.2, Some("configured"));
    assert_eq!((network.1.as_str(), network.2), ("On", Some("verified")));
}

#[test]
fn effect_lines_name_recipients_and_whether_it_can_be_undone() {
    let mut effect = ApprovalEffect {
        action: EffectAction::Send,
        recipients: vec!["a@b.c".into(), "d@e.f".into()],
        account: None,
        reversible: Some(false),
        unreadable: vec!["x.pdf".into()],
    };
    let (rows, undo) = effect_facts(&effect);
    assert_eq!(rows[0], ("Sends to", "a@b.c, d@e.f".to_owned()));
    assert!(rows[1].1.contains("not known until"));
    assert_eq!(rows[2], ("Not read by Hermes", "x.pdf".to_owned()));
    assert_eq!(undo, "Can’t be undone.");
    (effect.action, effect.reversible) = (EffectAction::Draft, None);
    let (_, undo) = effect_facts(&effect);
    assert!(
        undo.starts_with("Saved as a draft.") && undo.contains("can’t tell"),
        "{undo}"
    );
}

#[test]
fn rules_in_a_policy_line_are_code() {
    let parts = why_parts("Rule `git push` asks.");
    assert_eq!(
        parts,
        [("Rule ", false), ("git push", true), (" asks.", false)]
    );
}

#[test]
fn buttons_are_36_tall_and_a_busy_card_takes_no_clicks() {
    let theme = Theme::dark();
    for look in [Look::Primary, Look::Secondary, Look::Text] {
        let mut on = action_button("b".into(), "Run", look, true, false, &theme);
        assert_eq!(on.style().size.height, Some(px(36.0).into()));
        assert_eq!(on.style().text.font_size, Some(px(12.0).into()));
        assert!(on.style().mouse_cursor.is_some());
        let mut off = action_button("b".into(), "Run", look, false, true, &theme);
        assert!(off.style().mouse_cursor.is_none());
        assert_eq!(off.style().opacity, Some(theme.opacity_disabled()));
    }
}

#[gpui::test]
fn the_queue_counts_up_and_a_closed_card_takes_its_menu_with_it(cx: &mut gpui::TestAppContext) {
    let ids = |list: &[&str]| list.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
    let mut ui = ApprovalUi::default();
    assert_eq!(ui.sync_queue(&ids(&["a", "b", "c"])), (1, 3));
    ui.confirm = Some(crate::approval_state::AlwaysConfirm {
        card: ApprovalCardModel {
            id: "a".into(),
            ..card()
        },
        focus: cx.update(|cx| crate::approval_state::AlwaysFocus::new(cx)),
    });
    ui.denying = Some("a".into());
    assert_eq!(ui.sync_queue(&ids(&["b", "c"])), (2, 3));
    assert!(ui.confirm.is_none() && ui.denying.is_none());
    assert_eq!(ui.sync_queue(&ids(&["b", "c", "d"])), (2, 4));
    ui.sync_queue(&[]);
    assert_eq!(ui.sync_queue(&ids(&["e"])), (1, 1));
}

#[test]
fn a_job_is_worded_as_a_job_and_shows_its_description() {
    use ApprovalChoice::{Always, Deny, Once, Session};
    let mut m = ApprovalCardModel::command_card(
        "a1",
        "<cronjob_manage> (schedule \"Rent\")",
        "Every month: remind me of the rent",
    );
    m.facts.kind = ApprovalKind::Schedule;
    assert_eq!(m.details(), "Every month: remind me of the rent");
    assert!(m.asks_in_turn() && m.offers(Session));
    assert_eq!(
        m.menu_choices(),
        [Session, Always],
        "Deny has its own button"
    );
    let words = [Once, Session, Always, Deny].map(|c| choice_label(m.facts.kind, c));
    let want = [
        "Allow",
        "Allow for this chat",
        "Always allow new jobs…",
        "Deny",
    ];
    assert_eq!(words, want);
}

#[test]
fn activity_summary_matches_desktop_turn_command_rules() {
    let tool =
        |name: &str, status: ToolCallStatus, cmd: Option<&str>, args: Option<&str>| ToolCallItem {
            name: name.into(),
            status,
            command: cmd.map(Into::into),
            args_json: args.map(Into::into),
            ..ToolCallItem::default()
        };
    let asst = |tools: Vec<ToolCallItem>| TranscriptMessage {
        role: MessageRole::Assistant,
        tool_calls: tools,
        ..TranscriptMessage::default()
    };
    let user = || TranscriptMessage {
        role: MessageRole::User,
        ..TranscriptMessage::default()
    };

    assert_eq!(activity_summary(&[]), None);
    // Prior-turn terminal and non-activity read_file tools are ignored.
    assert_eq!(
        activity_summary(&[
            asst(vec![tool(
                "terminal",
                ToolCallStatus::Done,
                Some("ls"),
                None
            )]),
            user(),
            asst(vec![tool("read_file", ToolCallStatus::Running, None, None)]),
        ]),
        None
    );
    assert_eq!(
        activity_summary(&[asst(vec![tool(
            "terminal",
            ToolCallStatus::Running,
            Some("cargo test -p wings-app"),
            None,
        )])]),
        Some(format!(
            "Running {}",
            summarize_shell_command("cargo test -p wings-app")
        ))
    );
    assert_eq!(
        activity_summary(&[asst(vec![tool(
            "execute_code",
            ToolCallStatus::Running,
            None,
            Some(r#"{"code":"print(1)"}"#),
        )])]),
        Some(format!("Running {}", summarize_shell_command("print(1)")))
    );
    assert_eq!(
        activity_summary(&[asst(vec![tool(
            "terminal",
            ToolCallStatus::Done,
            Some("ls"),
            None
        )])]),
        Some("Ran 1 command".into())
    );
    assert_eq!(
        activity_summary(&[asst(vec![
            tool("terminal", ToolCallStatus::Done, Some("ls"), None),
            tool("execute_code", ToolCallStatus::Running, None, None),
        ])]),
        Some("Running 2 commands".into())
    );
    assert_eq!(
        activity_summary(&[asst(vec![
            tool("terminal", ToolCallStatus::Done, Some("ls"), None),
            tool("terminal", ToolCallStatus::Error, Some("false"), None),
        ])]),
        Some("Ran 2 commands, 1 tool call failed".into())
    );
}
