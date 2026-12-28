//! Randomized invariant tests for idempotent canonical group sends.
//! Every message text must appear under at most one `event_id` in the gateway log,
//! never mix with another draft token, and at rest sit either in the gateway log or
//! in a visible box (composer or held-draft strip).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;

use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;
use wings_protocol::api::{ADMITTED_NOTHING, Command};
use wings_protocol::groups_room as gr;

use super::super::super::room_view::attachments::set_staged_attachments;
use super::super::super::room_view::attachments::tests::{reply, upd};
use super::super::super::room_view::parity_tests::{Live, draw, room};
use super::super::send_journal::GroupSendJournalGlobal;
use super::super::{send_room_message_unguarded, stop_room_unguarded};
use super::{
    box_text, drain_all_sends_and_stops, open_second_window, restart_room, sample_manifest,
    temp_dir, type_in,
};
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace::draft_store::DraftStoreGlobal;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn pick(&mut self, n: usize) -> usize {
        (self.next() as usize) % n
    }
}

fn extract_tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| {
            tok.starts_with('M') && tok.len() >= 4 && tok[1..].bytes().all(|b| b.is_ascii_digit())
        })
        .map(str::to_owned)
        .collect()
}

struct MockGateway {
    seed: u64,
    log: BTreeMap<String, String>,
    by_token: HashMap<String, String>,
    allowed: HashSet<String>,
    trace: Vec<String>,
}

impl MockGateway {
    fn new(seed: u64) -> Self {
        Self {
            seed,
            log: BTreeMap::new(),
            by_token: HashMap::new(),
            allowed: HashSet::new(),
            trace: Vec::new(),
        }
    }

    fn note(&mut self, line: String) {
        self.trace.push(line);
    }

    fn dump(&self) -> String {
        self.trace.join("\n")
    }

    fn record(&mut self, eid: &str, text: &str) {
        assert!(
            self.allowed.contains(text),
            "seed={}: mixed/unexpected text sent to gateway: {text:?} (allowed={:?})\n{}",
            self.seed,
            self.allowed,
            self.dump()
        );
        if let Some(prev) = self.log.get(eid) {
            assert_eq!(
                prev,
                text,
                "seed={}: event_id {eid} changed text\n{}",
                self.seed,
                self.dump()
            );
        }
        for tok in extract_tokens(text) {
            if let Some(prev_eid) = self.by_token.get(&tok) {
                assert_eq!(
                    prev_eid,
                    eid,
                    "seed={}: DOUBLE POST of {tok} under {eid} (was {prev_eid})\n{}",
                    self.seed,
                    self.dump()
                );
            }
            self.by_token.insert(tok, eid.to_owned());
        }
        self.log
            .entry(eid.to_owned())
            .or_insert_with(|| text.to_owned());
    }
}

fn collect(
    rx: &mut UnboundedReceiver<Command>,
    sends: &mut Vec<(u64, String, String)>,
    stops: &mut Vec<u64>,
    gw: &mut MockGateway,
) {
    for (id, method, params) in drain_all_sends_and_stops(rx) {
        if method == gr::METHOD_GROUPS_SEND {
            let eid = params["event_id"].as_str().unwrap().to_owned();
            let text = params["payload"]["text"].as_str().unwrap().to_owned();
            gw.note(format!(
                "  wire SEND rpc={id} eid={} text={text:?}",
                &eid[..8]
            ));
            sends.push((id, eid, text));
        } else {
            gw.note(format!("  wire STOP rpc={id}"));
            stops.push(id);
        }
    }
}

