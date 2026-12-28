//! What the user wrote survives a crash, a restart and a change of machine, and exists once.
#[path = "unsent_world_tests.rs"]
mod world;

use super::*;
use world::World;

fn write(w: &mut World, text: &str) {
    w.c.draft = text.to_owned();
    w.save();
}

fn send(w: &mut World, text: &str) {
    write(w, text);
    assert!(w.c.send_checked());
    w.save();
}

/// A machine with one chat that holds "<hi>".
fn with_chat() -> World {
    let mut w = World::new();
    send(&mut w, "<hi>");
    w.settle();
    w.save();
    assert_eq!(w.copies("<hi>"), (1, 0));
    w
}

#[test]
fn a_message_on_its_way_survives_a_crash() {
    // It never reached the gateway: the words are back in the box of their chat.
    let mut w = with_chat();
    let chat = w.c.chat.stored.clone();
    send(&mut w, "<a>");
    w.crash(0);
    assert_eq!(w.copies("<a>"), (0, 1));
    w.c.open_session(&chat);
    w.settle();
    assert_eq!(w.c.draft, "<a>");
    assert_eq!(w.copies("<a>"), (0, 1), "it was sent by itself");

    // It did reach the gateway: the chat has it, and no copy waits.
    let mut w = with_chat();
    let chat = w.c.chat.stored.clone();
    send(&mut w, "<a>");
    w.crash(1);
    w.c.open_session(&chat);
    w.settle();
    assert_eq!(w.copies("<a>"), (1, 0));
}

#[test]
fn a_message_sent_again_after_a_restart_runs_once() {
    let mut w = with_chat();
    let chat = w.c.chat.stored.clone();
    send(&mut w, "<a>");
    // The gateway has it, but the chat on screen was read before that.
    w.drop_line(1);
    w.crash(0);
    w.c.lookup = chat.clone();
    w.c.chat.stored = chat.clone();
    w.c.chat.id = chat;
    w.c.unstow();
    assert_eq!(w.c.draft, "<a>");
    assert!(w.c.send_checked());
    w.settle();
    assert_eq!(w.copies("<a>"), (1, 0));
}

#[test]
fn the_first_message_of_a_new_chat_survives_a_crash() {
    for steps in 0..2 {
        let mut w = World::new();
        send(&mut w, "<a>");
        for _ in 0..steps {
            w.step(true);
            w.save();
        }
        w.crash(0);
        w.open_all();
        assert_eq!(w.copies("<a>"), (0, 1), "after {steps} answers");
    }
}

#[test]
fn a_returned_message_survives_a_restart_without_typing() {
    let mut w = with_chat();
    let chat = w.c.chat.stored.clone();
    send(&mut w, "<a>");
    w.drop_line(0);
    assert_eq!(w.c.draft, "<a>");
    w.crash(0);
    w.c.open_session(&chat);
    w.settle();
    assert_eq!(w.c.draft, "<a>");
}

#[test]
fn several_returned_and_waiting_messages_survive_a_restart() {
    let mut w = with_chat();
    let chat = w.c.chat.stored.clone();
    send(&mut w, "<a>");
    write(&mut w, "<b>");
    w.drop_line(0);
    w.c.queue.entries.push(QueuedPrompt {
        id: "q1".into(),
        text: "<c>".into(),
        ..Default::default()
    });
    w.save();
    w.crash(0);
    w.c.open_session(&chat);
    w.settle();
    for text in ["<a>", "<b>", "<c>"] {
        assert_eq!(w.copies(text), (0, 1), "{text}");
    }
    assert!(w.c.queue.parked);
}

#[test]
fn waiting_messages_keep_their_order() {
    let mut w = with_chat();
    let chat = w.c.chat.stored.clone();
    let all = [("q3", "first"), ("q1", "second"), ("q2", "third")];
    w.c.queue.parked = true;
    w.c.queue.entries.extend(all.map(|(id, text)| QueuedPrompt {
        id: id.into(),
        text: text.into(),
        ..Default::default()
    }));
    w.save();
    w.crash(0);
    w.c.open_session(&chat);
    w.settle();
    let now = w.c.queue.entries.iter();
    assert!(now.map(|q| (q.id.as_str(), q.text.as_str())).eq(all));
}

