//! A client between small gateways that remember what they were sent, with a disk that survives a
//! crash. Answers can be held back or lost.
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;

const DROPPED: &str = "Gateway network connection interrupted";
pub(super) const AGENTS: [&str; 2] = ["default", "beta"];

#[derive(Clone)]
struct Message {
    row: u64,
    text: String,
    submission: String,
}

/// One machine. Its chats belong to an agent.
#[derive(Default)]
pub(super) struct Gateway {
    name: usize,
    chats: BTreeMap<String, Vec<Message>>,
    pub(super) agent_of: HashMap<String, String>,
    done: HashMap<String, Value>,
    next: u64,
    /// Texts that an edit removed on purpose.
    cut: HashSet<String>,
}

impl Gateway {
    fn number(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn snapshot(&self, chat: &str) -> Value {
        let mut messages = Vec::new();
        for m in &self.chats[chat] {
            messages.push(json!({"role": "user", "content": m.text, "row_id": m.row,
                "display_metadata": {"submission_id": m.submission}}));
            messages.push(json!({"role": "assistant", "content": "ok", "row_id": m.row + 1}));
        }
        json!({"session_id": chat, "stored_session_id": chat, "subscription_id": "sub",
            "execution_generation": 1, "revision": 1, "messages": messages})
    }

    fn answer(&mut self, agent: &str, method: &str, p: &Value) -> Result<Value, String> {
        let chat = field(p, "session_id").to_owned();
        match method {
            "session.create" => {
                let number = self.number();
                let id = format!("m{}chat{number}", self.name);
                self.chats.insert(id.clone(), Vec::new());
                self.agent_of.insert(id.clone(), agent.to_owned());
                Ok(self.snapshot(&id))
            }
            _ if !self.chats.contains_key(&chat) => Err("method not found".into()),
            "session.resume" => Ok(self.snapshot(&chat)),
            "prompt.submit" => {
                let id = field(p, "submission_id").to_owned();
                assert!(!id.is_empty(), "a message without an id");
                let known = self.chats.values().flatten().any(|m| m.submission == id);
                if !known {
                    let row = self.number() * 2;
                    let text = field(p, "text").to_owned();
                    let messages = self.chats.get_mut(&chat).unwrap();
                    messages.push(Message {
                        row,
                        text,
                        submission: id.clone(),
                    });
                }
                Ok(
                    json!({"status": "started", "admission_id": id, "session_id": chat,
                    "execution_generation": 1, "ref": {"session_id": chat}}),
                )
            }
            "session.interrupt" => Ok(json!({"session_id": chat, "execution_state": "idle",
                "execution_generation": 1, "ref": {"session_id": chat}})),
            "session.mutate" => {
                let request = field(p, "request_id").to_owned();
                if let Some(old) = self.done.get(&request) {
                    return Ok(old.clone());
                }
                let target = p["payload"]["target_message_id"].as_u64();
                let messages = self.chats.get_mut(&chat).unwrap();
                let Some(at) = messages.iter().position(|m| Some(m.row) == target) else {
                    return Err("target not found".into());
                };
                self.cut
                    .extend(messages.split_off(at).into_iter().map(|m| m.text));
                let v = json!({"session_id": chat, "operation": "rewind", "revision": 1,
                    "execution_generation": 1});
                self.done.insert(request, v.clone());
                Ok(v)
            }
            _ => Err("method not found".into()),
        }
    }

    fn copies(&self, text: &str) -> usize {
        self.chats
            .values()
            .flatten()
            .filter(|m| m.text == text)
            .count()
    }
}

struct Call {
    slot: u64,
    agent: String,
    id: u64,
    method: String,
    params: Value,
}

pub(super) struct World {
    pub(super) c: Client,
    pub(super) machines: [Gateway; 2],
    pub(super) at: usize,
    streams: Vec<(u64, UnboundedReceiver<Command>)>,
    agents: HashMap<u64, String>,
    calls: VecDeque<Call>,
    /// Agents whose line is about to come up.
    dialed: Vec<u64>,
    /// The folder of unsent messages and the file of drafts.
    disk: Vec<String>,
    pub(super) drafts: HashMap<String, String>,
    boxes: HashMap<u64, (String, String)>,
    pub(super) trouble: Option<String>,
}

impl World {
    pub(super) fn new() -> Self {
        let (tx, rx) = unbounded_channel();
        let mut w = Self {
            c: Client::new(tx),
            machines: [0, 1].map(|name| Gateway {
                name,
                ..Gateway::default()
            }),
            at: 0,
            streams: vec![(0, rx)],
            agents: HashMap::from([(0, "default".into())]),
            calls: VecDeque::new(),
            dialed: Vec::new(),
            disk: Vec::new(),
            drafts: HashMap::new(),
            boxes: HashMap::new(),
            trouble: None,
        };
        w.connect(0);
        w
    }

