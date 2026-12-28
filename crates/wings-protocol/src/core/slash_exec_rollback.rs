//! Runs `/rollback` against the session's checkpoints and the `session.save` fallback.
use super::*;
use crate::core::slash_exec::{SlashExec, is_missing_method};

fn is_restored(p: &Pending, view: u64) -> bool {
    p.owner == Some(view)
        && matches!(
            p.action,
            Action::SlashExec(SlashExec::Rollback(RollbackOp::Restored { .. }))
        )
}

impl Client {
    pub(in crate::core) fn send_rollback(&mut self, arg: &str, command: &str) {
        let Some(request) = RollbackRequest::parse(arg) else {
            return self.sys(format!("/rollback\n{ROLLBACK_USAGE}"));
        };
        let session = self.chat.id.clone();
        let (method, params) = (request.method(), request.params(&session));
        let op = RollbackOp::Request {
            request,
            session,
            arg: arg.to_owned(),
            command: command.to_owned(),
        };
        self.slash_rpc(SlashExec::Rollback(op), method, params);
    }

    pub(in crate::core) fn rollback_receipt(&mut self, op: RollbackOp, v: &Value) {
        match op {
            RollbackOp::Request {
                request, session, ..
            } if session == self.chat.id => {
                let text = format!("/rollback\n{}", request.render(v));
                self.sys(text.clone());
                if request.rewound(v) {
                    self.reload_after_rollback(text);
                }
            }
            RollbackOp::SaveOnHost { session } if session == self.chat.id => {
                let path = match field(v, "file") {
                    "" => "(unknown path)",
                    p => p,
                };
                self.sys(format!("/save\nSaved on the gateway host: {path}"));
            }
            _ => {}
        }
    }

    /// The gateway has no `rollback.*`: let it run the command itself, as before.
    pub(in crate::core) fn rollback_missing(&mut self, op: RollbackOp) {
        match op {
            RollbackOp::Request {
                session,
                arg,
                command,
                ..
            } if session == self.chat.id => self.send_slash_exec("rollback", &arg, &command),
            RollbackOp::SaveOnHost { .. } => {
                self.sys("error: this gateway cannot save conversations");
            }
            _ => {}
        }
    }

    pub(in crate::core) fn reload_after_rollback(&mut self, text: String) {
        let before = self.binding;
        self.refresh_chat();
        if self.binding == before || !self.opening() {
            return;
        }
        let binding = self.binding;
        self.next_id += 1;
        let entry = Pending {
            owner: Some(self.view_id),
            action: Action::SlashExec(SlashExec::Rollback(RollbackOp::Restored { binding, text })),
        };
        self.pending.insert(self.next_id, entry);
    }

    /// Shows the restore confirmation again after the reload replaced the transcript, and
    /// clears stale retained rows when `snapshot` reports zero saved rows so an empty tail
    /// is accepted without duplicating the confirmation. Call right after `install_snapshot`.
    pub fn finish_rollback_reload(&mut self, snapshot: &Value) {
        let view = self.view_id;
        let id = self.pending.iter().find(|(_, p)| is_restored(p, view));
        let Some(entry) = id
            .map(|(id, _)| *id)
            .and_then(|id| self.pending.remove(&id))
        else {
            return;
        };
        let Action::SlashExec(SlashExec::Rollback(RollbackOp::Restored { binding, text })) =
            entry.action
        else {
            return;
        };
        if self.chat.id.is_empty() || self.binding != binding {
            return;
        }
        let zero_saved = snapshot["message_count"].as_u64() == Some(0)
            && array(&snapshot["messages"]).is_empty()
            && array(&snapshot["display_messages"]).is_empty();
        if self.history.loading_tail()
            && zero_saved
            && self.in_scope(snapshot)
            && field(snapshot, "session_id") == self.chat.id
        {
            if !self.chat.busy && self.chat.active_user.is_none() && self.chat.stream.is_none() {
                let legacy = self.history.legacy;
                self.history = history::History::default();
                self.history.legacy = legacy;
                let len = self.chat.rows.len();
                self.chat.replace_prefix(len, Vec::new());
                let mut fresh = std::mem::take(&mut self.chat);
                self.chat.id.clone_from(&fresh.id);
                self.chat.stored.clone_from(&fresh.stored);
                self.retain_history(&mut fresh, snapshot);
                self.chat = fresh;
            } else {
                self.history.expected = false;
            }
        }
        // Keep exactly one confirmation row, positioned outside the replaceable tail prefix.
        let pos = self
            .chat
            .rows
            .iter()
            .rposition(|r| r.role == "system" && r.durable.is_none() && r.text == text);
        if self.history.loading_tail() {
            match pos {
                Some(i) if i < self.history.prefix => {
                    let keep_in_place =
                        i + 1 == self.history.prefix && self.chat.rows.len() == self.history.prefix;
                    self.history.prefix -= 1;
                    if !keep_in_place {
                        self.chat.remove_row(i);
                        self.sys(text);
                    }
                }
                Some(_) => {}
                None => self.sys(text),
            }
        } else if pos.is_none() {
            self.sys(text);
        }
    }