#[test]
fn a_returned_message_next_to_a_newer_draft_comes_back_once() {
    let mut w = with_chat();
    let chat = w.c.chat.stored.clone();
    send(&mut w, "<a>");
    w.drop_line(0);
    w.switch_machine();
    w.switch_machine();
    // The chat is not read yet, and the file of drafts already has something newer.
    w.drafts.insert(format!("default:{chat}"), "<b>".into());
    w.crash(0);
    w.c.open_session(&chat);
    w.settle();
    w.save();
    assert_eq!((w.copies("<a>"), w.copies("<b>")), ((0, 1), (0, 1)));
}

#[test]
fn the_text_of_a_new_chat_survives_a_restart() {
    let mut w = World::new();
    write(&mut w, "<a>");
    let key = w.c.draft_key.clone();
    w.c.new_tab();
    write(&mut w, "<b>");
    w.crash(0);
    let texts: Vec<_> = w.c.tabs.iter().map(|t| t.draft.as_str()).collect();
    assert_eq!(texts.len(), 2);
    assert!(texts.contains(&"<a>") && texts.contains(&"<b>"));
    assert!(w.c.tabs.iter().any(|t| t.draft_key == key));
}

#[test]
fn a_saved_tab_that_is_already_back_gets_its_text() {
    let mut w = World::new();
    write(&mut w, "<a>");
    let key = w.c.draft_key.clone();
    w.c.disconnect();
    // The tabs of the machine come back first, each with its key.
    w.c.draft_key = key;
    w.connect(0);
    assert_eq!((w.c.tabs.len(), w.c.draft.as_str()), (1, "<a>"));
}

#[test]
fn a_new_chat_the_user_closed_stays_closed() {
    let mut w = World::new();
    write(&mut w, "<a>");
    w.c.close(0);
    w.save();
    w.crash(0);
    assert_eq!(w.copies("<a>"), (0, 0));
}

#[test]
fn another_machine_never_shows_the_text_and_returning_does() {
    let mut w = with_chat();
    let chat = w.c.chat.stored.clone();
    send(&mut w, "<returned>");
    w.drop_line(0);
    w.redial();
    w.c.new_tab();
    write(&mut w, "<new>");
    w.c.queue.entries.push(QueuedPrompt {
        id: "q1".into(),
        text: "<waits>".into(),
        ..Default::default()
    });
    w.switch_machine();
    w.save();
    assert!(w.c.tabs.iter().all(|t| t.draft.is_empty()));
    assert!(w.c.tabs.iter().all(|t| t.queue.entries.is_empty()));
    // Also after a restart there.
    w.crash(0);
    assert!(w.c.tabs.iter().all(|t| t.draft.is_empty()));
    w.switch_machine();
    assert!(w.c.tabs.iter().any(|t| t.draft == "<new>"));
    let waiting = w.c.tabs.iter().flat_map(|t| &t.queue.entries);
    assert_eq!(waiting.filter(|q| q.text == "<waits>").count(), 1);
    w.c.open_session(&chat);
    w.settle();
    assert_eq!(w.c.draft, "<returned>");
}

