//! Calls about another agent than the socket's own. They are refused before they are sent, so
//! that nothing written for one agent reaches another; the few reads and room calls that a
//! machine answers for all its agents are listed here.
use super::*;

impl Session<'_> {
    /// Whether this call may name an agent that is not the socket's own.
    pub(super) fn may_name_another(&self, method: &str, params: &Value) -> bool {
        let named = params["profile"].as_str().map(str::trim);
        let Some(named) = named.filter(|p| !p.is_empty()) else {
            return false;
        };
        match method {
            // Only the main socket of this window's own machine. The live read
            // names an agent and nothing else (in particular, no session).
            "session.active_list" if params.as_object().is_some_and(|p| p.len() == 1) => {
                self.home && !crate::remote_owner::is_remote(named)
            }
            "inbox.list" => self.ui.slot == 0 && !crate::remote_owner::is_remote(named),
            // A host-wide list returns room authorities on served sibling
            // profiles. Client::group_rpc validates the active roster; keep
            // the explicit owner only on these bound room operations.
            "groups.capabilities" => true,
            "groups.state"
            | "groups.log"
            | "groups.send"
            | "groups.disband"
            | "groups.attachment.upload"
            | "groups.attachment.download"
            | "groups.members.update" => params["room_id"].as_str().is_some_and(|r| !r.is_empty()),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The profile that leaves the socket of `atlas`, or why nothing does.
    fn sent(slot: u64, method: &str, profile: Value) -> Result<Value, String> {
        send(
            slot,
            method,
            json!({"profile":profile, "limit":1, "session_id":"s1"}),
        )
    }

    fn send(slot: u64, method: &str, params: Value) -> Result<Value, String> {
        let (events, rx) = mpsc::channel();
        let ui = Ui {
            events,
            slot,
            wake: std::sync::Arc::new(|| {}),
        };
        let mut s = Session::new(&ui, "atlas".into());
        s.phase = Phase::Open;
        let frame = s.outgoing(Command::Rpc {
            id: 1,
            method: method.into(),
            params,
        });
        if let Some(mut frame) = frame {
            return Ok(frame["params"]["profile"].take());
        }
        let mut event = rx.try_recv().expect("a refusal is told");
        if let Event::Agent { event: inner, .. } = event {
            event = *inner;
        }
        match event {
            Event::Result { result, .. } => Err(result.expect_err("a refusal")),
            _ => panic!("expected the answer of the call"),
        }
    }

    #[test]
    fn only_the_home_socket_can_read_another_agents_live_list() {
        let live = |slot, who| send(slot, "session.active_list", json!({"profile":who}));
        assert_eq!(live(0, "birch"), Ok(json!("birch")));
        assert!(live(1, "birch").is_err());
        assert!(live(0, &crate::remote_owner::encode("other", "birch")).is_err());
        for method in [
            "prompt.submit",
            "session.resume",
            "session.list",
            "approval.respond",
            "approval.pending",
        ] {
            assert!(send(0, method, json!({"profile":"birch"})).is_err());
        }
    }

    #[test]
    fn only_the_home_socket_reads_the_inbox_of_another_agent() {
        const REFUSED: &str = "Request profile does not match the connection";
        assert_eq!(sent(0, "inbox.list", json!("birch")), Ok(json!("birch")));
        assert_eq!(sent(0, "inbox.list", json!("atlas")), Ok(json!("atlas")));
        // The socket of one agent, or of another machine.
        assert_eq!(sent(3, "inbox.list", json!("birch")), Err(REFUSED.into()));
        assert_eq!(sent(3, "inbox.list", json!("atlas")), Ok(json!("atlas")));
        let far = crate::remote_owner::encode("lab", "birch");
        for odd in [
            json!(""),
            json!(" "),
            json!(7),
            json!(["birch"]),
            json!(far),
        ] {
            assert_eq!(sent(0, "inbox.list", odd), Err(REFUSED.into()));
        }
        for method in [
            "inbox.read",
            "prompt.submit",
            "session.list",
            "session.active_list",
            "session.resume",
            "session.interrupt",
            "session.mutate",
            "approval.respond",
            "approval.pending",
            "clarify.respond",
            "config.get",
            "config.set",
            "command.dispatch",
            "slash.exec",
            "projects.tree",
            "projects.project_sessions",
            "subagent.roster",
            "display.status",
        ] {
            assert_eq!(sent(0, method, json!("birch")), Err(REFUSED.into()));
        }
    }
}