fn send_or_retry(
    win: WindowHandle<Ws>,
    vcx: &mut VisualTestContext,
    next_tok: &mut usize,
    gw: &mut MockGateway,
    submitted: &mut BTreeSet<String>,
) {
    let (mut is_pending, mut is_idle, mut is_editing, mut settled_elsewhere) =
        (false, false, false, false);
    let mut current = String::new();
    upd(win, vcx, |ws, cx| {
        let a = ws.group_chats.active_room.as_ref().unwrap();
        is_pending = a.pending_send.is_some();
        is_idle = !a.sending && !a.stopping;
        is_editing = a.editing_send.is_some();
        settled_elsewhere = a.send_hint.as_deref()
            == Some(wings_i18n::generated::strings::BOTS_CANONICAL_SEND_SETTLED_ELSEWHERE);
        current = ws
            .group_chats
            .room_composer
            .as_ref()
            .unwrap()
            .read(cx)
            .text()
            .to_owned();
    });
    if !is_idle {
        return;
    }
    if !is_pending && settled_elsewhere && !current.trim().is_empty() {
        // After "finished elsewhere", the user sees the draft may already have been posted
        // in the other window; don't blindly re-submit the exact already-posted token.
        let already_posted = extract_tokens(&current)
            .iter()
            .any(|t| gw.by_token.contains_key(t));
        if already_posted {
            type_in(win, vcx, "");
            current.clear();
        }
    }
    if !is_pending && !is_editing && current.trim().is_empty() {
        let tok = format!("M{:04}", *next_tok);
        *next_tok += 1;
        type_in(win, vcx, &tok);
        current = tok;
    }
    if !is_pending && !current.trim().is_empty() {
        gw.allowed.insert(current.trim().to_owned());
        for t in extract_tokens(&current) {
            submitted.insert(t);
        }
    }
    let mut ok = false;
    let mut after = String::new();
    upd(win, vcx, |ws, cx| {
        ok = send_room_message_unguarded(ws, cx);
        let a = ws.group_chats.active_room.as_ref().unwrap();
        after = format!(
            "ok={ok} pend={} edit={} held={} hint={:?} box={:?}",
            a.pending_send.as_ref().map_or("-", |p| &p.event_id[..8]),
            a.editing_send.as_deref().map_or("-", |e| &e[..8]),
            a.held_draft.as_ref().map_or("", |h| h.text.as_str()),
            a.send_hint.as_deref(),
            a.draft
        );
    });
    gw.note(format!(
        "send_or_retry pend={is_pending} edit={is_editing} else={settled_elsewhere} cur={current:?} -> {after}"
    ));
}

fn edit_while_sending(
    win: WindowHandle<Ws>,
    vcx: &mut VisualTestContext,
    rng: &mut Rng,
    next_tok: &mut usize,
    submitted: &mut BTreeSet<String>,
) {
    let mut sending_text = None;
    let mut current = String::new();
    upd(win, vcx, |ws, cx| {
        let a = ws.group_chats.active_room.as_ref().unwrap();
        if a.sending {
            sending_text = a.in_flight_send.as_ref().map(|f| f.sent_text.clone());
            current = ws
                .group_chats
                .room_composer
                .as_ref()
                .unwrap()
                .read(cx)
                .text()
                .to_owned();
        }
    });
    let Some(st) = sending_text else {
        return;
    };
    if current == st {
        if rng.pick(2) == 0 {
            type_in(win, vcx, "scratch");
            type_in(win, vcx, &st);
        } else {
            let tok = format!("M{:04}", *next_tok);
            *next_tok += 1;
            type_in(win, vcx, &tok);
            submitted.insert(tok);
        }
    } else {
        let tok = format!("M{:04}", *next_tok);
        *next_tok += 1;
        let next = format!("{current} {tok}");
        type_in(win, vcx, &next);
        submitted.insert(tok);
    }
}

