//! What a screen reader is told about the message box (`portal/use-portal-announcements.ts`).
//!
//! One polite region, written only when something really changed: dictation began or added words,
//! a turn started, a voice conversation changed, a file was added. Typing and streaming never do.

use gpui::{
    App, Bounds, Context, Div, Element, ElementId, GlobalElementId, InspectorElementId, LayoutId,
    ParentElement, Pixels, SharedString, Style, Window,
    accesskit::{Live, Node, Role},
};
use wings_composer::model::{AttachmentChip, ComposerState};
use wings_composer::voice_ui::TalkStatus;
use wings_i18n::{generated::strings as s, templates};

use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Dictation {
    #[default]
    Idle,
    Recording,
    Transcribing,
}

/// The parts of the message box that can be announced.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Seen {
    view: Option<u64>,
    dictation: Dictation,
    /// The message's length when the recording was handed over.
    length: usize,
    busy: bool,
    files: usize,
    /// Status and mute of a running conversation.
    talk: Option<(TalkStatus, bool)>,
}

/// The region of one window.
#[derive(Default)]
pub(crate) struct Announcer {
    seen: Option<Seen>,
    text: SharedString,
}

impl Announcer {
    /// Compares the message box with the last look and keeps what is worth saying. The last of
    /// several changes wins, as in one polite region.
    fn look(&mut self, view: Option<u64>, box_: &ComposerState, agent: &str) -> bool {
        let dictation = if box_.transcribing {
            Dictation::Transcribing
        } else if box_.voice_active {
            Dictation::Recording
        } else {
            Dictation::Idle
        };
        let mut now = Seen {
            view,
            dictation,
            length: box_.text.len(),
            busy: box_.busy,
            files: box_.attachments.len(),
            talk: box_.voice.talk.as_ref().map(|t| (t.status, t.muted)),
        };
        let Some(was) = self.seen.as_mut() else {
            self.seen = Some(now);
            return false;
        };
        // Another chat is not a change in this one.
        if was.view != now.view {
            *was = now;
            return false;
        }
        let was = std::mem::take(was);
        if was.dictation == Dictation::Transcribing && now.dictation == Dictation::Transcribing {
            now.length = was.length;
        }
        let text = changed(&was, &now, box_.attachments.last(), agent);
        self.seen = Some(now);
        text.is_some_and(|text| self.say(text))
    }

    #[cfg(test)]
    pub(crate) fn spoken(&self) -> &str {
        self.text.as_ref()
    }

    /// `false` when the region says so already.
    fn say(&mut self, text: String) -> bool {
        let new = text != self.text.as_ref();
        self.text = text.into();
        new
    }
}

fn changed(was: &Seen, now: &Seen, added: Option<&AttachmentChip>, agent: &str) -> Option<String> {
    let mut text = None;
    match (was.dictation, now.dictation) {
        (Dictation::Idle, Dictation::Recording) => {
            text = Some(s::COMPOSER_DICTATION_STARTED.to_owned());
        }
        // A silent or canceled recording leaves the message as it was.
        (Dictation::Transcribing, Dictation::Idle) if now.length > was.length => {
            text = Some(s::COMPOSER_DICTATION_ADDED.to_owned());
        }
        _ => {}
    }
    if now.busy && !was.busy {
        text = Some(s::COMPOSER_HERMES_WORKING.to_owned());
    }
    match (was.talk, now.talk) {
        (None, Some(_)) => text = Some(templates::agent_listening(agent)),
        (Some(_), None) => text = Some(s::COMPOSER_VOICE_CONVERSATION_ENDED.to_owned()),
        (Some((before, was_muted)), Some((status, muted))) => {
            let turned = |to| status == to && before != to;
            if muted && !was_muted {
                text = Some(templates::agent_muted(agent));
            }
            if !muted && (was_muted || turned(TalkStatus::Listening)) {
                text = Some(templates::agent_listening(agent));
            }
            if turned(TalkStatus::Speaking) {
                text = Some(templates::agent_talking(agent));
            }
        }
        (None, None) => {}
    }
    if now.files > was.files
        && let Some(file) = added
    {
        let name = file.label.rsplit(['/', '\\']).next();
        text = Some(templates::file_added(name.unwrap_or(&file.label)));
    }
    text
}

