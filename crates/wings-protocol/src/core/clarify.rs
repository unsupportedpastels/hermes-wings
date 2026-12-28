//! Pure inline clarify-question payloads projected by `Tab::clarify_card`.
use super::Decision;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClarifyQuestionItem {
    pub qid: String,
    pub question: String,
    pub choices: Vec<String>,
    pub multi_select: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClarifyCard {
    pub decision: Decision,
    pub is_canonical_single: bool,
    pub questions: Vec<ClarifyQuestionItem>,
    pub waiting: bool,
}

#[cfg(test)]
mod tests {
    use crate::api::{Command, Connection, Event};
    use crate::core::{Client, Phase};
    use serde_json::json;
    use tokio::sync::mpsc::unbounded_channel;

    #[test]
    fn clarify_canonical_skip_sends_empty_answer_and_clears() {
        let (tx, mut rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connection = Some(Connection {
            url: "http://127.0.0.1:1".into(),
            profile: "default".into(),
            ..Default::default()
        });
        c.phase = Phase::Online;
        c.install_snapshot(
            &json!({
                "session_id": "s1",
                "stored_session_id": "s1",
                "subscription_id": "sub1",
                "execution_generation": 4,
                "prompts": [{
                    "kind": "clarify",
                    "prompt_id": "p1",
                    "execution_generation": 4,
                    "question": "Pick one",
                    "choices": ["A", "B"]
                }]
            }),
            false,
        );
        while rx.try_recv().is_ok() {}
        let card = c.tabs[c.selected].clarify_card().expect("clarify card");
        assert!(card.is_canonical_single);
        assert_eq!(card.questions.len(), 1);
        assert_eq!(card.questions[0].choices, vec!["A", "B"]);
        c.answer_for(&card.decision, "");
        let (rpc_id, method, params) = match rx.try_recv().expect("rpc") {
            Command::Rpc { id, method, params } => (id, method, params),
            _ => panic!("unexpected command"),
        };
        assert_eq!(method, "clarify.respond");
        assert_eq!(
            params,
            json!({
                "session_id": "s1",
                "prompt_id": "p1",
                "execution_generation": 4,
                "answer": "",
                "profile": "default"
            })
        );
        c.event(Event::Result {
            id: rpc_id,
            result: Ok(json!({"status": "resolved", "prompt_id": "p1"})),
        });
        assert!(c.tabs[c.selected].clarify_card().is_none());
    }

    #[test]
    fn clarify_guards_stale_generation_mismatched_receipt_and_empty_batch() {
        let (tx, mut rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connection = Some(Connection {
            url: "http://127.0.0.1:1".into(),
            profile: "default".into(),
            ..Default::default()
        });
        c.phase = Phase::Online;
        c.install_snapshot(
            &json!({
                "session_id": "s1",
                "stored_session_id": "s1",
                "subscription_id": "sub1",
                "execution_generation": 3,
                "prompts": [
                    {"kind": "clarify", "prompt_id": "old", "execution_generation": 2, "question": "Old?"},
                    {"kind": "clarify", "prompt_id": "", "execution_generation": 3, "question": "Blank?"},
                    {"kind": "clarify", "prompt_id": "c1", "execution_generation": 3, "question": "Current?"}
                ]
            }),
            false,
        );
        while rx.try_recv().is_ok() {}
        let card = c.tabs[c.selected].clarify_card().expect("card");
        assert_eq!(card.decision.id, json!("c1"));

        // Stale generation blocks reply.
        c.chat.generation = 4;
        c.answer_for(&card.decision, "yes");
        assert!(rx.try_recv().is_err());
        c.chat.generation = 3;

        // Mismatched prompt_id receipt does not clear the card.
        c.answer_for(&card.decision, "yes");
        let id1 = match rx.try_recv().expect("rpc") {
            Command::Rpc { id, method, params } => {
                assert_eq!(method, "clarify.respond");
                assert_eq!(params.as_object().unwrap().len(), 5);
                id
            }
            _ => panic!("unexpected command"),
        };
        c.event(Event::Result {
            id: id1,
            result: Ok(json!({"status": "resolved", "prompt_id": "wrong"})),
        });
        assert!(!c.tabs[c.selected].clarify_card().unwrap().waiting);

        // `already_resolved` clears the card.
        c.answer_for(&card.decision, "yes");
        let id2 = match rx.try_recv().expect("rpc2") {
            Command::Rpc { id, .. } => id,
            _ => panic!("unexpected command"),
        };
        c.event(Event::Result {
            id: id2,
            result: Ok(json!({"status": "already_resolved", "prompt_id": "c1"})),
        });
        assert!(c.tabs[c.selected].clarify_card().is_none());

        // Empty or qid-less batch clarify yields no card.
        c.chat
            .ask(json!("b-empty"), None, false, json!({"questions": []}));
        assert!(c.tabs[c.selected].clarify_card().is_none());
        c.chat.questions.clear();
        c.chat.ask(
            json!("b-no-qid"),
            None,
            false,
            json!({"questions": [{"question": "No id"}]}),
        );
        assert!(c.tabs[c.selected].clarify_card().is_none());
        c.chat.questions.clear();

        // Batch clarify skip / empty sends `{}` (cancel-all); submit sends `{"answers": ...}`.
        for (resp, want) in [
            ("skip", json!({})),
            ("", json!({})),
            ("submit", json!({"answers": {"q1": "A"}})),
        ] {
            c.chat.ask(
                json!("b1"),
                None,
                false,
                json!({
                    "questions": [{"qid": "q1", "question": "Pick", "choices": ["A"], "multi_select": true}],
                    "answers": {"q1": "A"}
                }),
            );
            let card = c.tabs[c.selected].clarify_card().expect("batch card");
            assert!(!card.is_canonical_single);
            assert!(card.questions[0].multi_select);
            c.answer_for(&card.decision, resp);
            match rx.try_recv().expect("reply") {
                Command::Reply { id, result } => {
                    assert_eq!(id, json!("b1"));
                    assert_eq!(result.unwrap(), want);
                }
                _ => panic!("unexpected command"),
            }
            assert!(c.tabs[c.selected].clarify_card().is_none());
        }
    }

    #[test]
    fn clarify_canonical_batch_preserves_questions_across_dual_emit_and_rejects_empty() {
        let (tx, mut rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connection = Some(Connection {
            url: "http://127.0.0.1:1".into(),
            profile: "default".into(),
            ..Default::default()
        });
        c.phase = Phase::Online;
        let questions = json!([{
            "qid": "q1",
            "question": "Q?",
            "choices": ["A", "B"],
            "multi_select": false
        }]);
        c.install_snapshot(
            &json!({
                "session_id": "s1",
                "stored_session_id": "s1",
                "subscription_id": "sub1",
                "execution_generation": 1,
                "prompts": [{
                    "kind": "clarify",
                    "prompt_id": "clr_rich_001",
                    "execution_generation": 1,
                    "questions": questions
                }]
            }),
            false,
        );
        while rx.try_recv().is_ok() {}
        c.event(Event::Request {
            id: json!("clr_rich_001"),
            method: "clarify".into(),
            params: json!({
                "session_id": "s1",
                "profile": "default",
                "questions": [{
                    "qid": "q1",
                    "question": "Q?",
                    "choices": ["A", "B"],
                    "multi_select": false
                }]
            }),
        });
        let card = c.tabs[c.selected].clarify_card().expect("clarify card");
        assert!(!card.is_canonical_single);
        assert_eq!(card.questions.len(), 1);
        assert_eq!(card.questions[0].qid, "q1");
        assert_eq!(card.questions[0].question, "Q?");
        assert_eq!(card.questions[0].choices, vec!["A", "B"]);
        assert!(!card.questions[0].multi_select);
        c.answer_for(&card.decision, "A");
        match rx.try_recv().expect("rpc") {
            Command::Rpc { method, params, .. } => {
                assert_eq!(method, "clarify.respond");
                assert_eq!(
                    params,
                    json!({
                        "session_id": "s1",
                        "prompt_id": "clr_rich_001",
                        "execution_generation": 1,
                        "answer": "A",
                        "profile": "default"
                    })
                );
            }
            _ => panic!("unexpected command"),
        }
        for bad in [
            json!({"questions": []}),
            json!({"questions": [{"question": "No id"}]}),
        ] {
            c.chat.questions.clear();
            c.chat.ask(json!("clr_bad"), Some(1), false, bad);
            assert!(c.tabs[c.selected].clarify_card().is_none());
        }
    }
}
