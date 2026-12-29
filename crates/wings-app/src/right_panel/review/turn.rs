//! Open a turn independently of the chat's normal Review scope. The file picker
//! stays attached to the turn, even when one of the other files has no repository.
use super::super::{Scope, follow_scope, in_window, open, run_job};
use super::turn_paths::{Target, absolute};
use super::*;
use crate::content_cards_glue::{Edit, turn_edits};

pub(super) struct Turn {
    pub owner: Scope,
    pub edits: Arc<Vec<Edit>>,
    pub active: Option<usize>,
    pub pending: bool,
}

struct Listed {
    repo: String,
    scope: DiffScope,
    files: Vec<Change>,
    selected: Option<(Change, Vec<DiffLine>)>,
}

enum Answer {
    Git(Listed),
    Capture(usize, Vec<DiffLine>),
    File(usize, String),
    Picker,
    Unavailable(&'static str),
}

/// Prefer the first repository represented in card order for Review. A named
/// click belongs only to that file. Never probe a different device's paths.
fn resolve(
    t: &RestTarget,
    edits: &[Edit],
    click: Option<usize>,
    cwd: &str,
    bases: &[(String, String)],
) -> Answer {
    let targets: Vec<_> = edits
        .iter()
        .enumerate()
        .map(|(i, edit)| {
            if click.is_some_and(|at| at != i) || edit.elsewhere {
                return None;
            }
            let path = absolute(cwd, &edit.path)?;
            Some(Target::resolve(t, &path))
        })
        .collect();
    let repo = targets
        .iter()
        .flatten()
        .find_map(|target| target.repo.as_deref());
    if let Some(repo) = repo {
        let files_here = || {
            targets
                .iter()
                .flatten()
                .filter(|f| f.repo.as_deref() == Some(repo))
        };
        let start = bases
            .iter()
            .find(|(dir, _)| dir == repo)
            .map(|(_, sha)| sha.as_str());
        for scope in [
            DiffScope::Uncommitted,
            DiffScope::LastTurn,
            DiffScope::Branch,
        ] {
            let base = start.filter(|_| scope == DiffScope::LastTurn);
            let Ok(files) = api::list(t, repo, scope, base) else {
                continue;
            };
            let Some(change) = files_here().find_map(|f| f.matches(t, &files)) else {
                continue;
            };
            let selected = if click.is_some() {
                let Ok(lines) = api::diff(t, repo, change, scope, base) else {
                    continue;
                };
                if lines.is_empty() {
                    continue;
                }
                Some((change.clone(), lines))
            } else {
                None
            };
            return Answer::Git(Listed {
                repo: repo.to_owned(),
                scope,
                files,
                selected,
            });
        }
    }
    for (i, edit) in edits.iter().enumerate() {
        if click.is_some_and(|at| at != i)
            || (click.is_none() && targets[i].as_ref().and_then(|f| f.repo.as_deref()) != repo)
        {
            continue;
        }
        if let Some(lines) = capture(edit) {
            return Answer::Capture(i, lines);
        }
    }
    let Some(at) = click else {
        return Answer::Picker;
    };
    match &targets[at] {
        Some(target) => Answer::File(at, target.path.clone()),
        None => Answer::Unavailable(s::EXTERNAL_OPEN_FAILED_MISSING_MESSAGE),
    }
}

fn capture(edit: &Edit) -> Option<Vec<DiffLine>> {
    // Parse edits separately: a later ---/+++ header isn't part of the prior hunk.
    let lines: Vec<_> = edit
        .diffs
        .iter()
        .flat_map(|d| api::parse_diff(d))
        .take(api::MAX_DIFF_LINES)
        .collect();
    lines
        .iter()
        .any(|l| matches!(l.kind, api::LineKind::Added | api::LineKind::Removed))
        .then_some(lines)
}

pub(crate) fn open_at(ws: &mut Ws, path: Option<String>, window: &mut Window, cx: &mut Cx<'_>) {
    let mut edits = turn_edits(&ws.workspace.transcript.messages);
    let click = path.map(|path| {
        edits
            .iter()
            .position(|e| e.path == path)
            .unwrap_or_else(|| {
                edits.push(Edit {
                    path,
                    ..Edit::default()
                });
                edits.len() - 1
            })
    });
    if edits.is_empty() {
        return open(ws, Tool::Review, window, cx);
    }
    begin(ws, Arc::new(edits), click, window, cx);
}

pub(super) fn pick(ws: &mut Ws, at: usize, serial: u64, window: &mut Window, cx: &mut Cx<'_>) {
    let panel = &ws.browser_pane.tools;
    let Some(turn) = &panel.review.turn else {
        return;
    };
    if panel.review.serial != serial
        || turn.edits.get(at).is_none()
        || turn.owner != Scope::capture(ws, cx)
    {
        return;
    }
    let edits = turn.edits.clone();
    begin(ws, edits, Some(at), window, cx);
}

fn begin(
    ws: &mut Ws,
    edits: Arc<Vec<Edit>>,
    click: Option<usize>,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    follow_scope(ws, cx);
    let panel = state(ws);
    let Some(owner) = panel.scope.clone() else {
        return;
    };
    let cwd = owner.cwd.clone();
    let bases = panel.turns.for_scope(&owner);
    let review = &mut panel.review;
    review.leave(cx);
    let serial = review.serial;
    review.generation = owner.generation;
    review.cwd = cwd.clone();
    review.loading = true;
    review.turn = Some(Turn {
        owner,
        edits: edits.clone(),
        active: click,
        pending: true,
    });
    open(ws, Tool::Review, window, cx);
    if let Some(cwd) = cwd
        && run_job(
            ws,
            cx,
            move |t| resolve(t, &edits, click, &cwd, &bases),
            move |_, answer, cx| {
                in_window(cx, move |ws, w, cx| finish(ws, serial, answer, w, cx));
            },
        )
    {
        return;
    }
    let answer = click
        .and_then(|i| {
            capture(&state(ws).review.turn.as_ref()?.edits[i])
                .map(|lines| Answer::Capture(i, lines))
        })
        .unwrap_or(Answer::Unavailable(super::super::view::OFFLINE));
    finish(ws, serial, answer, window, cx);
}

fn finish(ws: &mut Ws, serial: u64, answer: Answer, window: &mut Window, cx: &mut Cx<'_>) {
    let current = Scope::capture(ws, cx);
    let panel = state(ws);
    if panel.front() != Some(Tool::Review) || panel.review.serial != serial {
        return;
    }
    let review = &mut panel.review;
    let Some(turn) = review.turn.as_mut().filter(|t| t.owner == current) else {
        return;
    };
    turn.pending = false;
    review.loading = false;
    review.repo = Some(None);
    match answer {
        Answer::Git(listed) => {
            let key = current.project_key(&listed.repo);
            let draft = review.drafts.remove(&key);
            review.project = Some(key);
            review.cwd = Some(listed.repo.clone());
            review.repo = Some(Some(listed.repo));
            review.auto_scope = Some(listed.scope);
            review.files = listed.files;
            review.read_at = Some(cx.background_executor().now());
            if let Some((change, lines)) = listed.selected {
                let rows = if panel.saved.review.flat {
                    tree::flat(&review.files)
                } else {
                    tree::folders(&review.files, &review.closed)
                };
                if let Some(at) = rows
                    .iter()
                    .position(|r| r.file.is_some_and(|i| review.files[i] == change))
                {
                    review
                        .scroll
                        .scroll_to_item(at, gpui::ScrollStrategy::Center);
                }
                review.selected = Some(Selected::new(change, Some(Arc::new(lines))));
            }
            panel
                .fresh
                .restart(Tool::Review, cx.background_executor().now());
            freshness::note_read(ws, Tool::Review, cx);
            ship::prepare(ws, draft, window, cx);
            ship::refresh(ws, cx);
        }
        Answer::Capture(at, lines) => {
            turn.active = Some(at);
            let edit = &turn.edits[at];
            let change = Change {
                path: edit.path.clone(),
                added: edit.added as u64,
                removed: edit.removed as u64,
                status: 'M',
                staged: false,
            };
            review.selected = Some(Selected::new(change, Some(Arc::new(lines))));
        }
        Answer::File(at, path) => {
            turn.active = Some(at);
            let name = path.rsplit(['/', '\\']).next().unwrap_or(&path).to_owned();
            open(ws, Tool::Files, window, cx);
            files::open_preview(
                ws,
                Entry {
                    name,
                    path,
                    is_dir: false,
                },
                cx,
            );
        }
        Answer::Picker => (),
        Answer::Unavailable(reason) => review.failed = Some(reason.to_owned()),
    }
    cx.notify();
}