    pub(super) fn connect(&mut self, machine: usize) {
        self.at = machine;
        self.calls.clear();
        self.streams.truncate(1);
        self.c.connect(Connection {
            url: format!("https://machine{machine}.test"),
            token: "tok".into(),
            profile: "default".into(),
            oauth: false,
        });
        self.come_online();
    }

    /// Every agent's line is up.
    fn come_online(&mut self) {
        self.read_commands();
        self.calls.clear();
        self.dialed.clear();
        let slots: Vec<u64> = self.streams.iter().map(|(s, _)| *s).collect();
        for slot in slots {
            self.tell(slot, Event::Connecting(String::new()));
            self.tell(slot, Event::Connected);
        }
        self.c
            .set_agents_for_test(AGENTS.map(str::to_owned).to_vec());
        self.settle();
        self.c.open_stowed_chats();
        self.settle();
        self.save();
    }

    fn tell(&mut self, slot: u64, event: Event) {
        self.c.event(if slot == 0 {
            event
        } else {
            Event::Agent {
                slot,
                event: Box::new(event),
            }
        });
    }

    fn read_commands(&mut self) {
        let mut i = 0;
        while i < self.streams.len() {
            while let Ok(command) = self.streams[i].1.try_recv() {
                let from = self.streams[i].0;
                match command {
                    Command::Fork { slot, commands } => self.streams.push((slot, commands)),
                    Command::Connect(conn) => {
                        let slot = if conn.profile == "default" { 0 } else { from };
                        self.agents.insert(slot, conn.profile);
                        if from != 0 {
                            self.dialed.push(from);
                        }
                    }
                    Command::Rpc { id, method, params } => {
                        let agent = self.agents[&from].clone();
                        self.calls.push_back(Call {
                            slot: from,
                            agent,
                            id,
                            method,
                            params,
                        });
                    }
                    _ => {}
                }
            }
            i += 1;
        }
    }

    /// Lets the gateway do the oldest request. `answered`: the client hears about it.
    pub(super) fn step(&mut self, answered: bool) -> bool {
        self.read_commands();
        if let Some(slot) = self.dialed.pop() {
            self.tell(slot, Event::Connecting(String::new()));
            self.tell(slot, Event::Connected);
            return true;
        }
        let Some(call) = self.calls.pop_front() else {
            return false;
        };
        let gateway = &mut self.machines[self.at];
        let result = gateway.answer(&call.agent, &call.method, &call.params);
        let settled = call.method == "prompt.submit" && result.is_ok();
        let id = call.id;
        if answered {
            self.tell(call.slot, Event::Result { id, result });
            if settled {
                // The turn is over at once, and the client reads the chat again.
                let chat = field(&call.params, "session_id");
                let params = json!({"type": "session.replay_gap", "session_id": chat});
                let method = "event".into();
                self.tell(call.slot, Event::Notification { method, params });
            }
        } else {
            let result = Err("Gateway request timed out; outcome unknown".into());
            self.tell(call.slot, Event::Result { id, result });
        }
        true
    }

    /// All open requests are answered.
    pub(super) fn settle(&mut self) {
        for _ in 0..500 {
            if !self.step(true) {
                return;
            }
        }
        panic!("the client never stops asking");
    }

