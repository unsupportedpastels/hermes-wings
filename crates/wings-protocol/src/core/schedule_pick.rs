//! Which jobs an answer to a card that lists several keeps (`store/schedule-selection.ts`).
//!
//! The ticks belong to the request, not to what draws it: a card that is drawn again, restored after
//! a reconnect or answered from a system notification sends the selection last shown.
use super::approval_facts::wire_text;
use super::*;
use std::collections::BTreeSet;

/// One job of a card that proposes several.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ApprovalJob {
    /// The job's number in the answer, from 1.
    pub index: u64,
    pub name: String,
    pub summary: String,
}

/// The jobs in an approval payload.
pub(super) fn jobs(data: &Value) -> Vec<ApprovalJob> {
    let job = |job: &Value| {
        Some(ApprovalJob {
            index: job["index"].as_u64()?,
            name: wire_text(&job["name"]).unwrap_or_default(),
            summary: wire_text(&job["summary"]).unwrap_or_default(),
        })
    };
    array(&data["jobs"]).iter().filter_map(job).collect()
}

/// Unticked jobs, by the id of the request.
#[derive(Default)]
pub(super) struct LeftOut(HashMap<String, BTreeSet<u64>>);

impl Tab {
    /// Jobs the user unticked on the card for `q`.
    pub(super) fn left_out(&self, q: &Question) -> Vec<u64> {
        let left = self.replays.left_out.0.get(&q.id.to_string());
        left.into_iter().flatten().copied().collect()
    }

    /// What an answer to question `at` says about its jobs. `None` when it has to say nothing. The
    /// gateway refuses an allow that does not name the jobs it keeps.
    pub(super) fn answer_jobs(&self, at: usize, choice: &str) -> Option<Vec<u64>> {
        let q = self.chat.questions.get(at)?;
        if !q.approval || choice == "deny" {
            return None;
        }
        let (all, left) = (jobs(&q.data), self.left_out(q));
        let kept = all.iter().map(|job| job.index);
        (!all.is_empty()).then(|| kept.filter(|ix| !left.contains(ix)).collect())
    }
}

impl Client {
    /// Ticks or unticks job `index` on the card `decision` stands for. False when it cannot be
    /// answered any more.
    pub fn toggle_job(&mut self, decision: &Decision, index: u64) -> bool {
        let Some(tab) = self.index_of(decision.view) else {
            return false;
        };
        let tab = &mut self.tabs[tab];
        let Some(q) = tab
            .answerable(decision)
            .and_then(|at| tab.chat.questions.get(at))
            .filter(|q| !q.waiting && jobs(&q.data).iter().any(|job| job.index == index))
        else {
            return false;
        };
        let id = q.id.to_string();
        let open: Vec<_> = tab
            .chat
            .questions
            .iter()
            .map(|q| q.id.to_string())
            .collect();
        let left = &mut tab.replays.left_out.0;
        left.retain(|id, _| open.contains(id));
        let left = left.entry(id).or_default();
        if !left.remove(&index) {
            left.insert(index);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::resend::tests::{online, sent};
    use super::*;
    use crate::api::Command;

    fn ask() -> Value {
        json!({"kind": "approval", "approval_kind": "schedule", "description": "Two jobs",
            "choices": ["once", "session", "always", "deny"],
            "jobs": [{"index": 1, "name": "Rent", "summary": "monthly"},
                {"index": 2, "name": "Water", "summary": "daily"}, {"name": "broken"}]})
    }

    #[test]
    fn an_allow_names_the_jobs_and_a_deny_does_not() {
        for (choice, want) in [
            ("once", json!([1, 2])),
            ("session", json!([1, 2])),
            ("deny", Value::Null),
        ] {
            let (mut c, mut rx) = online(json!([]));
            c.chat.ask(json!("p1"), Some(2), true, ask());
            let decision = c.decision().unwrap();
            assert!(c.answer_for(&decision, choice));
            assert_eq!(sent(&mut rx)[0].2["include"], want, "{choice}");
        }
    }

    #[test]
    fn ticks_belong_to_the_request_and_outlive_a_restore() {
        let (mut c, mut rx) = online(json!([]));
        c.chat.ask(json!("p1"), Some(2), true, ask());
        let decision = c.decision().unwrap();
        assert!(c.toggle_job(&decision, 1));
        assert!(
            !c.toggle_job(&decision, 3),
            "a job without a number is not there"
        );
        // The gateway sends the card again after a reconnect.
        c.chat.questions.clear();
        c.chat.ask(json!("p1"), Some(2), true, ask());
        assert_eq!(c.tabs[0].approval_cards()[0].left_out, [1]);
        assert!(c.toggle_job(&decision, 2));
        assert!(!c.answer_for(&decision, "once"), "nothing is ticked");
        assert!(sent(&mut rx).is_empty());
        assert!(c.toggle_job(&decision, 1));
        assert!(c.answer_for(&decision, "always"));
        assert_eq!(sent(&mut rx)[0].2["include"], json!([1]));
        assert!(!c.toggle_job(&decision, 1), "the answer is on its way");
    }

    #[test]
    fn a_direct_request_names_them_too() {
        let (mut c, mut rx) = online(json!([]));
        c.chat.ask(json!("r1"), None, true, ask());
        let decision = c.decision().unwrap();
        c.toggle_job(&decision, 2);
        assert!(c.answer_for(&decision, "once"));
        let Ok(Command::Reply { result: Ok(v), .. }) = rx.try_recv() else {
            panic!("no reply");
        };
        assert_eq!(v, json!({"choice": "once", "all": false, "include": [1]}));
    }
}