/// Looks at the message box before it is drawn.
pub(crate) fn sync(ws: &mut WingsWorkspace, _: &mut Context<'_, WingsWorkspace>) {
    let view = displayed_view_id(ws);
    let name = ws.workspace.transcript.agent_name.trim();
    let unnamed = name.is_empty() || name.eq_ignore_ascii_case("default");
    let name = if unnamed { "Hermes" } else { name };
    ws.live.announcer.look(view, &ws.workspace.composer, name);
}

pub(crate) fn attach(ws: &WingsWorkspace, root: Div) -> Div {
    root.child(Region(ws.live.announcer.text.clone()))
}

/// Takes no room and draws nothing; only the accessibility tree has it.
struct Region(SharedString);

impl Element for Region {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some("composer-announcements".into())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn a11y_role(&self) -> Option<Role> {
        Some(Role::Status)
    }

    fn write_a11y_info(&self, node: &mut Node) {
        node.set_live(Live::Polite);
        if !self.0.is_empty() {
            // macOS speaks a live node's value, Windows and Linux its label.
            node.set_value(self.0.as_ref());
            node.set_label(self.0.as_ref());
        }
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            flex_shrink: 0.0,
            ..Style::default()
        };
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use wings_composer::voice_ui::TalkUi;

    use super::*;

    fn said(announcer: &mut Announcer, state: &ComposerState) -> Option<String> {
        let new = announcer.look(Some(1), state, "Ada");
        new.then(|| announcer.text.to_string())
    }

    #[test]
    fn dictation_is_announced_only_when_it_added_words() {
        let (mut a, mut state) = (Announcer::default(), ComposerState::default());
        assert_eq!(said(&mut a, &state), None);
        state.voice_active = true;
        let started = s::COMPOSER_DICTATION_STARTED;
        assert_eq!(said(&mut a, &state).as_deref(), Some(started));
        (state.voice_active, state.transcribing) = (false, true);
        assert_eq!(said(&mut a, &state), None);
        state.transcribing = false;
        assert_eq!(said(&mut a, &state), None, "nothing was heard");

        state.transcribing = true;
        assert_eq!(said(&mut a, &state), None);
        (state.transcribing, state.text) = (false, "hello".into());
        let added = s::COMPOSER_DICTATION_ADDED;
        assert_eq!(said(&mut a, &state).as_deref(), Some(added));
    }

    #[test]
    fn a_conversation_announces_each_change_once() {
        let (mut a, mut state) = (Announcer::default(), ComposerState::default());
        said(&mut a, &state);
        let mut talk = |status, muted| {
            state.voice.talk = Some(TalkUi {
                status,
                muted,
                ..TalkUi::default()
            });
            said(&mut a, &state)
        };
        let listening = Some("Ada is listening".to_owned());
        assert_eq!(talk(TalkStatus::Listening, false), listening);
        assert_eq!(talk(TalkStatus::Listening, false), None);
        assert_eq!(
            talk(TalkStatus::Speaking, false).as_deref(),
            Some("Ada is talking")
        );
        assert_eq!(talk(TalkStatus::Listening, false), listening);
        assert_eq!(
            talk(TalkStatus::Listening, true).as_deref(),
            Some("Ada is muted")
        );
        state.voice.talk = None;
        let ended = s::COMPOSER_VOICE_CONVERSATION_ENDED;
        assert_eq!(said(&mut a, &state).as_deref(), Some(ended));
    }

    #[test]
    fn typing_and_another_chat_say_nothing() {
        let (mut a, mut state) = (Announcer::default(), ComposerState::default());
        said(&mut a, &state);
        state.text = "typed".into();
        assert_eq!(said(&mut a, &state), None);
        state.busy = true;
        assert!(!a.look(Some(2), &state, "Ada"));
        state.busy = false;
        assert!(!a.look(Some(2), &state, "Ada"));
        state.busy = true;
        assert!(a.look(Some(2), &state, "Ada"));
        assert_eq!(a.text.as_ref(), s::COMPOSER_HERMES_WORKING);
    }
}