    /// Falls back to `session.save` when `session.export` failed with `export_error`.
    /// Returns `false`, sending nothing, unless the gateway lacks `session.export` and
    /// `request` is a plain `/save`.
    pub fn save_session_on_host(
        &mut self,
        view_id: u64,
        request: &SaveRequest,
        export_error: &str,
    ) -> bool {
        if !request.can_save_on_host() || !is_missing_method(export_error) {
            return false;
        }
        let Some(index) = self.index_of(view_id) else {
            return false;
        };
        let mut sent = false;
        self.with_tab(index, |c| {
            if c.phase != Phase::Online || c.chat.id.is_empty() {
                return;
            }
            let session = c.chat.id.clone();
            let params = json!({"session_id": session});
            let op = SlashExec::Rollback(RollbackOp::SaveOnHost { session });
            sent = c.rpc_sent(Action::SlashExec(op), "session.save", params);
        });
        sent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    type Rx = UnboundedReceiver<Command>;

    fn snapshot(messages: Value) -> Value {
        json!({
            "session_id": "s1",
            "stored_session_id": "s1",
            "execution_generation": 2,
            "messages": messages,
        })
    }

    fn online() -> (Client, Rx) {
        let (tx, mut rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "https://host.invalid".into(),
            token: "sec-tok-77".into(),
            profile: "qa".into(),
            oauth: false,
        });
        c.event(Event::Connecting(String::new()));
        c.event(Event::Connected);
        let rows = json!([
            {"role": "user", "text": "one", "row_id": 1},
            {"role": "assistant", "text": "two", "row_id": 2},
            {"role": "user", "text": "three", "row_id": 3},
        ]);
        c.install_snapshot(&snapshot(rows), false);
        while rx.try_recv().is_ok() {}
        (c, rx)
    }

