//! Text that leaves outside a chat's own queue, such as a group chat message, passes the same
//! gate. Its sender waits for the answer instead of the gate sending it.
use super::{Ask, Client, SendGate};

/// What to send, or `None` when the message must not go out.
type Verdict = Option<String>;

struct Waiting {
    text: String,
    asked: Option<u64>,
    reply: async_channel::Sender<Verdict>,
}

#[derive(Default)]
pub struct OutsideTexts(Vec<Waiting>);

impl OutsideTexts {
    pub(super) fn any(&self) -> bool {
        !self.0.is_empty()
    }
    pub(super) fn any_unasked(&self) -> bool {
        self.0.iter().any(|w| w.asked.is_none())
    }
    pub(super) fn ask(&mut self, mut number: impl FnMut() -> u64) -> Vec<Ask> {
        self.0.retain(|w| !w.reply.is_closed());
        let unasked = self.0.iter_mut().filter(|w| w.asked.is_none());
        unasked
            .map(|w| {
                let seq = number();
                w.asked = Some(seq);
                Ask {
                    seq,
                    text: w.text.clone(),
                    files: Vec::new(),
                }
            })
            .collect()
    }
    /// Takes the answer to question `seq`; `false` when it is not about one of these texts.
    pub(super) fn answer(&mut self, seq: u64, verdict: Verdict) -> bool {
        let Some(at) = self.0.iter().position(|w| w.asked == Some(seq)) else {
            return false;
        };
        let _ = self.0.remove(at).reply.try_send(verdict);
        true
    }
    /// No handler is left: texts nobody was asked about go out as they are.
    pub(super) fn open(&mut self) {
        self.0.retain(|w| {
            if w.asked.is_none() {
                let _ = w.reply.try_send(Some(w.text.clone()));
            }
            w.asked.is_some()
        });
    }
    /// The page with the handlers is gone. What it was asked about is not sent.
    pub(super) fn lose(&mut self, shut: bool) {
        self.0.retain(|w| {
            let lost = shut || w.asked.is_some();
            if lost {
                let _ = w.reply.try_send(None);
            }
            !lost
        });
    }
}

impl Client {
    /// Asks the plugins about `text`. `None` means no plugin wants to see it: send it at once.
    pub fn ask_text(&mut self, text: &str) -> Option<async_channel::Receiver<Verdict>> {
        if self.send_gate == SendGate::Open {
            return None;
        }
        let (reply, answer) = async_channel::bounded(1);
        if self.send_gate == SendGate::Shut {
            let _ = reply.try_send(None);
        } else {
            self.outside_texts.0.push(Waiting {
                text: text.to_owned(),
                asked: None,
                reply,
            });
        }
        Some(answer)
    }
}