    /// The line drops. `reached` requests still got through.
    pub(super) fn drop_line(&mut self, reached: usize) {
        self.read_commands();
        for call in self.calls.drain(..).take(reached) {
            let gateway = &mut self.machines[self.at];
            _ = gateway.answer(&call.agent, &call.method, &call.params);
        }
        let slots: Vec<u64> = self.streams.iter().map(|(s, _)| *s).collect();
        for slot in slots {
            self.tell(slot, Event::Disconnected(DROPPED.into()));
        }
        self.read_commands();
        self.calls.clear();
        self.save();
    }

    pub(super) fn redial(&mut self) {
        self.c.reconnect();
        let others: Vec<u64> = self.c.parked.keys().copied().collect();
        let here = self.c.slot;
        for slot in others {
            if self.c.activate(slot) {
                self.c.reconnect();
            }
        }
        self.c.activate(here);
        self.come_online();
    }

    /// The app dies and starts again with what is on disk.
    pub(super) fn crash(&mut self, reached: usize) {
        self.read_commands();
        for call in self.calls.drain(..).take(reached) {
            let gateway = &mut self.machines[self.at];
            _ = gateway.answer(&call.agent, &call.method, &call.params);
        }
        let (tx, rx) = unbounded_channel();
        self.c = Client::new(tx);
        self.streams = vec![(0, rx)];
        self.agents = HashMap::from([(0, "default".into())]);
        self.boxes.clear();
        let saved = self.disk.iter();
        let saved: Vec<Loaded> = saved
            .map(|text| serde_json::from_str::<SavedMessage>(text).unwrap().load())
            .collect();
        let drafts = self.drafts.clone();
        self.c.load_unsent(saved, |agent, chat| {
            drafts.get(&format!("{agent}:{chat}")).cloned()
        });
        let machine = self.at;
        self.connect(machine);
    }

    pub(super) fn switch_machine(&mut self) {
        self.c.disconnect();
        let other = 1 - self.at;
        self.boxes.clear();
        self.connect(other);
    }

    /// What the app does after every change (`unsent_glue::save` and the restored drafts of
    /// `draft_store::sync_live_draft`).
    pub(super) fn save(&mut self) {
        for (view, texts) in self.c.take_landed() {
            let tab = &self.c.tabs[self.c.index_of(view).unwrap()];
            let key = format!("{}:{}", tab.profile, tab.chat.stored);
            if self.drafts.get(&key).is_some_and(|d| texts.contains(d)) {
                self.drafts.remove(&key);
            }
        }
        let drafts = &self.drafts;
        for tab in &mut self.c.tabs {
            let key = format!("{}:{}", tab.profile, tab.chat.stored);
            let new = !tab.chat.stored.is_empty() && !self.boxes.contains_key(&tab.view_id);
            if new && tab.draft.is_empty() && tab.queue.editing.is_none() {
                tab.draft = drafts.get(&key).cloned().unwrap_or_default();
            }
        }
        let mut offered = Vec::new();
        for tab in self.c.tabs.iter().filter(|t| !t.chat.stored.is_empty()) {
            let key = format!("{}:{}", tab.profile, tab.chat.stored);
            let text = tab.box_text().to_owned();
            let old = self
                .drafts
                .get(&key)
                .filter(|old| !text.contains(old.as_str()));
            if let Some(old) = old
                && !text.is_empty()
                && !self.boxes.contains_key(&tab.view_id)
            {
                offered.push((tab.view_id, old.clone()));
            }
            if !text.is_empty() {
                self.drafts.insert(key.clone(), text.clone());
            } else if self.boxes.contains_key(&tab.view_id) {
                self.drafts.remove(&key);
            }
            self.boxes.insert(tab.view_id, (key, text));
        }
        for (view, text) in offered {
            self.c.offer_back(view, text);
        }
        self.c.give_draft_keys();
        let messages = self.c.unsent();
        let ids: HashSet<&str> = messages.iter().map(|m| m.id.as_str()).collect();
        if ids.len() != messages.len() {
            self.trouble = Some(format!("two messages share a file: {messages:#?}"));
        }
        let text = |m| serde_json::to_string(m).unwrap();
        self.disk = messages.iter().map(text).collect();
        // A folder has an order of its own.
        self.disk.sort();
    }

    pub(super) fn chats(&self) -> Vec<(String, String)> {
        let gateway = &self.machines[self.at];
        let chats = gateway.chats.keys();
        chats
            .map(|id| (gateway.agent_of[id].clone(), id.clone()))
            .collect()
    }

