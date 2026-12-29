//! Keep the attach pending (and stream frames buffered) until a redirected
//! stored ID is shown to belong to the requested chat, on the same agent.
use super::*;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

pub(super) struct Check {
    id: u64,
    result: Value,
    answer: Option<oneshot::Receiver<bool>>,
}

fn on_path(value: &Value, asked: &str, target: &str) -> bool {
    let path = array(&value["path"]);
    value["requested_session_id"] == asked
        && path.first().is_some_and(|v| v == asked)
        && path.last() == Some(&value["session_id"])
        && path.iter().any(|v| v == target)
}

async fn verify(account: Connection, asked: String, target: String) -> bool {
    // A legacy stored chat resolves forward to the latest tip. A canonical
    // chat can instead resolve back to the original logical owner.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut auth = http::AuthState::default();
    for (start, other) in [(&asked, &target), (&target, &asked)] {
        let Ok(mut url) = http::endpoint(&account, start) else {
            return false;
        };
        let Ok(mut segments) = url.path_segments_mut() else {
            return false;
        };
        segments.pop().push("latest-descendant");
        drop(segments);
        let profile = crate::remote_owner::wire_profile(&account.profile);
        url.query_pairs_mut().append_pair("profile", profile);
        if let Ok(body) =
            http::get_async(&account, url, 128 * 1024, None, deadline, &mut auth).await
            && let Ok(v) = serde_json::from_slice::<Value>(&body.bytes)
            && v.get("profile").is_none_or(|p| p == profile)
            && on_path(&v, start, other)
        {
            return true;
        }
    }
    false
}

impl Client {
    fn known_lineage(&self, asked: &str, target: &str, v: &Value) -> bool {
        let named = |node: &Value| {
            field(node, "_lineage_root_id") == asked
                || array(&node["_lineage_ids"]).iter().any(|id| id == asked)
        };
        named(v)
            || named(&v["info"])
            || (!self.list_unconfirmed()
                && self.session_extras.iter().any(|(tip, e)| {
                    let member = |id: &str| {
                        tip == id || e.durable_id == id || e.lineage_ids.iter().any(|s| s == id)
                    };
                    (tip == target || e.durable_id == target) && member(asked)
                }))
    }

    pub(in crate::core) fn defer_redirect(
        &mut self,
        id: u64,
        result: &mut Result<Value, String>,
    ) -> bool {
        let Some(p) = self.pending.get(&id) else {
            return false;
        };
        let Some(i) = p.owner.and_then(|owner| self.index_of(owner)) else {
            return false;
        };
        let tab = &self.tabs[i];
        let (Some(asked), Ok(v)) = (&tab.queue.attaching, result) else {
            return false;
        };
        let target = field(v, "session_id");
        let stored = field(v, "stored_session_id");
        if !matches!(p.action, Action::Resume)
            || tab.slot != self.slot
            || tab.binding != id
            || target.is_empty()
            || (!stored.is_empty() && stored != target)
            || asked == target
            || !self.info_in_scope(v)
            || !self.in_scope(&v["todo_state"])
            || tab.archived_parked
            || archived(v)
        {
            return false;
        }
        if tab.history.redirect.is_some() {
            return true;
        }
        if self.known_lineage(asked, target, v) {
            self.tabs[i].queue.attaching = Some(target.to_owned());
            return false;
        }
        if !self.can_read_tail(asked) {
            return false;
        }
        self.tabs[i].history.redirect = Some(Check {
            id,
            result: v.take(),
            answer: None,
        });
        true
    }

    pub(in crate::core) fn poll_redirects(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        for i in (0..self.tabs.len()).rev() {
            if self
                .tabs
                .get(i)
                .is_some_and(|t| t.history.redirect.is_some())
            {
                self.with_tab(i, |c| c.poll_redirect(wake.clone()));
            }
        }
    }

    fn poll_redirect(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        let Some(mut check) = self.history.redirect.take() else {
            return;
        };
        let id = check.id;
        if self.binding != id
            || !self
                .pending
                .get(&id)
                .is_some_and(|p| p.owner == Some(self.view_id))
        {
            return;
        }
        let target = field(&check.result, "session_id");
        let approved = if let Some(rx) = &mut check.answer {
            match rx.try_recv() {
                Ok(valid) => valid,
                Err(oneshot::error::TryRecvError::Empty) => {
                    self.history.redirect = Some(check);
                    return;
                }
                Err(_) => false,
            }
        } else if let (Some(account), Ok(rt)) = (self.connection.clone(), http::runtime()) {
            let (tx, rx) = oneshot::channel();
            let asked = self
                .queue
                .attaching
                .clone()
                .unwrap_or_else(|| self.chat.stored.clone());
            let target = target.to_owned();
            rt.spawn(async move {
                let _ = tx.send(verify(account, asked, target).await);
                wake();
            });
            check.answer = Some(rx);
            self.history.redirect = Some(check);
            return;
        } else {
            false
        };
        let result = if approved {
            if let Some(sid) = self.queue.attaching.as_mut() {
                target.clone_into(sid);
            }
            Ok(check.result)
        } else {
            Err("Hermes could not confirm this chat.".into())
        };
        self.reduce(Event::Result { id, result });
    }
}

pub(in crate::core) fn archived(v: &Value) -> bool {
    [v, &v["info"]]
        .iter()
        .any(|node| node["archived"] == true || node["archived"] == 1)
}

impl Client {
    pub(in crate::core) fn reject_archived_opening(&mut self, v: &Value) -> bool {
        if !self.waiting_for_attach() || !(self.archived_parked || archived(v)) {
            return false;
        }
        self.failed(Action::Resume, "Chat archived");
        true
    }

    pub(in crate::core) fn refused_opening(&mut self, message: &str) -> bool {
        if self.history.retrying_resume() || !self.return_opening_input() {
            return false;
        }
        let why = if message == "Chat archived" {
            "This chat was archived."
        } else if gone_chat::says_gone(message) || message.contains("session_not_found") {
            "Hermes could not find this chat."
        } else {
            "Hermes could not confirm this chat."
        };
        self.error = format!("{why} Your message was not sent.");
        self.unsent_rev += 1;
        true
    }
}