fn answer_random_send(
    vcx: &mut VisualTestContext,
    rng: &mut Rng,
    gw: &mut MockGateway,
    sends: &mut Vec<(u64, String, String)>,
) {
    let idx = rng.pick(sends.len());
    let (rpc_id, eid, text) = sends.remove(idx);
    match rng.pick(4) {
        0 => {
            gw.note(format!(
                "ans rpc={rpc_id} eid={} text={text:?} -> OK",
                &eid[..8]
            ));
            gw.record(&eid, &text);
            reply(
                vcx,
                rpc_id,
                Ok(json!({ "accepted": true, "client_event_id": eid })),
            );
        }
        1 => {
            gw.note(format!(
                "ans rpc={rpc_id} eid={} text={text:?} -> LOST",
                &eid[..8]
            ));
            gw.record(&eid, &text);
            reply(vcx, rpc_id, Err("network lost".into()));
        }
        2 => {
            gw.note(format!(
                "ans rpc={rpc_id} eid={} text={text:?} -> TO",
                &eid[..8]
            ));
            reply(vcx, rpc_id, Err("timeout".into()));
        }
        _ if gw.log.contains_key(&eid) => {
            gw.note(format!(
                "ans rpc={rpc_id} eid={} text={text:?} -> TO(logged)",
                &eid[..8]
            ));
            reply(vcx, rpc_id, Err("timeout".into()));
        }
        _ => {
            gw.note(format!(
                "ans rpc={rpc_id} eid={} text={text:?} -> REF",
                &eid[..8]
            ));
            reply(vcx, rpc_id, Err(format!("refused{ADMITTED_NOTHING}")));
        }
    }
}

fn fresh_room(
    cx: &mut TestAppContext,
    draft_p: &Path,
    journal_p: &Path,
) -> (
    WindowHandle<Ws>,
    VisualTestContext,
    UnboundedReceiver<Command>,
) {
    cx.update(|cx| {
        cx.set_global(DraftStoreGlobal::for_path(draft_p.to_path_buf()));
        cx.set_global(GroupSendJournalGlobal::for_path(journal_p.to_path_buf()));
    });
    let (win, mut vcx, rx) = room(cx, json!({ "running": true }), json!([]));
    vcx.update(|_, cx| {
        cx.set_global(DraftStoreGlobal::for_path(draft_p.to_path_buf()));
        cx.set_global(GroupSendJournalGlobal::for_path(journal_p.to_path_buf()));
    });
    upd(win, &mut vcx, |ws, cx| {
        let a = ws.group_chats.active_room.as_mut().unwrap();
        let rg = a.room_gen;
        a.pending_send = None;
        a.editing_send = None;
        a.held_draft = None;
        a.send_hint = None;
        a.draft_thread = None;
        a.draft.clear();
        a.journal_restored = true;
        a.journal_error = None;
        if let Some(c) = ws.group_chats.room_composer.clone() {
            c.update(cx, |i, cx| i.set_text("", cx));
        }
        set_staged_attachments(ws, rg, Vec::new(), cx);
    });
    vcx.run_until_parked();
    (win, vcx, rx)
}

