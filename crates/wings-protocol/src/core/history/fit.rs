//! Learn a page width at each moving edge, not a permanent limit for the chat.
use super::{Page, older::WHOLE_PAGE};

#[derive(Clone, Copy, Default)]
pub(super) enum Load {
    /// A saved or revalidated copy isn't a new size measurement.
    #[default]
    Unknown,
    Escalated,
    Normal {
        rejected: usize,
        light: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Fit {
    pub(super) limit: usize,
    stage: Stage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Steady,
    Light,
    /// Stay narrow through the rest of the smallest rejected slice.
    Hold {
        remaining: usize,
        restore: usize,
    },
    /// An outlier isn't evidence of ordinary row density. Try the minimum, then four.
    Probe {
        restore: usize,
    },
}

impl Fit {
    /// `overlap` is one at the forward edge, where each request repeats the boundary row.
    pub(super) fn next(previous: Option<Self>, page: &Page, overlap: usize) -> Option<Self> {
        use Stage::*;
        let minimum = overlap + 1;
        let Self { limit, stage } = previous.unwrap_or(Self {
            limit: WHOLE_PAGE,
            stage: Steady,
        });
        let restore = match stage {
            Hold { restore, .. } | Probe { restore } => restore,
            _ => limit,
        };
        let light = match page.load {
            Load::Unknown => return previous,
            Load::Escalated => {
                return Some(Self {
                    limit: minimum,
                    stage: Probe { restore },
                });
            }
            Load::Normal { rejected, light } => {
                if let Some(width) = page.fits {
                    return Some(Self {
                        limit: width.max(minimum),
                        stage: Hold {
                            remaining: rejected - width,
                            restore,
                        },
                    });
                }
                light
            }
        };
        let rows = page.ids.len();
        let (limit, stage) = match stage {
            Hold { remaining, .. } => {
                let remaining = remaining.saturating_sub(rows.saturating_sub(overlap));
                if remaining > 0 {
                    (limit, Hold { remaining, restore })
                } else {
                    (limit, Steady)
                }
            }
            _ if !light || rows < limit => (limit, Steady),
            Probe { .. } if limit == minimum && restore > 4 => (4, Probe { restore }),
            Probe { .. } => (restore, Steady),
            // Two full pages using at most a quarter of budget leave room to double.
            // Uniformly dense pages after halving use at least a third.
            Steady => (limit, Light),
            Light => (limit * 2, Steady),
        };
        (limit < WHOLE_PAGE).then_some(Self { limit, stage })
    }
}
