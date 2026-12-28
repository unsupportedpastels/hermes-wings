//! Things that just happened in a chat and are worth a message outside it. Each window reads what is
//! new for it, so nothing asks and a chat that is opened later does not repeat old news.
use super::*;

/// More than this between two draws is not read by anyone.
const KEPT: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatNews {
    /// A turn failed. `disk_full` when the gateway's disk is the reason.
    Failed { error: String, disk_full: bool },
    /// An approval ran out of time: the kind of its row, and the folder or site.
    ApprovalTimedOut { kind: String, name: String },
    /// A compression that went on in the background is done.
    Compressed(String),
}

#[derive(Default)]
pub struct News {
    told: u64,
    recent: VecDeque<ChatNews>,
}

impl News {
    pub(in crate::core) fn tell(&mut self, news: ChatNews) {
        self.told += 1;
        if self.recent.len() == KEPT {
            self.recent.pop_front();
        }
        self.recent.push_back(news);
    }

    /// How much was told so far.
    pub fn told(&self) -> u64 {
        self.told
    }

    /// What was told after the first `heard` news.
    pub fn since(&self, heard: u64) -> impl Iterator<Item = &ChatNews> {
        let new = usize::try_from(self.told.saturating_sub(heard)).unwrap_or(KEPT);
        self.recent
            .iter()
            .skip(self.recent.len().saturating_sub(new))
    }
}

impl Chat {
    /// `status.update`: a compression that outlived its command ends with this alone
    /// (`gateway-event/status.ts:246`).
    pub(in crate::core) fn note_compression(&mut self, p: &Value) {
        self.compaction.status(p);
        let ended = matches!(field(p, "kind"), "compacted" | "ready");
        if ended && std::mem::take(&mut self.compaction.deferred) {
            let text = field(p, "text").trim();
            let text = if text.is_empty() {
                "Context compression finished"
            } else {
                text
            };
            self.push("system", text.to_owned());
            self.news.tell(ChatNews::Compressed(text.to_owned()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn send(chat: &mut Chat, seq: u64, kind: &str, payload: Value) {
        chat.receive(&json!({"type": kind, "seq": seq, "payload": payload}));
    }

    #[test]
    fn each_reader_hears_every_news_once() {
        let mut news = News::default();
        for i in 0..10 {
            news.tell(ChatNews::Compressed(i.to_string()));
        }
        let texts = |heard| news.since(heard).cloned().collect::<Vec<_>>();
        assert_eq!(texts(9), [ChatNews::Compressed("9".into())]);
        assert!(texts(news.told()).is_empty());
        assert_eq!(texts(0).len(), KEPT);
    }

    #[test]
    fn a_failed_turn_is_news_once_and_says_when_the_disk_is_full() {
        let mut chat = Chat::default();
        send(
            &mut chat,
            1,
            "error",
            json!({"message": "OSError: No space left on device"}),
        );
        let error = "OSError: No space left on device".to_owned();
        let failed = ChatNews::Failed {
            error,
            disk_full: true,
        };
        assert_eq!(chat.news.since(0).collect::<Vec<_>>(), [&failed]);
        let stored = json!({"messages": [{"role": "user", "text": "Hi"}]});
        assert_eq!(Chat::snapshot(&stored).news.told(), 0);
    }

    #[test]
    fn a_compression_is_only_announced_when_its_command_is_over() {
        let mut chat = Chat::default();
        send(&mut chat, 1, "status.update", json!({"kind": "compacting"}));
        send(&mut chat, 2, "status.update", json!({"kind": "compacted"}));
        assert_eq!(chat.news.told(), 0, "an automatic one says nothing");
        chat.compaction.deferred = true;
        send(
            &mut chat,
            3,
            "status.update",
            json!({"kind": "ready", "text": "Shorter now"}),
        );
        send(&mut chat, 4, "status.update", json!({"kind": "ready"}));
        let done = ChatNews::Compressed("Shorter now".into());
        assert_eq!(chat.news.since(0).collect::<Vec<_>>(), [&done]);
        assert_eq!(chat.rows.last().unwrap().text, "Shorter now");
    }
}
