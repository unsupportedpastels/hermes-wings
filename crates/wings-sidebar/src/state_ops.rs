use super::{SidebarState, render_flags};
use crate::model::ChatRowModel;

impl SidebarState {
    pub(crate) fn toggle_pin(&mut self, session_id: &str) -> bool {
        let was_pinned = self.pinned.iter().any(|r| r.id == session_id);
        let next_pinned = !was_pinned;
        let mut template: Option<ChatRowModel> = None;

        self.visit_unpinned_rows_mut(|row| {
            if row.id == session_id {
                row.pinned = next_pinned;
                template.get_or_insert_with(|| row.clone());
            }
        });

        if was_pinned {
            self.pinned.retain(|r| r.id != session_id);
            true
        } else if let Some(mut row) = template {
            row.pinned = true;
            self.pinned.push(row);
            true
        } else {
            false
        }
    }

    pub(super) fn delete_session(&mut self, session_id: &str) -> bool {
        let mut removed = false;
        let before_pinned = self.pinned.len();
        self.pinned.retain(|r| r.id != session_id);
        removed |= self.pinned.len() != before_pinned;

        for project in self
            .projects
            .iter_mut()
            .chain(self.agent_projects.values_mut().flatten())
        {
            let had_clusters = !project.clusters.is_empty();
            let cluster_delta = render_flags::prune_clusters(&mut project.clusters, session_id);
            let before = project.sessions.len();
            project.sessions.retain(|r| r.id != session_id);
            let delta = if had_clusters {
                cluster_delta
            } else {
                before - project.sessions.len()
            };
            if delta > 0 {
                project.count = project.count.saturating_sub(delta);
                removed = true;
            }
        }

        for list in std::iter::once(&mut self.clusters).chain(self.agent_clusters.values_mut()) {
            removed |= render_flags::prune_clusters(list, session_id) > 0;
        }
        self.chat_list.search.remove_row(session_id) || removed
    }
}