#[gpui::test]
fn randomized_group_send_every_text_exactly_once(cx: &mut TestAppContext) {
    let _live = Live::on();
    for seed in 1..=25_u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let dir = temp_dir(&format!("rand-{seed}"));
        let (draft_p, journal_p) = (dir.join("drafts.json"), dir.join("sends.json"));
        let (win, mut vcx, mut rx) = fresh_room(cx, &draft_p, &journal_p);
        let mut gw = MockGateway::new(seed);
        let mut sends: Vec<(u64, String, String)> = Vec::new();
        let mut stops: Vec<u64> = Vec::new();
        let mut submitted: BTreeSet<String> = BTreeSet::new();
        let (mut next_tok, mut next_att) = (1_usize, 1_usize);

        for _ in 0..45 {
            match rng.pick(8) {
                0..=2 => send_or_retry(win, &mut vcx, &mut next_tok, &mut gw, &mut submitted),
                3 => edit_while_sending(win, &mut vcx, &mut rng, &mut next_tok, &mut submitted),
                4..=5 if !sends.is_empty() => {
                    answer_random_send(&mut vcx, &mut rng, &mut gw, &mut sends);
                }
                6 => {
                    if !stops.is_empty() && rng.pick(2) == 0 {
                        let sid = stops.remove(rng.pick(stops.len()));
                        if rng.pick(3) == 0 {
                            reply(&mut vcx, sid, Err("stop lost".into()));
                        } else {
                            reply(&mut vcx, sid, Ok(json!({ "cancelled": 0 })));
                        }
                    } else if rng.pick(2) == 0 {
                        upd(win, &mut vcx, |ws, cx| _ = stop_room_unguarded(ws, cx));
                    } else {
                        upd(win, &mut vcx, |ws, cx| {
                            let a = ws.group_chats.active_room.as_ref().unwrap();
                            if !a.sending && a.pending_send.is_none() && a.editing_send.is_none() {
                                let m = sample_manifest(&format!("{next_att:x}"), "f.txt");
                                next_att += 1;
                                set_staged_attachments(ws, a.room_gen, vec![m], cx);
                            }
                        });
                    }
                }
                _ => {
                    gw.note("restart".into());
                    restart_room(win, &mut vcx, &mut rx, &draft_p, &journal_p);
                    upd(win, &mut vcx, |ws, _| {
                        let a = ws.group_chats.active_room.as_ref().unwrap();
                        gw.note(format!(
                            "  after restart pend={} edit={} held={} box={:?}",
                            a.pending_send.as_ref().map_or("-", |p| &p.event_id[..8]),
                            a.editing_send.as_deref().map_or("-", |e| &e[..8]),
                            a.held_draft.as_ref().map_or("", |h| h.text.as_str()),
                            a.draft
                        ));
                    });
                }
            }
            collect(&mut rx, &mut sends, &mut stops, &mut gw);
        }

        for _ in 0..25 {
            while let Some((rpc_id, eid, text)) = sends.pop() {
                gw.record(&eid, &text);
                reply(
                    &mut vcx,
                    rpc_id,
                    Ok(json!({ "accepted": true, "client_event_id": eid })),
                );
            }
            while let Some(sid) = stops.pop() {
                reply(&mut vcx, sid, Ok(json!({ "cancelled": 0 })));
            }
            collect(&mut rx, &mut sends, &mut stops, &mut gw);
            if sends.is_empty() && stops.is_empty() {
                let mut retried = false;
                upd(win, &mut vcx, |ws, cx| {
                    let a = ws.group_chats.active_room.as_ref().unwrap();
                    if a.pending_send.is_some() && !a.sending && !a.stopping {
                        retried = send_room_message_unguarded(ws, cx);
                    }
                });
                collect(&mut rx, &mut sends, &mut stops, &mut gw);
                if !retried && sends.is_empty() {
                    break;
                }
            }
        }
        draw(win, &mut vcx);

        let visible_box = box_text(win, &mut vcx);
        let (mut held_text, mut has_held) = (String::new(), false);
        upd(win, &mut vcx, |ws, _| {
            if let Some(h) = ws
                .group_chats
                .active_room
                .as_ref()
                .unwrap()
                .held_draft
                .as_ref()
            {
                held_text.clone_from(&h.text);
                has_held = !h.is_empty();
            }
        });
        if has_held {
            assert!(vcx.debug_bounds("group-room-held-draft").is_some());
        }
        let mut counts: HashMap<String, usize> = HashMap::new();
        for text in gw.log.values() {
            for t in extract_tokens(text) {
                *counts.entry(t).or_default() += 1;
            }
        }
        for t in extract_tokens(&visible_box)
            .into_iter()
            .chain(extract_tokens(&held_text))
        {
            *counts.entry(t).or_default() += 1;
        }
        for tok in &submitted {
            assert_eq!(
                counts.get(tok).copied().unwrap_or(0),
                1,
                "seed={seed}: token {tok} count != 1 (gw={:?}, box={visible_box:?}, held={held_text:?})\n{}",
                gw.log,
                gw.dump()
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }
}

#[gpui::test]
fn randomized_two_windows_never_double_post(cx: &mut TestAppContext) {
    let _live = Live::on();
    for seed in 1..=10_u64 {
        let mut rng = Rng(seed.wrapping_mul(0x517c_c1b7_2722_0a95));
        let dir = temp_dir(&format!("rand2-{seed}"));
        let (draft_p, journal_p) = (dir.join("drafts.json"), dir.join("sends.json"));
        let (win_a, mut vcx_a, mut rx) = fresh_room(cx, &draft_p, &journal_p);
        let (win_b, mut vcx_b) = open_second_window(cx, &mut rx);
        let mut gw = MockGateway::new(seed + 1000);
        let mut sends: Vec<(u64, String, String)> = Vec::new();
        let mut stops: Vec<u64> = Vec::new();
        let mut submitted: BTreeSet<String> = BTreeSet::new();
        let mut next_tok = 1_usize;

        for _ in 0..35 {
            let pick_a = rng.pick(2) == 0;
            match rng.pick(5) {
                0..=1 => {
                    if pick_a {
                        send_or_retry(win_a, &mut vcx_a, &mut next_tok, &mut gw, &mut submitted);
                    } else {
                        send_or_retry(win_b, &mut vcx_b, &mut next_tok, &mut gw, &mut submitted);
                    }
                }
                2 => {
                    if pick_a {
                        edit_while_sending(
                            win_a,
                            &mut vcx_a,
                            &mut rng,
                            &mut next_tok,
                            &mut submitted,
                        );
                    } else {
                        edit_while_sending(
                            win_b,
                            &mut vcx_b,
                            &mut rng,
                            &mut next_tok,
                            &mut submitted,
                        );
                    }
                }
                _ if !sends.is_empty() => {
                    answer_random_send(&mut vcx_a, &mut rng, &mut gw, &mut sends);
                }
                _ => {}
            }
            collect(&mut rx, &mut sends, &mut stops, &mut gw);
        }
        for _ in 0..25 {
            while let Some((rpc_id, eid, text)) = sends.pop() {
                gw.record(&eid, &text);
                reply(
                    &mut vcx_a,
                    rpc_id,
                    Ok(json!({ "accepted": true, "client_event_id": eid })),
                );
            }
            collect(&mut rx, &mut sends, &mut stops, &mut gw);
            let mut moved = false;
            for (win, vcx) in [(win_a, &mut vcx_a), (win_b, &mut vcx_b)] {
                upd(win, vcx, |ws, cx| {
                    let a = ws.group_chats.active_room.as_ref().unwrap();
                    if a.pending_send.is_some() && !a.sending && !a.stopping {
                        moved |= send_room_message_unguarded(ws, cx);
                    }
                });
            }
            collect(&mut rx, &mut sends, &mut stops, &mut gw);
            if !moved && sends.is_empty() {
                break;
            }
        }
        let mut gw_counts: HashMap<String, usize> = HashMap::new();
        for text in gw.log.values() {
            for t in extract_tokens(text) {
                *gw_counts.entry(t).or_default() += 1;
            }
        }
        let mut draft_counts: HashMap<String, usize> = HashMap::new();
        for (win, vcx) in [(win_a, &mut vcx_a), (win_b, &mut vcx_b)] {
            for t in extract_tokens(&box_text(win, vcx)) {
                *draft_counts.entry(t).or_default() += 1;
            }
            upd(win, vcx, |ws, _| {
                let a = ws.group_chats.active_room.as_ref().unwrap();
                assert!(
                    a.pending_send.is_none(),
                    "seed={seed}: pending left after drain"
                );
                if let Some(h) = a.held_draft.as_ref() {
                    for t in extract_tokens(&h.text) {
                        *draft_counts.entry(t).or_default() += 1;
                    }
                }
            });
        }
        for tok in &submitted {
            let g = gw_counts.get(tok).copied().unwrap_or(0);
            let d = draft_counts.get(tok).copied().unwrap_or(0);
            assert!(
                g <= 1,
                "seed={seed}: two-window token {tok} double-posted ({g})"
            );
            if g == 0 {
                assert_eq!(
                    d, 1,
                    "seed={seed}: unposted two-window token {tok} draft count != 1 ({d})"
                );
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
