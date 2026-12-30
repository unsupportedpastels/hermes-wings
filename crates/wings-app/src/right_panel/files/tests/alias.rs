//! Files tool when the chat's folder has a second name (symlink or Windows 8.3 short name).

use serde_json::json;

use super::*;

#[cfg(unix)]
fn resolve_links(gateway: &Gateway) {
    use crate::right_panel::test_gateway::route;
    gateway.answer(|r| {
        if !r.path.starts_with("/api/fs/") && r.path != "/api/git/status" {
            return None;
        }
        let mut at = std::path::Path::new(r.query.get("path")?);
        let mut tail = Vec::new();
        let real = loop {
            if let Ok(real) = at.canonicalize() {
                break real;
            }
            tail.push(at.file_name()?);
            at = at.parent()?;
        };
        let real = tail.iter().rev().fold(real, |dir, name| dir.join(name));
        let mut same = r.clone();
        same.query.insert("path".into(), real.to_str()?.to_owned());
        Some(route(&same))
    });
}

#[cfg(unix)]
fn pass(win: &Win, vcx: &mut Vcx, seconds: u64) {
    for _ in 0..seconds {
        vcx.background_executor
            .advance_clock(std::time::Duration::from_secs(1));
        vcx.run_until_parked();
        settle(win, vcx);
    }
}

#[cfg(unix)]
fn tool_write(win: &Win, vcx: &mut Vcx, path: &str) {
    use crate::globals::ProtocolClientGlobal;
    use gpui::BorrowAppContext;
    act(win, vcx, |_, _, cx| {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.tabs[0].chat.receive(&json!({
                "type": "tool.complete",
                "payload": { "name": "write_file", "args": { "path": path } },
            }));
        });
        cx.notify();
    });
}

#[cfg(unix)]
#[gpui::test]
fn linked_folder_lists_expands_opens_and_refreshes_on_write(cx: &mut TestAppContext) {
    use crate::globals::ProtocolClientGlobal;
    use gpui::BorrowAppContext;

    let (gateway, dir, place) = (Gateway::start(), Dir::new(), Dir::new());
    dir.write("sub/kept.txt", "before\n");
    dir.write("sub/child/inner.txt", "inside\n");
    dir.write("sub/.gitignore", "*.log\n");
    dir.write("sub/skip.log", "ignored\n");
    dir.commit_all();
    dir.write("sub/kept.txt", "edited\n");

    let short = place.path("SHORT~1");
    std::os::unix::fs::symlink(dir.path("sub"), &short).unwrap();
    resolve_links(&gateway);

    let (win, mut vcx) = open_window(cx, &gateway, &short);
    act(&win, &mut vcx, |ws, w, cx| {
        ws.workspace.connection_id = "far".into();
        ws.workspace.sidebar.cloud_connections.insert("far".into());
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            let chat = &mut g.0.tabs[0].chat;
            (chat.id, chat.stored) = ("rt1".into(), "s1".into());
            chat.cwd = Some(short.clone());
        });
        open(ws, Tool::Files, w, cx);
    });
    wait(&win, &mut vcx, "linked root listing", |ws| {
        let files = &state(ws).files;
        files.listings.contains_key(&short) && !files.loading_changes
    });
    settle(&win, &mut vcx);

    act(&win, &mut vcx, |ws, _, _| {
        let files = &state(ws).files;
        assert_eq!(files.names(), ["child", ".gitignore", "kept.txt"]);
        for row in files.rows() {
            assert_eq!(row.entry.path, api::join(&short, &row.entry.name));
        }
        assert_eq!(
            files.changes.get(&api::join(&short, "kept.txt")).copied(),
            Some(ChangeKind::Modified)
        );
    });

    // Expand subfolder: request and child path stay anchored under `short`.
    gateway.forget();
    act(&win, &mut vcx, |ws, _, cx| {
        let child = entry(ws, "child");
        activate(ws, &child, cx);
    });
    settle(&win, &mut vcx);
    let listed: Vec<String> = gateway
        .seen("/api/fs/list")
        .into_iter()
        .map(|r| r.query["path"].clone())
        .collect();
    assert_eq!(listed, [api::join(&short, "child")]);
    let inner_path = act(&win, &mut vcx, |ws, _, _| entry(ws, "inner.txt").path);
    assert_eq!(inner_path, format!("{short}/child/inner.txt"));

    // Open a file: sends the consistent path and reads its real text.
    gateway.forget();
    act(&win, &mut vcx, |ws, _, cx| {
        let inner = entry(ws, "inner.txt");
        activate(ws, &inner, cx);
    });
    settle(&win, &mut vcx);
    assert_eq!(
        gateway.seen("/api/fs/read-text")[0].query["path"],
        format!("{short}/child/inner.txt")
    );
    let text = act(&win, &mut vcx, |ws, _, _| {
        match &state(ws).files.preview.as_ref().expect("preview").content {
            preview::Content::Text { doc, .. } => doc.text().to_owned(),
            _ => panic!("expected text preview"),
        }
    });
    assert_eq!(text, "inside\n");

    // Refresh after a write named through the link, and after a write named by the real path.
    act(&win, &mut vcx, |ws, _, cx| close_preview(ws, cx));
    pass(&win, &mut vcx, 2);
    gateway.forget();
    dir.write("sub/child/via_link.txt", "1\n");
    tool_write(&win, &mut vcx, &format!("{short}/child/via_link.txt"));
    pass(&win, &mut vcx, 2);
    assert!(act(&win, &mut vcx, |ws, _, _| {
        state(ws).files.names().contains(&"via_link.txt".to_owned())
    }));
    let link_lists: Vec<String> = gateway
        .seen("/api/fs/list")
        .into_iter()
        .map(|r| r.query["path"].clone())
        .collect();
    assert_eq!(link_lists, [format!("{short}/child")]);

    gateway.forget();
    dir.write("sub/via_real.txt", "2\n");
    tool_write(&win, &mut vcx, &dir.path("sub/via_real.txt"));
    pass(&win, &mut vcx, 2);
    assert!(act(&win, &mut vcx, |ws, _, _| {
        state(ws).files.names().contains(&"via_real.txt".to_owned())
    }));
    let real_lists: Vec<String> = gateway
        .seen("/api/fs/list")
        .into_iter()
        .map(|r| r.query["path"].clone())
        .collect();
    assert_eq!(real_lists, [short]);
}

