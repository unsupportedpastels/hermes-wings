//! What the chats inside a folded project are doing (`PortalCollapsedRollup`): the most urgent
//! mark and a count of each kind, so a question in there is seen without opening it.

use gpui::{Div, InteractiveElement, ParentElement, Styled, div};
use wings_protocol::sidebar_model::SessionDotState as Dot;
use wings_tokens::generated::{font_size, line_height_px};
use wings_ui::Theme;
use wings_ui::scale::px;

use crate::model::{ProjectRowModel, classify_status_indicator};
use crate::rows::{render_status_indicator, status_indicator_color, tabular_nums};

const GAP: f32 = 6.0;
const MARGIN_END: f32 = 4.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Rollup {
    needs_input: usize,
    working: usize,
    running: usize,
    stalled_only: bool,
}

impl Rollup {
    /// Counts the live chats of a folded `project`; `None` when it is open or all is quiet.
    pub(crate) fn of(project: &ProjectRowModel) -> Option<Self> {
        if project.expanded {
            return None;
        }
        let mut sum = Self {
            stalled_only: true,
            ..Self::default()
        };
        let clusters = project.clusters.iter();
        let clustered = clusters.flat_map(|c| std::iter::once(&c.parent).chain(&c.children));
        for row in project.sessions.iter().chain(clustered) {
            match row.effective_dot_state() {
                Dot::NeedsInput => sum.needs_input += 1,
                Dot::Working => {
                    sum.working += 1;
                    sum.stalled_only = false;
                }
                Dot::Stalled => sum.working += 1,
                Dot::Delegating | Dot::Background => sum.running += 1,
                Dot::Unread | Dot::Draft | Dot::Idle => {}
            }
        }
        (sum.needs_input + sum.working + sum.running > 0).then_some(sum)
    }

    const fn dominant(self) -> Dot {
        if self.needs_input > 0 {
            Dot::NeedsInput
        } else if self.working == 0 {
            Dot::Background
        } else if self.stalled_only {
            Dot::Stalled
        } else {
            Dot::Working
        }
    }

    fn parts(self) -> Vec<(Dot, String)> {
        use wings_i18n::agent_menu as copy;
        let counted = [
            (Dot::NeedsInput, self.needs_input, copy::ROLLUP_NEEDS_YOU),
            (Dot::Working, self.working, copy::ROLLUP_WORKING),
            (Dot::Background, self.running, copy::ROLLUP_RUNNING),
        ];
        let some = counted.into_iter().filter(|(_, n, _)| *n > 0);
        some.map(|(kind, n, key)| (kind, copy::rollup(key, n)))
            .collect()
    }

    /// The same for a screen reader.
    pub(crate) fn spoken(self) -> String {
        let parts: Vec<String> = self.parts().into_iter().map(|(_, text)| text).collect();
        parts.join(", ")
    }

    pub(crate) fn render(self, theme: &Theme) -> Div {
        let ink = |kind| {
            status_indicator_color(classify_status_indicator(kind, false), theme)
                .unwrap_or_else(|| theme.sidebar_meta())
        };
        let mut words = div().flex().min_w_0().overflow_hidden().whitespace_nowrap();
        for (at, (kind, text)) in self.parts().into_iter().enumerate() {
            if at > 0 {
                words = words.child(div().text_color(theme.sidebar_meta()).child(" · "));
            }
            words = words.child(div().text_color(ink(kind)).child(text));
        }
        let mark = classify_status_indicator(self.dominant(), false);
        div()
            .debug_selector(|| "sidebar-project-rollup".to_owned())
            .flex()
            .flex_shrink(1.0)
            .min_w_0()
            .items_center()
            .gap(px(GAP))
            .mr(px(MARGIN_END))
            .font_features(tabular_nums())
            .text_size(px(font_size::PORTAL_SIDEBAR_CAPTION))
            .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
            .children(render_status_indicator(mark, theme))
            .child(words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BranchClusterModel, ChatRowModel};

    fn row(dot_state: Dot) -> ChatRowModel {
        ChatRowModel {
            dot_state,
            ..ChatRowModel::default()
        }
    }

    #[test]
    fn a_folded_project_tells_the_most_urgent_first_and_an_open_one_nothing() {
        let mut project = ProjectRowModel {
            sessions: vec![row(Dot::Idle), row(Dot::Unread)],
            ..ProjectRowModel::default()
        };
        assert_eq!(Rollup::of(&project), None);
        project
            .sessions
            .extend([row(Dot::Working), row(Dot::Delegating)]);
        project.clusters = vec![BranchClusterModel {
            children: vec![row(Dot::NeedsInput), row(Dot::Stalled)],
            ..BranchClusterModel::leaf(row(Dot::Idle))
        }];
        let sum = Rollup::of(&project).unwrap();
        assert_eq!(sum.spoken(), "1 needs you, 2 working, 1 running");
        assert_eq!(sum.dominant(), Dot::NeedsInput);
        project.expanded = true;
        assert_eq!(Rollup::of(&project), None);
    }
}
