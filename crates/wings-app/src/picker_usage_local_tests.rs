use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use wings_protocol::api::Connection;

use super::super::{on_model_picker_close, on_model_picker_open};
use super::*;
use crate::RuntimeOptions;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::install_test_guards;

/// A gateway on this computer: what it answers, and what it was asked.
#[derive(Default)]
struct Machine {
    status: Value,
    jobs: Value,
    asked: Vec<String>,
}

type Shared = Arc<Mutex<Machine>>;

fn serve(machine: &Shared) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let machine = Arc::clone(machine);
    std::thread::spawn(move || {
        for stream in listener.incoming().map_while(Result::ok) {
            answer(stream, &machine);
        }
    });
    url
}

fn answer(mut stream: impl Read + Write, machine: &Shared) {
    let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            _ => return,
        }
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let path = head.split([' ', '?']).nth(1).unwrap_or("").to_owned();
    let mut machine = machine.lock().expect("machine");
    let body = match path.as_str() {
        api::STATUS_PATH => machine.status.clone(),
        api::JOBS_PATH => machine.jobs.clone(),
        api::CATALOG_PATH => json!({"models": [{"display_name": "Gemma", "size_label": "5 GB",
            "recommended": true, "fits": true}]}),
        _ => Value::Null,
    };
    machine
        .asked
        .push(path.rsplit('/').next().unwrap_or("").to_owned());
    let (code, body) = match body {
        Value::Null => ("404 No", String::new()),
        body => ("200 OK", body.to_string()),
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
}

fn asked(machine: &Shared) -> Vec<String> {
    std::mem::take(&mut machine.lock().expect("machine").asked)
}

type Win = WindowHandle<WingsWorkspace>;

fn start(cx: &mut TestAppContext, status: Value, jobs: Value) -> (Win, VisualTestContext, Shared) {
    install_test_guards();
    cx.executor().allow_parking();
    let machine: Shared = Arc::new(Mutex::new(Machine {
        status,
        jobs,
        asked: Vec::new(),
    }));
    let url = serve(&machine);
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let base = LoadedWorkspace::empty(None);
    let win = cx
        .add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Connected, opts, cx));
    let mut v = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut v, |ws, _, _| {
        ws.secondary.upstream().set_connection(Some(Connection {
            url,
            token: String::new(),
            oauth: false,
            profile: String::new(),
        }));
    })
    .expect("window");
    (win, v, machine)
}

fn toggle(win: Win, v: &mut VisualTestContext, open: bool) {
    win.update(v, |ws, _, cx| {
        if open {
            ws.workspace.composer.open_menu = ComposerMenu::Model;
            on_model_picker_open(ws, cx);
        } else {
            ws.workspace.composer.open_menu = ComposerMenu::None;
            on_model_picker_close(ws, cx);
        }
    })
    .expect("window");
    v.run_until_parked();
}

fn wait(v: &mut VisualTestContext, time: Duration) {
    v.executor().advance_clock(time);
    v.run_until_parked();
}

fn shown(win: Win, v: &mut VisualTestContext) -> wings_composer::local_models::LocalModels {
    win.update(v, |ws, _, _| {
        ws.workspace.composer.model_picker.p2.local.clone()
    })
    .expect("window")
}

fn job(percent: u32, status: &str) -> Value {
    json!({"jobs": [{"job_id": "j", "kind": "model-download", "target": "Qwen", "status": status,
        "percent": percent}]})
}

const IDLE: &str = r#"{"models": [{"id": "m"}], "loading": {}}"#;

fn idle() -> Value {
    serde_json::from_str(IDLE).expect("json")
}

#[gpui::test]
fn a_quiet_machine_is_asked_once_per_opening(cx: &mut TestAppContext) {
    let (win, mut v, machine) = start(cx, idle(), json!({"jobs": []}));
    wait(&mut v, MOVING * 10);
    assert!(asked(&machine).is_empty(), "a closed picker asks nothing");
    toggle(win, &mut v, true);
    // The catalog is not needed on a machine that has a model.
    assert_eq!(asked(&machine), ["status", "jobs"]);
    wait(&mut v, MOVING * 20);
    assert!(
        asked(&machine).is_empty(),
        "nothing moves, so nothing is asked"
    );
}

#[gpui::test]
fn only_what_moves_is_asked_again_until_the_picker_closes(cx: &mut TestAppContext) {
    let (win, mut v, machine) = start(cx, idle(), job(10, "running"));
    toggle(win, &mut v, true);
    assert_eq!(asked(&machine), ["status", "jobs"]);
    assert_eq!(shown(win, &mut v).downloads[0].percent, Some(10));
    machine.lock().expect("machine").jobs = job(55, "running");
    wait(&mut v, MOVING);
    assert_eq!(asked(&machine), ["jobs"]);
    assert_eq!(shown(win, &mut v).downloads[0].percent, Some(55));
    toggle(win, &mut v, false);
    wait(&mut v, MOVING * 10);
    assert!(asked(&machine).is_empty());
    assert!(
        shown(win, &mut v).downloads.is_empty(),
        "no old progress next time"
    );
    // A paused download does not move.
    machine.lock().expect("machine").jobs = job(55, "paused");
    toggle(win, &mut v, true);
    assert!(shown(win, &mut v).downloads[0].paused);
    let _ = asked(&machine);
    wait(&mut v, MOVING * 10);
    assert!(asked(&machine).is_empty());
}

#[gpui::test]
fn a_model_being_loaded_shows_its_percent(cx: &mut TestAppContext) {
    let status = json!({"models": [{"id": "m"}], "loading": {"m": {"percent": 30}}});
    let (win, mut v, machine) = start(cx, status, json!({"jobs": []}));
    toggle(win, &mut v, true);
    assert_eq!(shown(win, &mut v).loading.get("m"), Some(&30));
    let _ = asked(&machine);
    machine.lock().expect("machine").status = idle();
    wait(&mut v, MOVING);
    assert_eq!(asked(&machine), ["status"]);
    assert!(shown(win, &mut v).loading.is_empty());
    wait(&mut v, MOVING * 10);
    assert!(asked(&machine).is_empty());
}

#[gpui::test]
fn a_machine_without_models_gets_the_offer_until_it_has_one(cx: &mut TestAppContext) {
    let none = json!({"models": [], "loading": {}});
    let (win, mut v, machine) = start(cx, none, json!({"jobs": []}));
    toggle(win, &mut v, true);
    let text = "Gemma fits this machine · 5 GB download";
    assert_eq!(shown(win, &mut v).offer.as_deref(), Some(text));
    assert_eq!(asked(&machine), ["status", "jobs", "catalog"]);
    toggle(win, &mut v, false);
    toggle(win, &mut v, true);
    assert_eq!(
        asked(&machine),
        ["status", "jobs"],
        "the catalog is read once"
    );
    assert!(shown(win, &mut v).offer.is_some());
    toggle(win, &mut v, false);
    machine.lock().expect("machine").status = idle();
    toggle(win, &mut v, true);
    assert_eq!(shown(win, &mut v).offer, None);
}

#[gpui::test]
fn a_gateway_without_local_models_is_asked_once(cx: &mut TestAppContext) {
    let (win, mut v, machine) = start(cx, Value::Null, Value::Null);
    toggle(win, &mut v, true);
    assert_eq!(asked(&machine), ["status"]);
    toggle(win, &mut v, false);
    toggle(win, &mut v, true);
    assert!(asked(&machine).is_empty());
}
