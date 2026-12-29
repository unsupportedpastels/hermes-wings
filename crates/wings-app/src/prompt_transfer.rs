//! Move only the data. Neither input handlers nor pending file dialogs may
//! follow a prompt into a newly mounted editor.
use super::*;

pub(crate) struct Pending(Edit);

impl Pending {
    pub(crate) fn take(ws: &mut Ws, view: u64, cx: &mut Cx<'_>) -> Option<Self> {
        let p = &mut ws.prompts;
        let mut edit = p.edits.remove(&view)?;
        if p.shown == Some(view) {
            p.input.update(cx, |i, _| {
                i.reset_undo_history();
                i.text().clone_into(&mut edit.text);
            });
            p.retire(cx);
            p.pending_focus = false;
        }
        edit.picking = false;
        edit.completions = extra::new_completions();
        Some(Self(edit))
    }

    pub(crate) fn restore(mut self, ws: &mut Ws, view: u64, cx: &mut Cx<'_>) {
        self.0.instance = ws.prompts.input.entity_id();
        ws.prompts.edits.insert(view, self.0);
        follow_edit(ws, cx);
        refresh(ws, cx);
    }
}