    /// Opens every chat of the machine, as a user would who looks for something.
    pub(super) fn open_all(&mut self) {
        for (agent, chat) in self.chats() {
            self.c.open_session_in_new_tab(&agent, &chat);
            self.settle();
            self.save();
        }
    }

    /// Where `text` is: in the chats of both machines, and in the client.
    pub(super) fn copies(&self, text: &str) -> (usize, usize) {
        let there = self.machines.iter().map(|g| g.copies(text)).sum();
        // The box of a chat that is not open stands in the file of drafts.
        let open = |key: &str| {
            let mut tabs = self.c.tabs.iter();
            tabs.any(|t| format!("{}:{}", t.profile, t.chat.stored) == key)
        };
        let aside = |key: &str| {
            let mut stowed = self.c.stowed.iter().map(|s| &s.tab);
            stowed.any(|t| format!("{}:{}", t.profile, t.stored) == key && t.draft.contains(text))
        };
        let filed = self.drafts.iter();
        let filed = filed.filter(|(key, t)| t.contains(text) && !open(key) && !aside(key));
        (there, self.c.places_of(text) + filed.count())
    }

    /// Everything there is, for the story of a failure.
    pub(super) fn describe(&self) -> String {
        let mut out = String::new();
        for (n, g) in self.machines.iter().enumerate() {
            for (chat, messages) in &g.chats {
                let texts: Vec<_> = messages.iter().map(|m| (&m.text, &m.submission)).collect();
                out += &format!("machine {n} {chat}: {texts:?}\n");
            }
        }
        for t in &self.c.tabs {
            let (chat, failed) = (&t.chat, &t.queue.failed_submissions);
            let failed: Vec<_> = failed.iter().map(|f| &f.text).collect();
            let kept = t.queue.kept.items.iter();
            let kept: Vec<_> = kept.map(|k| (&k.text, &k.submission, k.source)).collect();
            let waiting: Vec<_> = t.queue.entries.iter().map(|q| &q.text).collect();
            out += &format!(
                "tab {} {} {:?}: box {:?} failed {failed:?} kept {kept:?} waiting {waiting:?}\n",
                t.view_id, t.profile, chat.stored, t.draft
            );
        }
        for (kind, t) in self
            .c
            .stowed
            .iter()
            .map(|s| ("aside", &s.tab))
            .chain(self.c.closed.iter().map(|t| ("closed", t)))
        {
            let failed: Vec<_> = t.unsent.failed.iter().map(|f| &f.text).collect();
            let kept = t.unsent.kept.items.iter();
            let kept: Vec<_> = kept.map(|k| (&k.text, &k.submission)).collect();
            out += &format!(
                "{kind} {} {:?}: box {:?} failed {failed:?} kept {kept:?}\n",
                t.profile, t.stored, t.draft
            );
        }
        out + &format!("file of drafts: {:?}\n", self.drafts)
    }

    pub(super) fn was_cut(&self, text: &str) -> bool {
        self.machines.iter().any(|g| g.cut.contains(text))
    }
}

impl Client {
    /// How often `text` stands in a box or a list, of open, closed and put aside chats.
    fn places_of(&self, text: &str) -> usize {
        let count = |t: &str| t.matches(text).count();
        let work = |t: &ClosedTab| {
            let failed = t.unsent.failed.iter().map(|f| count(&f.text));
            let waiting = t.unsent.waiting.iter().map(|q| count(&q.text));
            count(&t.draft) + failed.chain(waiting).sum::<usize>()
        };
        let open = self.tabs.iter().map(|t| {
            let failed = t.queue.failed_submissions.iter().map(|f| count(&f.text));
            let waiting = t.queue.entries.iter().map(|q| count(&q.text));
            let leaving = [t.creating.as_deref(), t.files.sending()];
            let leaving = leaving.into_iter().flatten().map(count);
            count(t.box_text()) + failed.chain(waiting).chain(leaving).sum::<usize>()
        });
        let aside = self.stowed.iter().map(|s| work(&s.tab));
        open.chain(aside).chain(self.closed.iter().map(work)).sum()
    }
}
