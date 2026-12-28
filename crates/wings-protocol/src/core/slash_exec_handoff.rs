//! `/handoff <platform>`: a client action, because the gateway refuses the
//! command through `slash.exec`.
use super::super::*;
use super::{HandoffTarget, Handoffs};

impl Client {
    /// Validates `/handoff` for the current tab and queues it on `handoffs`.
    /// Always returns `true`: the command is consumed even when it is refused.
    pub fn slash_handoff(&mut self, handoffs: &Handoffs, arg: &str) -> bool {
        let platform = arg.trim().to_lowercase();
        if platform.is_empty() {
            let usage = "Usage: /handoff <platform> — choose a destination, such as telegram.";
            self.chat.push("system", usage.into());
        } else if self.phase != Phase::Online {
            let offline = "Offline. Reconnect to the gateway and try again.";
            self.chat.push("system", offline.into());
        } else if self.chat.id.is_empty() {
            // Nothing to hand off yet; never create an empty chat for it.
            self.create_failures.push(CREATE_FAILED_MESSAGE.into());
        } else {
            handoffs.push(HandoffTarget {
                view_id: self.view_id,
                session_id: self.chat.id.clone(),
                platform,
            });
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        HandoffOutcome, handoff_platform_matches, handoff_progress, handoff_timeout_outcome,
    };
    use super::*;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    fn online() -> (Client, UnboundedReceiver<Command>) {
        let (tx, mut rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "http://127.0.0.1:1".into(),
            token: "synthetic-secret".into(),
            profile: "qa".into(),
            oauth: false,
        });
        c.phase = Phase::Online;
        c.chat.id = "s1".into();
        c.chat.stored = "s1".into();
        while rx.try_recv().is_ok() {}
        (c, rx)
    }

    fn next_rpc(rx: &mut UnboundedReceiver<Command>) -> (u64, String, Value) {
        match rx.try_recv().expect("rpc") {
            Command::Rpc { id, method, params } => (id, method, params),
            _ => panic!("expected rpc"),
        }
    }

    fn last(c: &Client) -> &str {
        &c.chat.rows.last().expect("row").text
    }

    #[test]
    fn handoff_slash_queues_only_a_usable_target() {
        let (mut c, mut rx) = online();
        let queue = Handoffs::default();
        assert!(c.slash_handoff(&queue, "  "));
        assert!(last(&c).starts_with("Usage: /handoff"));
        c.phase = Phase::Lost;
        assert!(c.slash_handoff(&queue, "telegram"));
        assert!(last(&c).starts_with("Offline."));
        c.phase = Phase::Online;
        c.chat.id.clear();
        assert!(c.slash_handoff(&queue, "telegram"));
        assert_eq!(c.take_create_failures(), vec![CREATE_FAILED_MESSAGE]);
        assert!(queue.drain().is_empty());

        c.chat.id = "s1".into();
        assert!(c.slash_handoff(&queue.clone(), " Telegram "));
        let want = HandoffTarget {
            view_id: c.view_id,
            session_id: "s1".into(),
            platform: "telegram".into(),
        };
        assert_eq!(queue.drain(), vec![want]);
        assert!(queue.drain().is_empty() && rx.try_recv().is_err());
    }

    #[test]
    fn handoff_rpcs_use_exact_params_and_deliver_replies() {
        let (mut c, mut rx) = online();
        let t = HandoffTarget {
            view_id: c.view_id,
            session_id: "s1".into(),
            platform: "telegram".into(),
        };
        // Another tab in front must not capture the handoff.
        c.new_tab();
        assert_ne!(c.view_id, t.view_id);
        while rx.try_recv().is_ok() {}

        let reply = c.handoff_request(&t).expect("open");
        let (id, method, params) = next_rpc(&mut rx);
        assert_eq!(method, "handoff.request");
        let want = json!({"session_id": "s1", "platform": "telegram", "profile": "qa"});
        assert_eq!(params, want);
        let refusal = "no home channel for synthetic-secret";
        c.event(Event::Result {
            id,
            result: Err(refusal.into()),
        });
        let err = reply.try_recv().unwrap().unwrap_err();
        assert!(err.contains("no home channel") && !err.contains("synthetic-secret"));

        let reply = c.handoff_state(&t).expect("open");
        let (id, method, params) = next_rpc(&mut rx);
        assert_eq!(method, "handoff.state");
        assert_eq!(params, json!({"session_id": "s1", "profile": "qa"}));
        let done = json!({"state": "completed", "platform": "telegram", "error": ""});
        c.event(Event::Result {
            id,
            result: Ok(done.clone()),
        });
        assert_eq!(reply.try_recv().unwrap(), Ok(done));

        c.handoff_fail(&t, "late").expect("open");
        let (_, method, params) = next_rpc(&mut rx);
        assert_eq!(method, "handoff.fail");
        let want = json!({"session_id": "s1", "error": "late", "profile": "qa"});
        assert_eq!(params, want);
    }