#[test]
fn second_name_listings_accept_single_resolved_parent_and_reject_escapes() {
    let gateway = Gateway::start();
    let target = gateway.target();
    let answer = |rows: Vec<(&'static str, String)>| {
        gateway.answer(move |r| {
            (r.path == "/api/fs/list").then(|| {
                let entries: Vec<_> = rows
                    .iter()
                    .map(|(n, p)| json!({ "name": n, "path": p, "isDirectory": false }))
                    .collect();
                (200, json!({ "entries": entries }))
            })
        });
    };

    // Windows 8.3 short name: all entries share one resolved long parent, anchored under asked dir.
    let win_short = r"C:\Work\RUNNER~1\proj";
    answer(vec![
        ("kept.txt", r"C:\Work\longname\proj\kept.txt".into()),
        ("notes.md", r"c:\work\longname\proj\notes.md".into()),
    ]);
    let got = api::list_dir(
        &target,
        win_short,
        win_short,
        true,
        &mut IgnoreCache::default(),
    )
    .expect("windows short-name listing");
    let pairs: Vec<_> = got.into_iter().map(|e| (e.name, e.path)).collect();
    assert_eq!(
        pairs,
        vec![
            ("kept.txt".into(), r"C:\Work\RUNNER~1\proj\kept.txt".into()),
            ("notes.md".into(), r"C:\Work\RUNNER~1\proj\notes.md".into()),
        ]
    );

    let root = "/place/SHORT~1";
    let list = || {
        api::list_dir(&target, root, root, true, &mut IgnoreCache::default())
            .expect("listing")
            .into_iter()
            .map(|e| (e.name, e.path))
            .collect::<Vec<_>>()
    };

    // Conflicting foreign parents when none matches `root` fail closed.
    answer(vec![
        ("kept.txt", "/dir/sub/kept.txt".into()),
        ("passwd", "/etc/passwd".into()),
    ]);
    assert!(list().is_empty());

    // Name/path mismatch, empty name, NUL, and dot-dot entries are dropped without discarding
    // valid siblings (including control-char filenames like macOS `Icon\r` or `a\nb.txt`).
    answer(vec![
        ("kept.txt", "/dir/sub/kept.txt".into()),
        ("Icon\r", "/dir/sub/Icon\r".into()),
        ("a\nb.txt", "/dir/sub/a\nb.txt".into()),
        ("", "/dir/sub".into()),
        ("liar", "/dir/sub/other".into()),
        ("up", "/dir/sub/../up".into()),
        ("a/b", "/dir/sub/a/b".into()),
        ("a\0b", "/dir/sub/a\0b".into()),
        ("..", "/dir/sub/..".into()),
        ("..\n", "/dir/sub/..\n".into()),
        (".\r", "/dir/sub/.\r".into()),
    ]);
    assert_eq!(
        list(),
        vec![
            ("kept.txt".into(), format!("{root}/kept.txt")),
            ("Icon\r".into(), format!("{root}/Icon\r")),
            ("a\nb.txt".into(), format!("{root}/a\nb.txt")),
        ]
    );

    // Strict descendant or strict ancestor alone cannot pose as a resolved alias of `root`.
    answer(vec![("deep", format!("{root}/a/deep"))]);
    assert!(list().is_empty());
    answer(vec![("parent", "/place/parent".into())]);
    assert!(list().is_empty());

    // When a direct child of `root` is present, foreign paths and the empty folder-self row drop.
    answer(vec![
        ("", root.into()),
        ("ok", format!("{root}/ok")),
        ("Icon\r", format!("{root}/Icon\r")),
        ("passwd", "/etc/passwd".into()),
    ]);
    assert_eq!(
        list(),
        vec![
            ("ok".into(), format!("{root}/ok")),
            ("Icon\r".into(), format!("{root}/Icon\r")),
        ]
    );

    // Even a single foreign-parent entry is never placed at a path outside `root`.
    answer(vec![("only", "/etc/only".into())]);
    for (_, path) in list() {
        assert!(api::relative_to(root, &path).is_some(), "escaped: {path}");
    }
}

