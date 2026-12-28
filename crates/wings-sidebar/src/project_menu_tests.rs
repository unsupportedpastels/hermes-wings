use super::*;
use crate::model::{ContextSubmenu, ProjectOwner, SidebarContextMenu, action_handler};
use gpui::Keystroke;

fn key(spec: &'static str, ch: Option<&str>) -> KeyDownEvent {
    let mut keystroke = Keystroke::parse(spec).expect("valid keystroke");
    keystroke.key_char = ch.map(str::to_owned);
    KeyDownEvent {
        keystroke,
        is_held: false,
        prefer_character_input: false,
    }
}

fn target(id: &str) -> ProjectTarget {
    ProjectTarget {
        owner: None,
        id: id.into(),
    }
}

#[test]
fn open_and_dismiss_project_menu_are_exclusive_with_sibling_menus() {
    let mut state = SidebarState {
        context_menu: Some(SidebarContextMenu {
            session_id: "s-1".into(),
            pinned: false,
            archived: false,
            anchor: point(px(10.0), px(20.0)),
        }),
        active_submenu: Some(ContextSubmenu::MoveToProject),
        ..SidebarState::default()
    };
    state.filter.menu_open = true;

    assert!(state.apply(SidebarAction::OpenProjectMenu("p_1a2b3c4d".into())));
    assert_eq!(state.project_menu.as_deref(), Some("p_1a2b3c4d"));
    assert!(state.context_menu.is_none());
    assert!(state.active_submenu.is_none());
    assert!(!state.filter.menu_open);

    assert!(!state.apply(SidebarAction::OpenProjectMenu("p_1a2b3c4d".into())));
    assert!(state.dismiss_context_menu());
    assert!(state.project_menu.is_none());
    assert!(!state.dismiss_context_menu());

    assert!(state.apply(SidebarAction::OpenProjectMenu("p_2".into())));
    assert!(state.apply(SidebarAction::OpenContextMenu {
        session_id: "s-2".into(),
        pinned: false,
        anchor: point(px(4.0), px(8.0)),
    }));
    assert!(state.project_menu.is_none());
    assert!(state.context_menu.is_some());

    for action in [
        SidebarAction::Project(ProjectAction::OpenCreate {
            owner: ProjectOwner::default(),
            move_session: None,
        }),
        SidebarAction::Project(ProjectAction::Rename {
            target: target("p_2"),
            name: "Renamed".into(),
        }),
        SidebarAction::Project(ProjectAction::Delete(target("p_2"))),
    ] {
        assert!(state.apply(SidebarAction::OpenProjectMenu("p_2".into())));
        assert!(state.apply(action));
        assert!(state.project_menu.is_none());
    }
}

#[test]
fn editable_project_id_and_name_validation_reject_invalid_values() {
    let too_long_id = "p".repeat(MAX_PROJECT_ID_BYTES + 1);
    for bad in [
        "",
        " ",
        ".",
        "..",
        "a/../b",
        "/abs/repo",
        "a\\b",
        "p 1",
        "p\x001",
        NO_PROJECT_ID,
        &too_long_id,
    ] {
        assert!(!is_editable_project_id(bad), "expected reject for {bad:?}");
    }
    assert!(is_editable_project_id("p_deadbeef"));
    assert!(is_editable_project_id("proj-1.a"));

    let mut state = SidebarState::default();
    assert!(!state.apply(SidebarAction::OpenProjectMenu("../bad".into())));
    assert!(!state.apply(SidebarAction::OpenProjectMenu(NO_PROJECT_ID.into())));
    assert!(state.project_menu.is_none());

    assert_eq!(validate_project_name(""), None);
    assert_eq!(validate_project_name("   \t  "), None);
    assert_eq!(validate_project_name("bad\nname"), None);
    assert_eq!(validate_project_name("  Alpha  "), Some("Alpha".into()));
    let max_unicode = "é".repeat(MAX_PROJECT_NAME_CHARS);
    let over_unicode = "é".repeat(MAX_PROJECT_NAME_CHARS + 1);
    assert_eq!(validate_project_name(&max_unicode), Some(max_unicode));
    assert_eq!(validate_project_name(&over_unicode), None);
}

#[test]
fn rename_key_handler_enforces_bounds_and_submit_rules() {
    let apply = |d: &mut RenameDraft, orig: &str, ev: &KeyDownEvent| {
        apply_rename_key(d, orig, &target("p_1"), ev, || None, |_| {})
    };
    let mut draft = RenameDraft::new("Alpha");
    assert_eq!(
        apply(&mut draft, "Alpha", &key("enter", None)),
        RenameKeyOutcome::Dismiss
    );
    assert_eq!(
        apply(&mut draft, "Alpha", &key("backspace", None)),
        RenameKeyOutcome::Changed
    );
    assert_eq!(draft.as_str(), "Alph");
    assert_eq!(
        apply(&mut draft, "Alpha", &key("a", Some("a"))),
        RenameKeyOutcome::Changed
    );
    assert_eq!(
        apply(&mut draft, "Alpha", &key("2", Some("2"))),
        RenameKeyOutcome::Changed
    );
    assert_eq!(
        apply(&mut draft, "Alpha", &key("enter", None)),
        RenameKeyOutcome::Submit(SidebarAction::Project(ProjectAction::Rename {
            target: target("p_1"),
            name: "Alpha2".into(),
        }))
    );
    let mut empty = RenameDraft::new("   ");
    assert_eq!(
        apply(&mut empty, "Alpha", &key("enter", None)),
        RenameKeyOutcome::Ignored
    );
    assert_eq!(
        apply(&mut empty, "Alpha", &key("escape", None)),
        RenameKeyOutcome::Dismiss
    );
    let mut full = RenameDraft::new("x".repeat(MAX_PROJECT_NAME_CHARS));
    assert_eq!(
        apply(&mut full, "Alpha", &key("y", Some("y"))),
        RenameKeyOutcome::Ignored
    );
    assert_eq!(full.as_str().chars().count(), MAX_PROJECT_NAME_CHARS);
    // Unbound modifier key with empty clipboard is ignored rather than inserting 'v'.
    assert_eq!(
        apply(&mut draft, "Alpha", &key("ctrl-v", Some("v"))),
        RenameKeyOutcome::Ignored
    );
}

