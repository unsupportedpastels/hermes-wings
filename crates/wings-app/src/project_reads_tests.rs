//! What the project list, a project folder and many changed chats cost, counted at a stub.

use wings_protocol::core::subagents::{SubagentProgress, SubagentStatus};
use wings_sidebar::model::SidebarAction;

use super::*;
use crate::live_client::sync::project_reads::{TreeRead, refresh_projects_tree_with};

const TREE: &str = "/api/profiles/projects/tree";
const LIST: &str = "/api/sessions";

fn project(id: &str) -> Value {
    json!({"id": id, "label": id, "path": format!("/srv/{id}"), "mergeKey": format!("/srv/{id}"),
           "isAuto": false, "sessionCount": 2})
}

fn tree(ids: &[&str]) -> Value {
    let rows: Vec<Value> = ids.iter().map(|id| project(id)).collect();
    json!({"projects": rows, "active_id": null, "errors": []})
}

fn read_tree(r: &Rig, vcx: &mut VisualTestContext, what: TreeRead) {
    r.win
        .update(vcx, |ws, w, cx| {
            let http = Some(r.http.clone());
            refresh_projects_tree_with(ws, http, "default", (what, true), w, cx);
        })
        .unwrap();
}

/// The waiting requests called `method`.
fn sent(r: &mut Rig, method: &str) -> Vec<(u64, Value)> {
    let rpcs = drain_rpcs(&mut r.rx).into_iter();
    rpcs.filter(|(_, m, _)| m == method)
        .map(|(id, _, params)| (id, params))
        .collect()
}

fn answer(vcx: &mut VisualTestContext, id: u64, result: Value) {
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id,
                result: Ok(result),
            });
        });
    });
    vcx.run_until_parked();
}

fn shown(r: &Rig, vcx: &VisualTestContext) -> Vec<String> {
    r.win
        .read_with(vcx, |ws, _| {
            let rows = &ws.workspace.sidebar.projects;
            rows.iter().map(|p| p.id.clone()).collect()
        })
        .unwrap()
}

fn load_projects(r: &mut Rig, vcx: &mut VisualTestContext, ids: &[&str]) {
    let _ = drain_rpcs(&mut r.rx);
    r.stub.route(TREE, 200, &tree(ids), Some("\"t1\""), false);
    read_tree(r, vcx, TreeRead::Full);
    let list = sent(r, "projects.list");
    let rows: Vec<Value> = ids.iter().map(|id| json!({"id": id, "name": id})).collect();
    answer(
        vcx,
        list[0].0,
        json!({"projects": rows, "active_id": ids[0]}),
    );
    wait_until(vcx, |vcx| shown(r, vcx) == ids);
}

#[gpui::test]
fn a_folder_is_read_when_it_is_open_and_one_after_another(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let ids: Vec<String> = (0..12).map(|n| format!("p{n:02}")).collect();
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    load_projects(&mut r, &mut vcx, &ids);
    let folders = |r: &mut Rig| -> Vec<(u64, String)> {
        let reads = sent(r, "projects.project_sessions").into_iter();
        reads
            .map(|(id, p)| (id, p["project_id"].as_str().unwrap().to_owned()))
            .collect()
    };
    let toggle = |r: &Rig, vcx: &mut VisualTestContext, id: &str| {
        r.win
            .update(vcx, |ws, w, cx| {
                ws.handle_sidebar_action(SidebarAction::ToggleProject(id.to_owned()), w, cx);
            })
            .unwrap();
        vcx.run_until_parked();
    };
    assert!(folders(&mut r).is_empty(), "no folder is open");
    for id in ["p03", "p05", "p09"] {
        toggle(&r, &mut vcx, id);
    }
    toggle(&r, &mut vcx, "p09");
    let reply = |id: &str| json!({"project": {"previewSessions": [list_row(id, id, false)]}});
    let first = folders(&mut r);
    assert_eq!(first.len(), 1, "one at a time: {first:?}");
    assert_eq!(first[0].1, "p03");
    answer(&mut vcx, first[0].0, reply("a"));
    let second = folders(&mut r);
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].1, "p05");
    answer(&mut vcx, second[0].0, reply("b"));
    assert!(folders(&mut r).is_empty(), "p09 was closed again");
    toggle(&r, &mut vcx, "p03");
    toggle(&r, &mut vcx, "p03");
    assert!(folders(&mut r).is_empty(), "kept while connected");
    let rows = r
        .win
        .read_with(&vcx, |ws, _| {
            let sb = &ws.workspace.sidebar;
            let open = sb.projects.iter().find(|p| p.id == "p03").unwrap();
            open.sessions.len()
        })
        .unwrap();
    assert_eq!(rows, 1);
}

