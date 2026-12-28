use super::*;
use crate::status_stack::status_menu::step_choice;

fn strip() -> GitStrip {
    GitStrip {
        path: "/home/alice/src/wings".into(),
        branch: Some("feat".into()),
        default_branch: Some("main".into()),
        worktrees: vec![crate::model::GitWorktree {
            path: "/home/alice/src/wings-fix".into(),
            branch: "fix".into(),
        }],
        ..GitStrip::default()
    }
}

fn actions(items: &[MenuItem]) -> Vec<StatusAction> {
    items
        .iter()
        .filter_map(|item| match item {
            MenuItem::Action {
                action: ComposerAction::Status(action),
                ..
            } => Some(action.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn branch_menu_lists_desktops_choices() {
    let new = |base: &str| StatusAction::NewWorktree {
        base: Some(base.into()),
    };
    let start = StatusAction::NewWorktree { base: None };
    let open = StatusAction::OpenWorktree("/home/alice/src/wings-fix".into());
    let want = vec![
        new("feat"),
        new("main"),
        StatusAction::SwitchBranch("main".into()),
        open.clone(),
        start.clone(),
        StatusAction::ConvertBranch,
    ];
    assert_eq!(actions(&branch_menu(&strip())), want);

    let on_trunk = GitStrip {
        branch: Some("main".into()),
        ..strip()
    };
    let got = actions(&branch_menu(&on_trunk));
    assert_eq!(got[..2], [new("main"), open.clone()]);
    let detached = GitStrip {
        detached: true,
        default_branch: None,
        ..strip()
    };
    assert_eq!(actions(&branch_menu(&detached))[..2], [start, open]);
}

#[test]
fn arrow_keys_skip_headings_and_wrap() {
    let items = branch_menu(&strip());
    let first = step_choice(&items, None, 1);
    assert_eq!(first, Some(1));
    let last = step_choice(&items, first, -1);
    assert_eq!(last, Some(items.len() - 1));
    assert_eq!(step_choice(&items, last, 1), first);
    assert_eq!(step_choice(&[MenuItem::Separator], None, 1), None);
}

#[test]
fn paths_shorten_only_the_users_own_home() {
    for (raw, want) in [
        ("/home/alice/src/wings/", "~/src/wings"),
        ("/Users/alice", "~"),
        ("C:\\Users\\alice\\src", "~/src"),
        ("/srv/home/alice", "/srv/home/alice"),
        ("/home/", "/home"),
        ("/", "/"),
    ] {
        assert_eq!(display_path(raw), want, "{raw}");
    }
}

#[test]
fn git_data_decides_whether_the_strip_shows_and_what_it_names() {
    let mut state = ComposerState {
        branch_label: Some("old".into()),
        ..Default::default()
    };
    assert_eq!(active_branch_label(&state), Some("old"));
    state.status_ui.git = GitInfo::Repo(strip());
    assert_eq!(active_branch_label(&state), Some("feat"));
    state.status_ui.git = GitInfo::Repo(GitStrip {
        detached: true,
        ..strip()
    });
    let detached = Some(s::STATUS_STACK_CODING_DETACHED);
    assert_eq!(active_branch_label(&state), detached);
    state.status_ui.git = GitInfo::NotRepo;
    assert!(!has_context_header(&state));
}