#[test]
fn attachments_come_back_with_their_message() {
    let dir = std::env::temp_dir().join(format!("wings-unsent-files-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (kept, gone) = (dir.join("kept.txt"), dir.join("gone.txt"));
    std::fs::write(&kept, "kept").unwrap();
    std::fs::write(&gone, "gone").unwrap();
    let mut w = World::new();
    write(&mut w, "<a>");
    let files = [&kept, &gone].map(|p| Local::from_path(p.clone()).unwrap());
    w.c.files.set_local(files.to_vec());
    w.save();
    // A change of machine keeps the files themselves.
    w.switch_machine();
    std::fs::remove_file(&gone).unwrap();
    w.switch_machine();
    assert_eq!((w.c.draft.as_str(), w.c.files.items().len()), ("<a>", 2));
    w.save();
    // A restart reads them again, and says which one is gone.
    w.crash(0);
    assert_eq!((w.c.draft.as_str(), w.c.files.items().len()), ("<a>", 1));
    assert!(w.c.files.issue().unwrap().contains("gone.txt"));
    std::fs::remove_file(&kept).unwrap();
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
fn nothing_is_kept_after_signing_out_or_deleting_the_chat() {
    let mut w = with_chat();
    send(&mut w, "<a>");
    w.drop_line(0);
    w.c.disconnect();
    w.c.forget_unsent("https://machine0.test/");
    assert!(w.c.unsent().is_empty());

    let mut w = with_chat();
    let chat = w.c.chat.stored.clone();
    send(&mut w, "<a>");
    w.drop_line(0);
    w.redial();
    assert_eq!(w.c.unsent().len(), 1);
    w.c.retire_closed("default", &[chat]);
    assert!(w.c.unsent().is_empty());
}

#[test]
fn another_user_of_the_same_gateway_does_not_get_the_text() {
    let mut w = World::new();
    write(&mut w, "<a>");
    w.c.stowed = w.c.stow_work();
    assert!(w.c.has_stowed_chats());
    w.c.owner.as_mut().unwrap().identity = "other".into();
    assert!(!w.c.open_stowed_chats());
    assert!(w.c.draft.is_empty());
}

#[test]
fn a_password_never_reaches_the_disk() {
    let mut w = with_chat();
    w.c.chat.busy = true;
    let params = json!({"session_id": w.c.chat.id, "prompt": "sudo password"});
    w.c.event(Event::Request {
        id: json!(7),
        method: "sudo".into(),
        params,
    });
    write(&mut w, "/login hunter2");
    w.c.send_checked();
    let saved = serde_json::to_string(&w.c.unsent()).unwrap();
    assert!(!saved.contains("hunter2"), "{saved}");
}

#[test]
fn stop_reaches_the_same_run_after_a_reconnect() {
    let running = |w: &World, generation: u64| {
        let chat = w.c.chat.stored.clone();
        json!({"session_id": chat, "stored_session_id": chat, "subscription_id": "sub",
            "execution_generation": generation, "running": true, "messages": []})
    };
    let stops = |w: &World| {
        let pending = w.c.pending.values();
        pending.filter(|p| matches!(p.action, Action::Stop)).count()
    };
    // Pressed just before the line drops, or while it is down.
    for offline in [false, true] {
        for generation in [1, 2] {
            let mut w = with_chat();
            w.c.chat.busy = true;
            w.c.chat.generation = 1;
            if !offline {
                w.c.stop();
                assert_eq!(stops(&w), 1);
            }
            w.c.lost("dropped".into());
            w.c.chat.busy = true;
            if offline {
                w.c.stop();
            }
            assert!(w.c.stop_waits());
            w.c.phase = Phase::Online;
            w.c.pending.clear();
            let v = running(&w, generation);
            w.c.install_snapshot(&v, false);
            assert_eq!(stops(&w), usize::from(generation == 1), "{offline}");
            assert_eq!(w.c.stop_waits(), generation == 1);
        }
    }
}

#[test]
fn a_branch_asked_for_twice_is_one_branch() {
    let mut w = with_chat();
    let asked = |w: &World| w.c.branch_try.clone().unwrap()["request_id"].clone();
    w.c.branch_from_message(w.c.view_id, 0);
    let first = asked(&w);
    w.drop_line(0);
    w.redial();
    w.c.branch_from_message(w.c.view_id, 0);
    assert_eq!(asked(&w), first);
    // The gateway's no ends it: the next click is a new request.
    w.settle();
    assert!(w.c.branch_try.is_none());
}

/// A repeatable sequence of numbers.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % sides
    }
}

/// Sends, drops, crashes, restarts, edits and switches in random order. At the end every text
/// exists once: in a chat, or in a box or list the user can see. An error tells what happened.
fn random_life(seed: u64) -> Result<(), String> {
    let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut w = World::new();
    let mut texts: Vec<String> = Vec::new();
    let mut story: Vec<String> = Vec::new();
    for n in 0..60 {
        let step = dice.roll(20);
        let text = format!("<{n}>");
        let told = match step {
            0..=5 if w.c.draft.is_empty() && w.c.creating.is_none() => {
                w.c.draft.clone_from(&text);
                let sent = dice.roll(3) > 0 && w.c.send_checked();
                texts.push(text.clone());
                format!("write {text}, sent {sent}")
            }
            0..=6 => format!("send {:?}: {}", w.c.draft.clone(), w.c.send_checked()),
            7 | 8 => format!("answer one: {}", w.step(true)),
            9 => format!("lose one answer: {}", w.step(false)),
            10 | 11 => {
                w.settle();
                "answer all".into()
            }
            12 => {
                let reached = dice.roll(3);
                w.drop_line(reached);
                w.redial();
                format!("drop, {reached} got through")
            }
            13 => {
                let reached = dice.roll(3);
                w.crash(reached);
                format!("crash, {reached} got through")
            }
            14 | 15 => {
                let rows = w.c.chat.rows.iter().enumerate();
                let own = rows.filter(|(_, r)| r.role == "user" && r.durable.is_some());
                let own: Vec<usize> = own.map(|(i, _)| i).collect();
                if own.is_empty() || w.c.chat.busy || w.c.phase != Phase::Online {
                    continue;
                }
                let row = own[dice.roll(own.len())];
                let old = w.c.chat.rows[row].text.clone();
                w.c.edit_message(w.c.view_id, row, text.clone(), false);
                texts.push(text.clone());
                format!("edit {old} to {text}")
            }
            16 => {
                let agent = world::AGENTS[dice.roll(2)];
                w.c.new_agent_tab(agent);
                format!("new tab for {agent}")
            }
            17 => {
                let tab = dice.roll(w.c.tabs.len());
                w.c.select(tab);
                format!("select tab {tab}")
            }
            18 => {
                let chats = w.chats();
                if chats.is_empty() {
                    continue;
                }
                let (agent, chat) = chats[dice.roll(chats.len())].clone();
                w.c.open_session_in_new_tab(&agent, &chat);
                format!("open {chat} of {agent}")
            }
            _ => {
                w.switch_machine();
                "other machine".into()
            }
        };
        story.push(told);
        w.save();
        if std::env::var_os("WINGS_TRACE").is_some() {
            println!("-- {}\n{}", story[story.len() - 1], w.describe());
        }
        if let Some(trouble) = &w.trouble {
            return Err(format!("seed {seed}: {trouble}: {story:#?}"));
        }
        for text in &texts {
            let (there, here) = w.copies(text);
            let mut unsent = w.c.unsent().into_iter();
            let on_the_way = unsent.any(|m| m.text.contains(text.as_str()));
            if there + here == 0 && !on_the_way && !w.was_cut(text) {
                return Err(format!(
                    "seed {seed}: {text} is lost: {story:#?}\n{}",
                    w.describe()
                ));
            }
            if there > 1 {
                return Err(format!(
                    "seed {seed}: {text} ran twice: {story:#?}\n{}",
                    w.describe()
                ));
            }
        }
    }
    w.settle();
    w.save();
    w.crash(0);
    for _ in 0..2 {
        w.open_all();
        w.switch_machine();
    }
    w.open_all();
    for text in &texts {
        let (there, here) = w.copies(text);
        if there + here != 1 && !(w.was_cut(text) && there + here == 0) {
            let end = format!("{text} is {there} times in a chat and {here} times here");
            return Err(format!("seed {seed}: {end}: {story:#?}\n{}", w.describe()));
        }
    }
    Ok(())
}

#[test]
fn every_text_exists_once_whatever_happens() {
    let number = |name| std::env::var(name).ok().and_then(|s| s.parse().ok());
    let first: u64 = number("WINGS_SEED").unwrap_or(1);
    let seeds = first..first + number("WINGS_SEEDS").unwrap_or(400);
    let failed: Vec<String> = seeds.filter_map(|s| random_life(s).err()).collect();
    let mut shown = failed.clone();
    shown.sort_by_key(String::len);
    shown.truncate(6);
    assert!(
        failed.is_empty(),
        "{} fail: {}",
        failed.len(),
        shown.join("\n")
    );
}
