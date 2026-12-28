//! The usage-stats question on a card in the sidebar (`store/usage-stats-offer.ts`).
//!
//! `guidance_glue` holds the question and its answer, for this card and for the bell.

use std::path::Path;
use std::rc::Rc;

use gpui::{Context, Div, Window};
use serde_json::{Map, Value};
use wings_shell::model::GuidanceDialog;
use wings_shell::narrow::Side;
use wings_sidebar::usage_card::{
    UsageCardAction, UsageCardHandler, release_card_art, render_usage_card, with_foot_card,
};
use wings_ui::Theme;

use crate::prefs;
use crate::workspace::WingsWorkspace;

type Ws = WingsWorkspace;

/// `wings-prefs.json` key: the question was put away on this device.
const PUT_AWAY_KEY: &str = "usage_offer_put_away";

/// What became of the question on this device, without an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mark {
    /// The card was closed: the bell asks.
    Deferred,
    /// Cleared from the bell too.
    Cleared,
}

fn mark_value(mark: Mark) -> Value {
    match mark {
        Mark::Deferred => "deferred".into(),
        Mark::Cleared => true.into(),
    }
}

fn mark_at(path: Option<&Path>) -> Option<Mark> {
    let saved = path.and_then(prefs::read_prefs_object)?;
    let value = saved.get(PUT_AWAY_KEY)?;
    [Mark::Deferred, Mark::Cleared]
        .into_iter()
        .find(|mark| mark_value(*mark) == *value)
}

/// Keeps the mark when the other preferences are saved.
pub(crate) fn preserve_put_away(prev: &Map<String, Value>, obj: &mut Map<String, Value>) {
    if let Some(value) = prev.get(PUT_AWAY_KEY) {
        obj.insert(PUT_AWAY_KEY.to_owned(), value.clone());
    }
}

/// Whether the card was closed and whether the question was put away for good, on this device.
pub(crate) fn saved_mark() -> (bool, bool) {
    let mark = mark_at(prefs::default_path().as_deref());
    (mark.is_some(), mark == Some(Mark::Cleared))
}

pub(crate) fn save_mark(mark: Mark) {
    if let Some(path) = prefs::default_path()
        && let Err(err) = save_mark_in(&path, mark)
    {
        eprintln!("hermes-wings: failed to put the usage question away: {err}");
    }
}

fn act(ws: &mut Ws, action: UsageCardAction, window: &mut Window, cx: &mut Context<Ws>) {
    match action {
        UsageCardAction::Share => ws.answer_usage_stats(true, cx),
        UsageCardAction::Decline => ws.answer_usage_stats(false, cx),
        UsageCardAction::Details => {
            ws.open_guidance(crate::notif_items::USAGE_STATS_ID, window, cx);
        }
        UsageCardAction::Later => ws.close_usage_card(cx),
    }
}

fn save_mark_in(path: &Path, mark: Mark) -> std::io::Result<()> {
    prefs::enqueue_key(path, PUT_AWAY_KEY, Some(mark_value(mark)))
}

/// The welcome screens or the tour are up. The question belongs to the moment after them.
fn setting_up(ws: &Ws) -> bool {
    crate::first_run::is_effectively_open(ws) || ws.live.secret_prompts.tour_is_open()
}

/// Decides, before the bell is filled, where the question stands: on the card while the chat sidebar
/// is on screen, in the bell otherwise, as on Desktop. Never both.
pub(crate) fn place(ws: &mut Ws) {
    // Neither asks during setup; `sidebar` leaves the card out as well.
    let early = setting_up(ws);
    let shell = &mut ws.shell;
    let card = !shell.guidance.usage_card_closed && shell.shows(Side::Left);
    shell.guidance.usage_card_shown = shell.guidance.usage_stats_due && (card || early);
}

/// Builds the chat sidebar, with the question at its foot while it is open.
pub(crate) fn sidebar(ws: &mut Ws, theme: &Theme, cx: &mut Context<Ws>) -> Div {
    let sidebar = crate::workspace_mutations::group_chat_glue::build_sidebar_pane(ws, theme, cx);
    let guidance = ws.shell.guidance;
    let hidden = !guidance.usage_card_shown || setting_up(ws);
    if hidden || guidance.open == Some(GuidanceDialog::UsageStats) {
        release_card_art(cx);
        return sidebar;
    }
    let weak = cx.weak_entity();
    let handler: UsageCardHandler = Rc::new(move |action, window, cx| {
        // A click can outlive the window that drew the card.
        let _ = weak.update(cx, |ws, cx| act(ws, action, window, cx));
    });
    let card = render_usage_card(guidance.saving, theme, &handler, cx);
    with_foot_card(sidebar, card, theme)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn putting_it_away_survives_a_restart_and_other_saves() {
        crate::install_test_guards();
        let dir = std::env::temp_dir().join(format!("wings-usage-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wings-prefs.json");
        assert_eq!(mark_at(Some(&path)), None);
        for mark in [Mark::Deferred, Mark::Cleared] {
            save_mark_in(&path, mark).unwrap();
            prefs::save_to(&path, &prefs::UiPrefs::default()).unwrap();
            assert_eq!(mark_at(Some(&path)), Some(mark));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn the_card_shows_only_while_the_question_is_open(cx: &mut gpui::TestAppContext) {
        crate::install_test_guards();
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                crate::LoadedWorkspace::empty(None),
                crate::ConnectionMode::Fixture,
                crate::RuntimeOptions::default(),
                cx,
            )
        });
        let mut cx = gpui::VisualTestContext::from_window(win.into(), cx);
        cx.run_until_parked();
        assert!(cx.debug_bounds("usage-card").is_none());
        let open = |ws: &mut Ws, _: &mut gpui::Window, cx: &mut Context<Ws>| {
            ws.shell.guidance.usage_stats_due = true;
            cx.notify();
        };
        win.update(&mut cx, open).unwrap();
        cx.run_until_parked();
        let (card, list) = (
            cx.debug_bounds("usage-card").expect("the card"),
            cx.debug_bounds("portal-sidebar").expect("the sidebar"),
        );
        assert!(card.top() >= list.bottom(), "the list ends above the card");
        win.update(&mut cx, |ws, w, cx| {
            act(ws, UsageCardAction::Details, w, cx);
            assert_eq!(ws.shell.guidance.open, Some(GuidanceDialog::UsageStats));
            ws.close_guidance(cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.debug_bounds("usage-card").is_some(), "still open");
        win.update(&mut cx, |ws, _, cx| {
            ws.shell.guidance.usage_card_closed = true;
            cx.notify();
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.debug_bounds("usage-card").is_none());
    }
}