#[gpui::test]
fn the_project_list_comes_over_http_in_the_order_people_know(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let _ = drain_rpcs(&mut r.rx);
    // The server sorts this list by activity.
    r.stub
        .route(TREE, 200, &tree(&["c", "a", "b"]), Some("\"t1\""), false);
    let list = |active: &str| {
        let rows: Vec<Value> = ["a", "b", "c"].map(|id| json!({"id": id})).into();
        json!({"projects": rows, "active_id": active})
    };
    let active = |r: &Rig, vcx: &VisualTestContext| {
        r.win
            .read_with(vcx, |ws, _| {
                ws.workspace.sidebar.active_projects.get("default").cloned()
            })
            .unwrap()
    };
    read_tree(&r, &mut vcx, TreeRead::Full);
    let rpcs = drain_rpcs(&mut r.rx);
    let methods: Vec<&str> = rpcs.iter().map(|(_, m, _)| m.as_str()).collect();
    assert_eq!(methods, ["projects.list"], "no projects.tree");
    answer(&mut vcx, rpcs[0].0, list("b"));
    wait_until(&mut vcx, |vcx| shown(&r, vcx) == ["a", "b", "c"]);
    assert_eq!(active(&r, &vcx).as_deref(), Some("b"));
    // Another device activates a project: the list itself is unchanged.
    read_tree(&r, &mut vcx, TreeRead::Full);
    let id = sent(&mut r, "projects.list")[0].0;
    answer(&mut vcx, id, list("c"));
    wait_until(&mut vcx, |vcx| active(&r, vcx).as_deref() == Some("c"));
    assert_eq!(shown(&r, &vcx), ["a", "b", "c"]);
    // A chat moved: neither the order nor the active project is asked for.
    r.stub.route(
        TREE,
        200,
        &tree(&["b", "d", "c", "a"]),
        Some("\"t2\""),
        false,
    );
    read_tree(&r, &mut vcx, TreeRead::Membership);
    wait_until(&mut vcx, |vcx| shown(&r, vcx) == ["a", "b", "c", "d"]);
    assert_eq!(active(&r, &vcx).as_deref(), Some("c"));
    assert!(drain_rpcs(&mut r.rx).is_empty());
    assert_eq!(r.stub.hits(TREE), [200, 304, 200]);
}

#[gpui::test]
fn an_older_gateway_is_asked_over_rpc(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let _ = drain_rpcs(&mut r.rx);
    // It has the route, but answers for every agent at once.
    let mut all = tree(&["other"]);
    all["projects"][0]
        .as_object_mut()
        .unwrap()
        .remove("mergeKey");
    r.stub.route(TREE, 200, &all, None, false);
    for (n, id) in ["one", "two"].into_iter().enumerate() {
        read_tree(&r, &mut vcx, TreeRead::Full);
        let mut trees = Vec::new();
        wait_until(&mut vcx, |vcx| {
            for (id, method, _) in drain_rpcs(&mut r.rx) {
                match method.as_str() {
                    "projects.tree" => trees.push(id),
                    _ => answer(vcx, id, json!({"projects": [], "active_id": null})),
                }
            }
            !trees.is_empty()
        });
        answer(&mut vcx, trees[0], tree(&[id]));
        wait_until(&mut vcx, |vcx| shown(&r, vcx) == [id]);
        assert_eq!(
            r.stub.hits(TREE).len(),
            1,
            "read {n}: tried once per connection"
        );
    }
}

fn know_subagents(vcx: &mut VisualTestContext, ids: &[String]) {
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let c = &mut g.0;
            let at = c.selected;
            let known = ids.iter().map(|id| SubagentProgress {
                id: format!("work-{id}"),
                parent_id: None,
                goal: "work".into(),
                session_id: Some(id.clone()),
                delegation_id: None,
                model: None,
                status: SubagentStatus::Running,
                task_count: 1,
                task_index: 0,
                started_at_ms: 1,
                updated_at_ms: 2,
                duration_ms: None,
                summary: None,
                current_tool: None,
                stream: Vec::new(),
            });
            c.tabs[at].chat.subagents.extend(known);
        });
    });
}

fn titled(r: &Rig, vcx: &VisualTestContext, title: &str) -> usize {
    let title = title.to_owned();
    r.win
        .read_with(vcx, |_, cx| {
            let rows = &cx.global::<Pcg>().0.sessions;
            rows.iter().filter(|s| s.title == title).count()
        })
        .unwrap()
}

