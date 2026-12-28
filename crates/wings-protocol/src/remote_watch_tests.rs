use std::sync::{Arc, Mutex, mpsc};

use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::*;
use crate::core::elsewhere::Attention;
use crate::remote_rpc::stub;

type Log = Arc<Mutex<Vec<String>>>;

const SLOW: Tempo = Tempo {
    gap: Duration::from_secs(5),
    recheck: Duration::from_secs(3_600),
    round: Duration::from_secs(3_600),
};

struct Rig {
    agents: Option<UnboundedSender<Vec<String>>>,
    heard: mpsc::Receiver<Heard>,
    done: std::thread::JoinHandle<Result<(), String>>,
}

fn start(url: String, tempo: Tempo, names: &[&str]) -> Rig {
    let (agents, rx) = unbounded_channel();
    agents
        .send(names.iter().map(|n| (*n).to_owned()).collect())
        .unwrap();
    let (tx, heard) = mpsc::channel();
    let conn = Connection {
        url,
        token: "synthetic".into(),
        ..Connection::default()
    };
    let done = std::thread::spawn(move || {
        let tell = move |h| {
            let _ = tx.send(h);
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime
            .block_on(listen(conn, Elsewhere::default(), rx, tempo, tell))
            .1
    });
    Rig {
        agents: Some(agents),
        heard,
        done,
    }
}

fn machine(status: &'static [&'static str]) -> (String, Log) {
    let log = Log::default();
    let seen = Arc::clone(&log);
    let mut turn = 0;
    let url = stub::serve(Box::new(move |method, params| {
        assert_eq!(method, SESSION_ACTIVE_LIST_METHOD);
        let agent = params["profile"].as_str().unwrap().to_owned();
        seen.lock().unwrap().push(agent.clone());
        if agent != "ops" {
            return json!({"sessions": []});
        }
        let now = status[turn.min(status.len() - 1)];
        turn += 1;
        json!({"sessions": [{"id": "o1", "session_key": "o1", "status": now}]})
    }));
    (url, log)
}

#[test]
fn each_agent_is_asked_once_and_a_waiting_one_is_named_with_its_chat() {
    let (url, log) = machine(&["waiting"]);
    let mut rig = start(url, SLOW, &["default", "ops"]);
    let last = {
        rig.heard.recv().unwrap();
        rig.heard.recv().unwrap()
    };
    let (agent, ops) = &last.signals[0];
    assert_eq!(agent, "ops");
    assert_eq!((ops.attention, ops.chat.as_str()), (Attention::Input, "o1"));
    assert_eq!((last.signals.len(), last.traffic.asked), (1, 2));
    // An agent that is added later is asked too, and nobody else again.
    let names = ["default", "ops", "new"].map(str::to_owned).to_vec();
    rig.agents.as_ref().unwrap().send(names).unwrap();
    assert_eq!(rig.heard.recv().unwrap().traffic.asked, 3);
    assert_eq!(*log.lock().unwrap(), ["default", "ops", "new"]);
    rig.agents = None;
    assert_eq!(
        rig.done.join().unwrap(),
        Ok(()),
        "stops when nobody listens"
    );
}

#[test]
fn only_an_agent_with_a_live_turn_is_asked_again_until_it_ends() {
    let (url, log) = machine(&["working", "waiting", "idle"]);
    let quick = Tempo {
        recheck: Duration::from_millis(20),
        ..SLOW
    };
    let rig = start(url, quick, &["default", "ops"]);
    let all: Vec<Heard> = (0..4).map(|_| rig.heard.recv().unwrap()).collect();
    let states: Vec<_> = all[1..]
        .iter()
        .map(|h| h.signals.first().map(|(_, s)| s.attention))
        .collect();
    assert_eq!(
        states,
        [Some(Attention::Running), Some(Attention::Input), None]
    );
    let quiet = rig.heard.recv_timeout(Duration::from_millis(200));
    assert!(quiet.is_err(), "nothing runs, nothing is asked");
    assert_eq!(*log.lock().unwrap(), ["default", "ops", "ops", "ops"]);
}

#[test]
fn a_machine_that_is_gone_is_an_error() {
    let rig = start("http://127.0.0.1:9".into(), SLOW, &["default"]);
    assert!(rig.done.join().unwrap().is_err());
    assert!(rig.heard.recv().is_err(), "nothing is said about it");
}