#[cfg(unix)]
#[gpui::test]
fn control_char_names_list_open_and_stay_one_line_plain_and_linked(cx: &mut TestAppContext) {
    let icon = "Icon\r";
    let nl = "a\nb.txt";
    for linked in [false, true] {
        let (gateway, dir, place) = (Gateway::start(), Dir::new(), Dir::new());
        dir.write("sub/plain.txt", "ok\n");
        dir.write(&format!("sub/{icon}"), "mac-icon\n");
        dir.write(&format!("sub/{nl}"), "two-lines\n");
        let root = if linked {
            let short = place.path("SHORT~1");
            std::os::unix::fs::symlink(dir.path("sub"), &short).unwrap();
            resolve_links(&gateway);
            short
        } else {
            dir.path("sub")
        };

        let (win, mut vcx) = open_window(cx, &gateway, &root);
        act(&win, &mut vcx, |ws, w, cx| open(ws, Tool::Files, w, cx));
        wait(&win, &mut vcx, "control-char listing", |ws| {
            state(ws).files.listings.contains_key(&root)
        });
        settle(&win, &mut vcx);

        let mut names = act(&win, &mut vcx, |ws, _, _| state(ws).files.names());
        names.sort();
        let mut want = vec![icon.to_owned(), nl.to_owned(), "plain.txt".to_owned()];
        want.sort();
        assert_eq!(names, want, "linked={linked}");

        act(&win, &mut vcx, |ws, _, _| {
            assert_eq!(entry(ws, icon).label(), "Icon\u{fffd}");
            assert_eq!(entry(ws, nl).label(), "a\u{fffd}b.txt");
        });
        let plain_h = vcx
            .debug_bounds("file-row-plain.txt")
            .expect("plain row")
            .size
            .height;
        assert_eq!(
            vcx.debug_bounds("file-row-Icon\r")
                .expect("icon row")
                .size
                .height,
            plain_h,
            "linked={linked}"
        );
        assert_eq!(
            vcx.debug_bounds("file-row-a\nb.txt")
                .expect("nl row")
                .size
                .height,
            plain_h,
            "linked={linked}"
        );
        assert_eq!(plain_h, wings_ui::scale::px(28.0));

        for (name, body) in [(icon, "mac-icon\n"), (nl, "two-lines\n")] {
            gateway.forget();
            act(&win, &mut vcx, |ws, _, cx| {
                let target = entry(ws, name);
                assert_eq!(target.path, format!("{root}/{name}"));
                activate(ws, &target, cx);
            });
            settle(&win, &mut vcx);
            assert_eq!(
                gateway.seen("/api/fs/read-text")[0].query["path"],
                format!("{root}/{name}"),
                "linked={linked}"
            );
            let text = act(&win, &mut vcx, |ws, _, _| {
                match &state(ws).files.preview.as_ref().expect("preview").content {
                    preview::Content::Text { doc, .. } => doc.text().to_owned(),
                    _ => panic!("expected text preview"),
                }
            });
            assert_eq!(text, body, "linked={linked}");
            act(&win, &mut vcx, |ws, _, cx| close_preview(ws, cx));
        }
    }
}

#[cfg(unix)]
#[test]
fn linked_subfolder_in_normal_project_anchors_entries_and_rejects_ancestor_cycle() {
    let (gateway, proj, ext) = (Gateway::start(), Dir::new(), Dir::new());
    proj.write("top.txt", "top\n");
    ext.write("inside.txt", "ext\n");
    let sublink = proj.path("sublink");
    let cycle = proj.path("cycle");
    std::os::unix::fs::symlink(&ext.0, &sublink).unwrap();
    std::os::unix::fs::symlink(&proj.0, &cycle).unwrap();
    resolve_links(&gateway);

    let target = gateway.target();
    let got: Vec<_> = api::list_dir(
        &target,
        &proj.str(),
        &sublink,
        true,
        &mut IgnoreCache::default(),
    )
    .expect("linked subfolder listing")
    .into_iter()
    .map(|e| (e.name, e.path))
    .collect();
    assert_eq!(
        got,
        vec![("inside.txt".into(), format!("{sublink}/inside.txt"))]
    );

    let looped = api::list_dir(
        &target,
        &proj.str(),
        &cycle,
        true,
        &mut IgnoreCache::default(),
    )
    .expect("cycle listing");
    assert!(looped.is_empty());
}