#[gpui::test]
fn busy_subagents_do_not_count_as_changed_chats(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let _ = drain_rpcs(&mut r.rx);
    let subs: Vec<String> = (0..70).map(|n| format!("sub{n}")).collect();
    let chats: Vec<String> = (0..64).map(|n| format!("c{n}")).collect();
    know_subagents(&mut vcx, &subs);
    let ids = |lists: &[&[String]]| -> Vec<String> { lists.concat() };
    fn refs(ids: &[String]) -> Vec<&str> {
        ids.iter().map(String::as_str).collect()
    }
    // A minute of 20, then 70, subagents working: nothing to read.
    for step in 0..6 {
        let n = if step < 3 { 20 } else { 70 };
        r.change(&mut vcx, step + 1, 20 + 10 * step, &refs(&subs[..n]));
    }
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(r.stub.total(), 0);
    assert!(drain_rpcs(&mut r.rx).is_empty(), "no list");
    // 134 names, 64 of them real chats: every one of those arrives.
    let rows = |title: &str| -> Value {
        let rows: Vec<Value> = chats.iter().map(|id| list_row(id, title, false)).collect();
        json!({ "sessions": rows })
    };
    r.stub.route(LIST, 200, &rows("Mixed"), None, false);
    r.change(&mut vcx, 7, 100, &refs(&ids(&[&subs, &chats])));
    wait_until(&mut vcx, |vcx| titled(&r, vcx, "Mixed") == 64);
    assert_eq!(r.stub.total(), 1, "one short list");
    assert!(drain_rpcs(&mut r.rx).is_empty(), "no session.list");
    // One real chat more than the limit: the whole list is read, once.
    let more = [chats.clone(), vec!["extra".to_owned()]].concat();
    r.change(&mut vcx, 8, 120, &refs(&ids(&[&subs, &more])));
    let lists = sent(&mut r, "session.list");
    let stored: Vec<_> = lists.iter().filter(|l| l.1["scope"] == "stored").collect();
    assert_eq!(stored.len(), 1);
    let mut all: Vec<Value> = more.iter().map(|id| list_row(id, "Full", false)).collect();
    all.truncate(100);
    for (id, params) in &lists {
        let rows = if params["scope"] == "stored" {
            json!(all)
        } else {
            json!([])
        };
        answer(
            &mut vcx,
            *id,
            json!({"sessions": rows, "next_cursor": null}),
        );
    }
    assert_eq!(titled(&r, &vcx, "Full"), 65);
}

#[gpui::test]
fn chats_missing_from_the_short_list_get_their_own_read(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let _ = drain_rpcs(&mut r.rx);
    let rows: Vec<Value> = (0..4)
        .map(|n| list_row(&format!("c{n}"), "New", false))
        .collect();
    r.stub
        .route(LIST, 200, &json!({ "sessions": rows }), None, false);
    let old = stored_row("old", "Renamed", false);
    r.stub.route("/api/sessions/old", 200, &old, None, false);
    r.change(&mut vcx, 1, 20, &["c0", "c1", "c2", "c3", "old", "gone"]);
    wait_until(&mut vcx, |vcx| {
        titled(&r, vcx, "New") == 4 && titled(&r, vcx, "Renamed") == 1
    });
    wait_until(&mut vcx, |_| r.stub.total() == 3);
    assert_eq!(r.stub.hits("/api/sessions/gone"), [404]);
    // Three chats cost three small reads, no list.
    r.change(&mut vcx, 2, 40, &["old", "old2", "old3"]);
    wait_until(&mut vcx, |_| r.stub.total() == 6);
    assert_eq!(r.stub.hits(LIST).len(), 1);
}

#[gpui::test]
fn a_chat_that_only_stopped_being_active_reads_no_second_list(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let list = |active: bool, title: &str| {
        let mut row = list_row("s1", title, false);
        row["is_active"] = json!(active);
        json!({ "sessions": [row] })
    };
    r.stub
        .route(LIST, 200, &list(true, "One"), Some("\"a\""), false);
    r.load_meta(&mut vcx);
    let _ = drain_rpcs(&mut r.rx);
    let revalidate = |r: &Rig, vcx: &mut VisualTestContext, n: u32| {
        r.win
            .update(vcx, |ws, w, cx| {
                let now = r.t0 + SESSIONS_BACKSTOP_PUSH * n;
                revalidate_if_due_at(ws, true, now, Some(&r.http), w, cx);
            })
            .unwrap();
    };
    revalidate(&r, &mut vcx, 0);
    r.stub
        .route(LIST, 200, &list(false, "One"), Some("\"b\""), false);
    revalidate(&r, &mut vcx, 1);
    let active = |r: &Rig, vcx: &VisualTestContext| {
        r.win
            .read_with(vcx, |ws, _| {
                ws.live.dirty_refresh.session_meta.for_profile("default")[0].is_active
            })
            .unwrap()
    };
    wait_until(&mut vcx, |vcx| !active(&r, vcx));
    assert!(sent(&mut r, "session.list").is_empty());
    r.stub
        .route(LIST, 200, &list(false, "Two"), Some("\"c\""), false);
    revalidate(&r, &mut vcx, 2);
    wait_until(&mut vcx, |vcx| {
        r.meta_title(vcx, "s1").as_deref() == Some("Two")
    });
    assert!(!sent(&mut r, "session.list").is_empty(), "a real change");
}