#[test]
fn menu_surfaces_and_row_attachments_build_in_both_themes_with_no_absolute() {
    let handler = action_handler(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        let project = ProjectRowModel {
            id: "p_1".into(),
            name: "Skunkworks".into(),
            path: Some("/srv/skunkworks".into()),
            ..ProjectRowModel::default()
        };
        for mode in [
            ProjectMenuMode::Actions,
            ProjectMenuMode::Appearance,
            ProjectMenuMode::Rename {
                draft: RenameDraft::default(),
            },
            ProjectMenuMode::Rename {
                draft: RenameDraft::new("Updated"),
            },
            ProjectMenuMode::ConfirmDelete,
        ] {
            let ctx = MenuBuildCtx {
                project: &project,
                place: &ProjectPlace {
                    moves: (true, false),
                    active: true,
                    ..ProjectPlace::default()
                },
                appearance_open: mode == ProjectMenuMode::Appearance,
                ui: None,
                focus: None,
                theme: &theme,
                handler: &handler,
            };
            let _ = build_project_menu_surface(&ctx, &mode).into_any_element();
        }
        for open in [false, true] {
            let _ = render_project_header(
                &project,
                0,
                SidebarStyle::Cards,
                open,
                ProjectPlace::default(),
                &theme,
                &handler,
            );
        }
        let home = ProjectRowModel {
            id: NO_PROJECT_ID.into(),
            name: "Home".into(),
            ..ProjectRowModel::default()
        };
        let _ = render_project_header(
            &home,
            1,
            SidebarStyle::Cards,
            false,
            ProjectPlace::default(),
            &theme,
            &handler,
        );
    }
    let src = include_str!("project_menu.rs");
    for line in src.lines().map(str::trim_start) {
        if line.starts_with("//") {
            continue;
        }
        assert!(!line.contains(concat!(".abso", "lute()")));
        assert!(!line.contains(concat!("wings:", "allow-absolute")));
    }
}

#[gpui::test]
fn project_menu_first_frame_does_not_shift_sibling_rows(cx: &mut gpui::TestAppContext) {
    use gpui::{Context, Pixels, Render, VisualTestContext, px, size};
    use std::cell::RefCell;

    struct Host {
        open: bool,
        sibling_ys: Rc<RefCell<Vec<Pixels>>>,
    }

    impl Render for Host {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let theme = Theme::dark();
            let handler = action_handler(|_, _, _| {});
            let project = ProjectRowModel {
                id: "p_1".into(),
                name: "Skunkworks".into(),
                path: Some("/srv/skunkworks".into()),
                ..ProjectRowModel::default()
            };
            let ys = Rc::clone(&self.sibling_ys);
            div()
                .flex()
                .flex_col()
                .w(px(280.0))
                .on_children_prepainted(move |children, _, _| {
                    if let Some(sibling) = children.get(1) {
                        ys.borrow_mut().push(sibling.origin.y);
                    }
                })
                .child(render_project_header(
                    &project,
                    0,
                    SidebarStyle::Cards,
                    self.open,
                    ProjectPlace::default(),
                    &theme,
                    &handler,
                ))
                .child(
                    div()
                        .h(px(24.0))
                        .debug_selector(|| "after-project-row".to_owned()),
                )
        }
    }

    let sibling_ys = Rc::new(RefCell::new(Vec::new()));
    let ys_ref = Rc::clone(&sibling_ys);
    let win = cx.open_window(size(px(800.0), px(600.0)), |_, _| Host {
        open: false,
        sibling_ys: ys_ref,
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    let baseline_y = *sibling_ys.borrow().last().expect("baseline sibling y");
    sibling_ys.borrow_mut().clear();

    win.update(&mut vcx, |h, _, cx| {
        h.open = true;
        cx.notify();
    })
    .expect("open project menu");
    vcx.run_until_parked();

    let observed = sibling_ys.borrow().clone();
    assert!(!observed.is_empty(), "expected at least one painted frame");
    assert!(
        observed
            .iter()
            .all(|&y| (f32::from(y) - f32::from(baseline_y)).abs() <= 0.5),
        "project menu shifted sibling row from {baseline_y:?}: observed {observed:?}"
    );
    assert!(
        vcx.debug_bounds("sidebar-project-menu").is_some(),
        "project menu should render once header bounds are measured"
    );
}