    #[test]
    fn handoff_replies_map_to_outcomes() {
        let read = |state: &str, error: &str| {
            handoff_progress(&json!({"state": state, "error": error}), "telegram")
        };
        for moving in ["", "pending", "running", "future-state"] {
            assert_eq!(read(moving, ""), None, "{moving}");
        }
        assert_eq!(read("completed", ""), Some(HandoffOutcome::Completed));
        let failed = |m: &str| Some(HandoffOutcome::Failed(m.into()));
        assert_eq!(read("failed", "boom"), failed("boom"));
        assert_eq!(read("failed", " "), failed("Handoff failed: telegram"));

        let late = json!({"failed": false, "state": "completed"});
        assert_eq!(
            handoff_timeout_outcome(Some(&late)),
            HandoffOutcome::Completed
        );
        let failed = json!({"failed": true, "state": "failed"});
        for reply in [Some(&failed), None] {
            assert_eq!(handoff_timeout_outcome(reply), HandoffOutcome::TimedOut);
        }

        // H3: conflicting explicit platform supersedes instead of crediting wrong target.
        for reply in [
            json!({"state": "completed", "platform": "discord"}),
            json!({"state": "running", "platform": " DISCORD "}),
            json!({"state": "failed", "platform": "discord", "error": "boom"}),
        ] {
            assert_eq!(
                handoff_progress(&reply, "telegram"),
                Some(HandoffOutcome::Superseded),
                "{reply}"
            );
        }
        assert_eq!(
            handoff_progress(
                &json!({"state": "completed", "platform": " Discord "}),
                "discord"
            ),
            Some(HandoffOutcome::Completed)
        );
        assert!(handoff_platform_matches(
            &json!({"state": "completed"}),
            "telegram"
        ));
        assert!(handoff_platform_matches(
            &json!({"state": "completed", "platform": "   "}),
            "telegram"
        ));
        assert!(handoff_platform_matches(
            &json!({"platform": " TeLeGrAm "}),
            " telegram "
        ));
        assert!(!handoff_platform_matches(
            &json!({"platform": "discord"}),
            "telegram"
        ));
    }

    #[test]
    fn handoff_outcome_lands_in_its_own_chat_and_stops_when_closed() {
        let (mut c, mut rx) = online();
        let mut t = HandoffTarget {
            view_id: c.view_id,
            session_id: "s1".into(),
            platform: "telegram".into(),
        };
        c.new_tab();
        while rx.try_recv().is_ok() {}
        assert!(!c.finish_handoff(&t, &HandoffOutcome::Superseded, "late"));
        assert!(c.tabs[0].chat.rows.is_empty());
        assert!(c.finish_handoff(&t, &HandoffOutcome::Completed, "late"));
        let leak = HandoffOutcome::Failed("bad synthetic-secret".into());
        assert!(c.finish_handoff(&t, &leak, "late"));
        assert!(c.finish_handoff(&t, &HandoffOutcome::TimedOut, "late"));
        assert!(c.chat.rows.is_empty(), "front tab stays untouched");
        let texts: Vec<_> = c.tabs[0].chat.rows.iter().map(|r| &r.text).collect();
        assert!(texts[0].contains("Handed off to telegram"));
        assert!(texts[1].starts_with("/handoff\nbad") && !texts[1].contains("synthetic-secret"));
        assert_eq!(texts[2], "/handoff\nlate");

        // The tab now shows a different chat: nothing is sent or written.
        t.session_id = "gone".into();
        assert!(c.handoff_request(&t).is_none() && c.handoff_state(&t).is_none());
        assert!(c.handoff_fail(&t, "x").is_none());
        assert!(!c.finish_handoff(&t, &HandoffOutcome::Completed, "late"));
        assert!(rx.try_recv().is_err());
    }
}
