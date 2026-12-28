//! What the requests on their way to the gateway carry of the user's words.

use super::*;

impl Tab {
    /// Collects what a request under way carries.
    pub(super) fn collect_action(&self, action: &Action, c: &mut Collector<'_>) {
        match action {
            Action::Submit(id, original) => {
                let original = original.as_deref();
                match original.filter(|o| !o.text.is_empty() || !o.local.is_empty()) {
                    Some(o) => c.add(id, &o.text, &o.local, o.reply_to.as_ref()),
                    None if original.is_some_and(attachments::Original::is_rpc) => {}
                    None => c.add(id, self.sent_text(id), &[], None),
                }
            }
            Action::Steer(steer) => {
                if let Some((id, text, reply)) = steer.unsent_text() {
                    let files = self.queue.canonical.retained_files(id);
                    c.add(id, text, files, reply);
                }
            }
            Action::RewindInterrupt(p) if p.edited || p.stage == RewindStage::Mutate => {
                let (text, files) = match &p.files {
                    Some(f) => f.unsent_parts(&p.text),
                    None => (p.text.clone(), &[][..]),
                };
                let before = c.out.len();
                c.add(&p.submission, &text, files, None);
                if !p.edited
                    && let Some(added) = c.out.get_mut(before)
                {
                    added.source = Some(p.target_message_id);
                }
            }
            Action::Resend(resend) => {
                if let Some((text, files)) = resend.unsent_edit() {
                    c.add("", &text, files, None);
                }
            }
            _ => {}
        }
    }
}