    fn rpcs(rx: &mut Rx) -> Vec<(u64, String, Value)> {
        let mut out = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { id, method, params } = cmd {
                out.push((id, method, params));
            }
        }
        out
    }

    fn run(c: &mut Client, rx: &mut Rx, command: &str) -> (u64, String, Value) {
        assert!(c.execute_slash(command.into()));
        let mut sent = rpcs(rx);
        assert_eq!(sent.len(), 1, "{command}");
        sent.remove(0)
    }

    fn reply(c: &mut Client, id: u64, result: Result<Value, String>) {
        c.event(Event::Result { id, result });
    }

    fn last(c: &Client) -> &str {
        &c.chat.rows.last().unwrap().text
    }

    #[test]
    fn rollback_commands_send_closed_params_or_usage() {
        let (mut c, mut rx) = online();
        let base = |extra: Value| {
            let mut p = json!({"session_id": "s1", "profile": "qa"});
            for (k, v) in extra.as_object().unwrap() {
                p[k] = v.clone();
            }
            p
        };
        for (command, method, extra) in [
            ("/rollback", "rollback.list", json!({})),
            ("/rollback LS", "rollback.list", json!({})),
            ("/rollback diff 2", "rollback.diff", json!({"hash": "2"})),
            (
                "/rollback AbC1",
                "rollback.restore",
                json!({"hash": "AbC1"}),
            ),
            (
                "/rollback 1 src/a b.rs --all",
                "rollback.restore",
                json!({"hash": "1", "file_path": "src/a b.rs", "all": true}),
            ),
            (
                "/rollback 1   src/a  b.rs   --all",
                "rollback.restore",
                json!({"hash": "1", "file_path": "src/a  b.rs", "all": true}),
            ),
            (
                "/rollback 1 src/a\tb.rs --all",
                "rollback.restore",
                json!({"hash": "1", "file_path": "src/a\tb.rs", "all": true}),
            ),
            (
                "/rollback 1 src/a  b.rs",
                "rollback.restore",
                json!({"hash": "1", "file_path": "src/a  b.rs"}),
            ),
            (
                "/rollback 1 src/a--all",
                "rollback.restore",
                json!({"hash": "1", "file_path": "src/a--all"}),
            ),
            (
                "/rollback 1 --all",
                "rollback.restore",
                json!({"hash": "1", "all": true}),
            ),
            (
                "/rollback 1 --all --all",
                "rollback.restore",
                json!({"hash": "1", "all": true}),
            ),
        ] {
            let (_, m, p) = run(&mut c, &mut rx, command);
            assert_eq!((m.as_str(), p), (method, base(extra)), "{command}");
        }
        for bad in [
            "--all",
            "--all 1",
            "list --all",
            "list x",
            "diff",
            "diff --all",
            "diff 1 --all",
            "diff 1 2",
            "1 --all src/a.rs",
            "1 src/a --all b.rs",
        ] {
            assert!(c.execute_slash(format!("/rollback {bad}")));
            assert!(rpcs(&mut rx).is_empty(), "{bad}");
            assert!(last(&c).contains(ROLLBACK_USAGE), "{bad}");
        }
    }

    #[test]
    fn list_and_diff_replies_render() {
        let list = |v: Value| RollbackRequest::List.render(&v);
        assert!(list(json!({"enabled": false})).contains("not enabled"));
        assert!(list(json!({"enabled": true, "checkpoints": null})).contains("No checkpoints"));
        let text = list(json!({"enabled": true, "checkpoints": [
            {"hash": "0123456789ab", "timestamp": "12:00", "message": "before patch"},
            {"hash": "fedc", "timestamp": "", "message": ""},
        ]}));
        assert!(text.contains("\n1. 01234567  12:00  before patch\n2. fedc\n"));

        let (mut c, mut rx) = online();
        let (id, ..) = run(&mut c, &mut rx, "/rollback diff 1");
        reply(&mut c, id, Ok(json!({"stat": "1 file", "diff": "+x"})));
        assert_eq!(last(&c), "/rollback\n1 file\n+x");
        let (id, ..) = run(&mut c, &mut rx, "/rollback diff 1");
        reply(&mut c, id, Ok(json!({"stat": "", "diff": ""})));
        assert_eq!(last(&c), "/rollback\nNo changes since that checkpoint.");
    }

    #[test]
    fn full_restore_reloads_and_confirmation_survives() {
        let (mut c, mut rx) = online();
        let (id, ..) = run(&mut c, &mut rx, "/rollback 1");
        let done = json!({"success": true, "restored_to": "abc", "history_removed": 1});
        reply(&mut c, id, Ok(done));
        let want =
            "/rollback\nRestored checkpoint abc.\nRewound 1 message(s) from this conversation.";
        assert_eq!(last(&c), want);
        let sent = rpcs(&mut rx);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, "session.resume");
        let resumed = snapshot(json!([
            {"role": "user", "text": "one", "row_id": 1},
            {"role": "assistant", "text": "two", "row_id": 2},
        ]));
        reply(&mut c, sent[0].0, Ok(resumed.clone()));
        c.finish_rollback_reload(&resumed);
        c.finish_rollback_reload(&resumed);
        let texts: Vec<&str> = c.chat.rows.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["one", "two", want]);
        assert!(!c.protected(&c.tabs[0]));
    }

    #[test]
    fn confirmation_is_reposted_below_rows_awaiting_the_saved_tail() {
        let count_want = |c: &Client, want: &str| {
            c.chat
                .rows
                .iter()
                .filter(|r| r.role == "system" && r.text == want)
                .count()
        };
        let start_reload = |status: &'static str, body: String| {
            let (mut c, mut rx) = online();
            c.reader.modern = true;
            let server = serve_history(&mut c, status, body);
            let (id, ..) = run(&mut c, &mut rx, "/rollback 1");
            reply(
                &mut c,
                id,
                Ok(json!({"success": true, "history_removed": 1})),
            );
            let want = last(&c).to_owned();
            assert_eq!(count_want(&c, &want), 1, "before reload");
            let sent = rpcs(&mut rx);
            assert_eq!(sent[0].2["omit_messages"], true);
            let mut omitted = snapshot(json!([]));
            omitted["messages_omitted"] = json!(true);
            omitted["message_count"] = json!(2);
            let retained = c.chat.rows.len();
            reply(&mut c, sent[0].0, Ok(omitted.clone()));
            assert!(c.history.loading_tail());
            assert_eq!(c.chat.rows.len(), retained);
            assert_eq!(count_want(&c, &want), 1, "during pending tail");
            c.finish_rollback_reload(&omitted);
            assert!(c.history.expected);
            assert_eq!(c.chat.rows.len(), retained);
            assert_eq!(count_want(&c, &want), 1, "after duplicate finish call");
            assert_eq!(last(&c), want);
            (c, want, retained, server)
        };

        let ok_body = json!({
            "session_id": "s1",
            "profile": "qa",
            "messages": [
                {"id": 1, "role": "user", "content": "one"},
                {"id": 2, "role": "assistant", "content": "two"},
            ],
            "pagination": {
                "limit": 120, "offset": 0, "order": "latest",
                "returned": 2, "has_more": false, "next_cursor": null,
            }
        })
        .to_string();
        let (mut c, want, _, server) = start_reload("200 OK", ok_body);
        pump_tail(&mut c);
        server.join().unwrap();
        assert!(!c.history.loading_tail() && c.history.error.is_none());
        let texts: Vec<&str> = c.chat.rows.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["one", "two", want.as_str()]);
        assert_eq!(count_want(&c, &want), 1, "after tail success");

        let (mut c, want, retained, server) =
            start_reload("500 Internal Server Error", "{}".into());
        pump_tail(&mut c);
        server.join().unwrap();
        assert!(!c.history.loading_tail() && c.history.error.is_some());
        assert_eq!(c.chat.rows.len(), retained);
        assert_eq!(count_want(&c, &want), 1, "after tail failure");
    }

    fn serve_history(
        c: &mut Client,
        status: &'static str,
        body: String,
    ) -> std::thread::JoinHandle<()> {
        use std::{
            io::{Read, Write},
            net::TcpListener,
            time::Duration,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        c.connection.as_mut().unwrap().url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut buf = Vec::new();
            while !buf.ends_with(b"\r\n\r\n") {
                let mut b = [0u8; 1];
                stream.read_exact(&mut b).unwrap();
                buf.push(b[0]);
            }
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
        })
    }

    fn serve_empty_history(c: &mut Client) -> std::thread::JoinHandle<()> {
        let body = json!({
            "session_id": "s1",
            "profile": "qa",
            "messages": [],
            "pagination": {
                "limit": 120,
                "offset": 0,
                "order": "latest",
                "returned": 0,
                "has_more": false,
                "next_cursor": null
            }
        })
        .to_string();
        serve_history(c, "200 OK", body)
    }

    fn pump_tail(c: &mut Client) {
        let (tx, rx) = std::sync::mpsc::channel();
        c.poll_history(move || {
            let _ = tx.send(());
        });
        rx.recv_timeout(std::time::Duration::from_secs(15)).unwrap();
        c.poll_history(|| {});
    }

    #[test]
    fn zero_row_paged_rollback_clears_removed_turns_and_accepts_empty_tail() {
        let (mut c, mut rx) = online();
        c.reader.modern = true;
        let server = serve_empty_history(&mut c);
        let (id, ..) = run(&mut c, &mut rx, "/rollback 1");
        reply(
            &mut c,
            id,
            Ok(json!({"success": true, "restored_to": "root", "history_removed": 3})),
        );
        let want = last(&c).to_owned();
        let sent = rpcs(&mut rx);
        assert_eq!(sent[0].1, "session.resume");
        let mut omitted = snapshot(json!([]));
        omitted["messages_omitted"] = json!(true);
        omitted["message_count"] = json!(0);
        reply(&mut c, sent[0].0, Ok(omitted.clone()));
        c.finish_rollback_reload(&omitted);
        let texts: Vec<&str> = c.chat.rows.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, [want.as_str()]);
        assert!(c.history.loading_tail() && !c.history.expected);
        pump_tail(&mut c);
        server.join().unwrap();
        let texts: Vec<&str> = c.chat.rows.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, [want.as_str()]);
        assert!(!c.history.loading_tail() && c.history.error.is_none() && c.error.is_empty());

        // Ordinary paged reconnect with message_count: 0 still rejects an unexpected empty tail.
        let (mut c, mut rx) = online();
        c.reader.modern = true;
        let server = serve_empty_history(&mut c);
        c.refresh_chat();
        let resume_id = rpcs(&mut rx)[0].0;
        reply(&mut c, resume_id, Ok(omitted.clone()));
        c.finish_rollback_reload(&omitted);
        assert!(c.history.expected && c.chat.rows.len() == 3);
        pump_tail(&mut c);
        server.join().unwrap();
        assert_eq!(c.history.error, Some("History has not arrived yet"));
        assert_eq!(c.chat.rows.len(), 3);
    }

    #[test]
    fn file_restore_and_failures_do_not_reload() {
        for (command, v, want) in [
            (
                "/rollback 1 a.rs",
                json!({"success": true, "restored_to": "abc", "history_removed": 2}),
                "Restored checkpoint abc.",
            ),
            (
                "/rollback 1",
                json!({"success": true, "history_removed": 0, "reason": "kept"}),
                "Restored checkpoint.\nkept",
            ),
            (
                "/rollback 9",
                json!({"success": false, "error": "no such checkpoint", "history_removed": 1}),
                "Rollback failed: no such checkpoint",
            ),
        ] {
            let (mut c, mut rx) = online();
            let (id, ..) = run(&mut c, &mut rx, command);
            reply(&mut c, id, Ok(v));
            assert!(last(&c).contains(want), "{command}: {}", last(&c));
            assert!(rpcs(&mut rx).is_empty(), "{command}");
        }
    }

    #[test]
    fn missing_method_falls_back_and_errors_are_redacted() {
        let (mut c, mut rx) = online();
        let (id, ..) = run(&mut c, &mut rx, "/rollback diff 1");
        reply(&mut c, id, Err("unknown method: rollback.diff".into()));
        let sent = rpcs(&mut rx);
        assert_eq!(sent[0].1, "slash.exec");
        assert_eq!(sent[0].2["command"], "rollback diff 1");

        let (id, ..) = run(&mut c, &mut rx, "/rollback 1");
        reply(&mut c, id, Err("session_busy sec-tok-77".into()));
        assert!(rpcs(&mut rx).is_empty());
        assert_eq!(last(&c), "error: session_busy [redacted]");

        // A reply for a session this tab no longer shows is dropped.
        let (id, ..) = run(&mut c, &mut rx, "/rollback");
        let rows = c.chat.rows.len();
        c.chat.id = "s2".into();
        reply(&mut c, id, Ok(json!({"enabled": false})));
        assert_eq!(c.chat.rows.len(), rows);
    }

    #[test]
    fn save_fallback_needs_missing_export_and_plain_request() {
        let parse = SaveRequest::parse;
        let plain = parse("").unwrap();
        assert!(plain.can_save_on_host() && parse("snapshot").unwrap().can_save_on_host());
        let named = parse("markdown out.md REDACT").unwrap();
        assert_eq!(
            (named.format, named.filename.as_deref(), named.redact),
            ("md", Some("out.md"), true)
        );
        assert!(parse("pdf").is_none() && parse("json a b").is_none());

        let (mut c, mut rx) = online();
        let view = c.view_id;
        let missing = "Method not found: session.export";
        for (arg, err) in [
            ("", "not_found"),
            ("redact", missing),
            ("md", missing),
            ("json a.json", missing),
        ] {
            assert!(!c.save_session_on_host(view, &parse(arg).unwrap(), err));
        }
        assert!(!c.save_session_on_host(view + 99, &plain, missing));
        assert!(rpcs(&mut rx).is_empty());
        assert!(c.save_session_on_host(view, &plain, missing));
        let sent = rpcs(&mut rx);
        assert_eq!(sent[0].1, "session.save");
        assert_eq!(sent[0].2, json!({"session_id": "s1", "profile": "qa"}));
        reply(&mut c, sent[0].0, Ok(json!({"file": "/srv/saved/x.json"})));
        assert_eq!(
            last(&c),
            "/save\nSaved on the gateway host: /srv/saved/x.json"
        );
    }
}
