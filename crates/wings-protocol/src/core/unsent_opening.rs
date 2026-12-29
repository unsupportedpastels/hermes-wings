//! Opening messages have not been handed to the gateway. Keep these local
//! rows through sign-out, but only release them to the same signed-in owner.
use super::*;

const OPENING: &str = "opening:";

impl Client {
    pub(in crate::core) fn opening_identity(&self) -> String {
        let Some(c) = &self.connection else {
            return String::new();
        };
        let Some(owner) = Owner::of(c) else {
            return String::new();
        };
        // Static bearer connections have no account id. Never keep the bearer
        // itself, or depend on a short-lived OAuth or local connection token.
        let binding = if owner.identity.is_empty()
            && !crate::local_gateway::signs(c)
            && crate::ssh_remote::machine_id(c).is_none()
        {
            c.token.as_str()
        } else {
            &owner.identity
        };
        format!(
            "{OPENING}{}",
            short_hash(&[&owner.gateway, binding, &c.profile])
        )
    }

    /// Discard ordinary sign-out work. For an opening row preserve only the
    /// local message, its attachments and reply; never an active send.
    pub fn forget_unsent(&mut self, url: &str) {
        let gateway = crate::credentials::normalize_base_url(url);
        self.stowed
            .retain_mut(|s| s.owner.gateway != gateway || s.keep_opening());
        self.owner.take_if(|o| o.gateway == gateway);
    }
}

impl Stowed {
    fn keep_opening(&mut self) -> bool {
        let old = &mut self.tab;
        let mut work = ClosedTab::for_draft(&old.profile, &old.stored, "", String::new());
        for q in old.unsent.waiting.drain(..) {
            if let Some(identity) = old.unsent.kept.opening.remove(&q.id)
                && identity.starts_with(OPENING)
            {
                self.owner.identity.clone_from(&identity);
                work.unsent.kept.opening.insert(q.id.clone(), identity);
                work.unsent.waiting.push(q);
            }
        }
        self.tab = work;
        !self.tab.unsent.waiting.is_empty()
    }
}

impl SavedMessage {
    pub(super) fn is_opening_message(&self) -> bool {
        self.waiting && self.owner.identity.starts_with(OPENING)
    }
}

impl Collector<'_> {
    pub(super) fn add_waiting(
        &mut self,
        id: &str,
        text: &str,
        files: &[Local],
        reply: Option<&ReplyTo>,
    ) {
        let before = self.out.len();
        self.add(id, text, files, reply);
        self.out[before..].iter_mut().for_each(|m| m.waiting = true);
    }
    pub(super) fn add_local(&mut self, q: &QueuedPrompt, kept: &Kept) {
        let before = self.out.len();
        self.add_waiting(&q.id, &q.text, &q.attachments, q.reply_to.as_ref());
        if let Some(identity) = kept.opening.get(&q.id)
            && let Some(m) = self.out.get_mut(before)
        {
            m.owner.identity.clone_from(identity);
        }
    }
}
