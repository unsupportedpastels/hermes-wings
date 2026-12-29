//! What a chat's prompts and replies offer: which controls they show, the prompt editor in the
//! bubble, Restore, and the slash commands that only the app can run.

use std::{collections::HashMap, rc::Rc, time::Duration};
use wings_ui::scale::design;

use gpui::{
    AppContext, BorrowAppContext, Context, Div, Entity, EntityId, Focusable, IntoElement,
    ParentElement, Subscription, Task, WeakEntity, Window,
};
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::{function_signature, strings as s};
use wings_protocol::core::slash_exec_app::AppCommand;
use wings_protocol::core::{Attachment, Client, Phase, Tab};
use wings_shell::model::ToastTone;
use wings_transcript::confirm_dialog::{ConfirmCopy, ConfirmFocus, render_confirm};
use wings_transcript::model::{
    MessageRole, TranscriptAction as Ta, TranscriptMessage, TranscriptState,
};
use wings_transcript::prompt_editor::PromptEditorSlot;
use wings_transcript::turn_facts::full_response;
use wings_ui::Theme;

use crate::composer_menu_glue::open_prompt;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers;
use crate::speech_glue::manual;
use crate::workspace::{WingsWorkspace, cached_panes::redraw_chat};
use crate::workspace_mutations::paste_image::thumbs;
use crate::{content_cards_glue as cc, prefs};

type Ws = WingsWorkspace;
type Cx<'a> = Context<'a, Ws>;

const PINNED_KEY: &str = "hermes.desktop.promptPinned";
/// Below this window width the pin button is always offered (`$widthClass` compact).
const NARROW_PX: f32 = 640.0;
const HEART: &str = "❤️";
const MAX_ADDED_IMAGES: usize = 16;

#[path = "prompt_edit_extra.rs"]
mod extra;
#[path = "prompt_transfer.rs"]
pub(crate) mod transfer;
use extra::{EditImage, add_image, add_picked};

/// A prompt being edited in its bubble.
struct Edit {
    instance: EntityId,
    picking: bool,
    generation: u64,
    binding: u64,
    profile: String,
    session: String,
    stored: String,
    id: String,
    original: String,
    text: String,
    /// Pictures and files added to it, by name. A picked file is read when it is sent.
    images: Vec<EditImage>,
    completions: wings_composer::model::ComposerState,
}

impl Edit {
    fn attach(&mut self, name: String, data: Attachment, cx: &mut Cx<'_>) {
        let id = thumbs::next_edit_id();
        thumbs::schedule_edit_image(id, &data, cx);
        self.images.push(EditImage { id, name, data });
    }
    fn dirty(&self) -> bool {
        !self.images.is_empty() || self.text.trim() != self.original.trim()
    }
    fn can_send(&self) -> bool {
        self.dirty() && (!self.text.trim().is_empty() || !self.images.is_empty())
    }
}

struct Restore {
    view: u64,
    id: String,
}

pub(crate) struct Prompts {
    weak: WeakEntity<Ws>,
    pub(crate) input: Entity<ComposerInput>,
    mount: Rc<EntityId>,
    /// One open editor per chat, so another chat does not end it.
    edits: HashMap<u64, Edit>,
    /// The chat whose editor the input holds.
    pub(crate) shown: Option<u64>,
    pending_focus: bool,
    restore: Option<Restore>,
    dialog_focus: ConfirmFocus,
    /// Ends "Continuing…" once.
    pause_end: Option<Task<()>>,
    /// Debounced gateway slash/mention completion lookup for the shown edit.
    lookup: Option<Task<()>>,
    completion_gen: u64,
    images_named: usize,
}

fn editor(cx: &mut Cx<'_>) -> (Entity<ComposerInput>, Subscription) {
    let weak = cx.weak_entity();
    let input = cx.new(|cx| {
        let mut input = ComposerInput::new(s::ASSISTANT_THREAD_EDIT_MESSAGE, false, cx);
        let id = cx.entity_id();
        input.set_on_paste_image(move |mime, bytes, cx| {
            let _ = weak.update(cx, |ws, cx| add_image(ws, id, mime, bytes, cx));
        });
        input
    });
    let sub = cx.subscribe(&input, |ws, source, event, cx| {
        if source == ws.prompts.input {
            on_input(ws, event, cx);
        }
    });
    (input, sub)
}

pub(crate) fn init(saved: bool, cx: &mut Cx<'_>) -> (Prompts, Subscription, bool) {
    let (input, sub) = editor(cx);
    let unpinned = saved
        && prefs::load_shared_ui_prefs()
            .get(PINNED_KEY)
            .is_some_and(|v| v.trim() == "false");
    let prompts = Prompts {
        weak: cx.weak_entity(),
        mount: Rc::new(input.entity_id()),
        input,
        edits: HashMap::new(),
        shown: None,
        pending_focus: false,
        restore: None,
        dialog_focus: ConfirmFocus::new(cx),
        pause_end: None,
        lookup: None,
        completion_gen: 0,
        images_named: 0,
    };
    (prompts, sub, unpinned)
}

impl Prompts {
    // GPUI can deliver input through a previous frame's handler, even after A → B → A.
    fn retire(&mut self, cx: &mut Cx<'_>) {
        let (input, sub) = editor(cx);
        sub.detach(); // Bound to the lifetime of the new input.
        self.mount = Rc::new(input.entity_id());
        self.input = input;
        self.shown = None;
        self.lookup = None;
    }

    /// The Restore question is open.
    pub(crate) fn is_asking(&self) -> bool {
        self.restore.is_some()
    }
    #[cfg(test)]
    pub(crate) fn forget_question(&mut self) {
        self.restore = None;
    }
}

#[path = "prompt_marks.rs"]
mod marks;
pub(crate) use marks::{Cuts, mark};
use marks::{message_id, row_key};

/// Follows the open chat after each projection. `full` when its messages were made again.
pub(crate) fn project(client: &Client, tab: &Tab, full: bool, transcript: &mut TranscriptState) {
    let ui = &mut transcript.prompt_ui;
    let next = (
        tab.chat.busy,
        client.can_rewrite(tab),
        tab.chat.continuing_for().is_some(),
    );
    if !full && next == (ui.busy, ui.writable, ui.continuing) {
        return;
    }
    (ui.busy, ui.writable, ui.continuing) = next;
    ui.seconds.clear();
    for row in tab
        .rows()
        .iter()
        .filter(|r| wings_protocol::core::chat::Chat::is_turn_start(r))
    {
        if let Some(ms) = tab.chat.turn_time_ms(row.key) {
            let seconds = (ms + 500) / 1000;
            ui.seconds.insert(message_id(row.key), seconds);
        }
    }
    transcript.refresh_facts();
}

fn view(ws: &Ws, cx: &Cx<'_>) -> u64 {
    if !ws.is_live_mode() {
        return 0;
    }
    let shown = crate::workspace::draft_store::displayed_view_id(ws);
    let client = cx.try_global::<Pcg>().map(|g| &g.0);
    shown
        .or_else(|| client.and_then(|c| c.tabs.get(c.selected).map(|t| t.view_id)))
        .unwrap_or(0)
}

/// The chat on screen.
pub(crate) fn shown_tab<'a>(ws: &Ws, client: &'a Client) -> Option<&'a Tab> {
    helpers::displayed_tab(client, crate::workspace::draft_store::displayed_view_id(ws))
}

/// Follows the voice, the open editor and the jobs that can be undone. Repaints only when a control changed.
pub(crate) fn refresh(ws: &mut Ws, cx: &mut Cx<'_>) {
    let window: EntityId = cx.entity_id();
    let (blocked, reading) = manual::state(ws, window, cx);
    // Desktop mounts `ReadAloudButton` unconditionally (`assistant-message.tsx:1649, 1743-1751`);
    // missing audio output or offline state reports a toast on click in `speech_manual::start`.
    let can_read = true;
    let editing = ws.prompts.edits.get(&view(ws, cx)).map(|e| e.id.clone());
    let client = cx.try_global::<Pcg>().map(|g| &g.0);
    let tab = client.and_then(|c| Some((c, shown_tab(ws, c)?)));
    let jobs = tab
        .map(|(c, tab)| crate::job_undo::states(c, tab, cx))
        .unwrap_or_default();
    let ui = &mut ws.workspace.transcript.prompt_ui;
    let next = (blocked, reading, can_read, editing, jobs);
    let last = (
        ui.blocked,
        ui.reading.take(),
        ui.can_read,
        ui.editing.take(),
        std::mem::take(&mut ui.jobs),
    );
    let same = next == last;
    (ui.blocked, ui.reading, ui.can_read, ui.editing, ui.jobs) = next;
    if !same && ws.workspace.transcript.refresh_facts() {
        cx.notify();
    }
}

/// Brings the editor and the controls up to date before a frame.
pub(crate) fn sync(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    crate::slash_flags::drain(ws, view(ws, cx), window, cx);
    run_app_commands(ws, window, cx);
    follow_edit(ws, cx);
    extra::sync_from_client(ws, cx);
    refresh(ws, cx);
    let narrow = design(window.viewport_size().width) < NARROW_PX;
    if ws.workspace.transcript.prompt_ui.narrow != narrow {
        ws.workspace.transcript.prompt_ui.narrow = narrow;
        ws.workspace.transcript.refresh_facts();
    }
    if std::mem::take(&mut ws.prompts.pending_focus) && ws.prompts.shown.is_some() {
        ws.pending_focus_root = false;
        ws.workspace.composer.focused = false;
        let focus = ws.prompts.input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }
    end_pause(ws, cx);
}

/// "Continuing…" ends by itself when nothing continues. One timer, only while it shows.
fn end_pause(ws: &mut Ws, cx: &mut Cx<'_>) {
    if !ws.workspace.transcript.prompt_ui.continuing {
        ws.prompts.pause_end = None;
        return;
    }
    if ws.prompts.pause_end.is_some() || !cx.has_global::<Pcg>() {
        return;
    }
    let client = &cx.global::<Pcg>().0;
    let tab = client.tabs.get(client.selected);
    let left = tab.and_then(|t| t.chat.continuing_for());
    let left = left.unwrap_or_default() + Duration::from_millis(50);
    ws.prompts.pause_end = Some(cx.spawn(async move |weak, cx| {
        cx.background_executor().timer(left).await;
        let _ = weak.update(cx, |ws, cx| {
            ws.prompts.pause_end = None;
            ws.project_client_now(cx);
            cx.notify();
        });
    }));
}

/// Loads the editor of the chat on screen, and ends one whose prompt is gone.
fn follow_edit(ws: &mut Ws, cx: &mut Cx<'_>) {
    let view = view(ws, cx);
    let live = ws.is_live_mode();
    let p = &mut ws.prompts;
    if p.edits.is_empty() && p.shown.is_none() {
        return;
    }
    // A resume can change the input binding without changing the chat itself.
    let mut rebound = false;
    if live && let Some(g) = cx.try_global::<Pcg>() {
        let tabs = &g.0.tabs;
        p.edits.retain(|v, e| {
            let Some(t) = tabs.iter().find(|t| t.view_id == *v) else {
                return false;
            };
            let same = e.generation == ws.live.connection_generation
                && e.profile == t.profile
                && e.stored == t.chat.stored
                && (!e.stored.is_empty() || e.session == t.chat.id);
            if same && (e.binding != t.binding || e.session != t.chat.id) {
                rebound |= p.shown == Some(*v);
                e.binding = t.binding;
                e.session.clone_from(&t.chat.id);
            }
            same
        });
    }
    let t = &ws.workspace.transcript;
    let loaded = !t.session_loading && !t.messages.is_empty();
    let gone = |e: &Edit| loaded && !t.messages.iter().any(|m| m.id == e.id);
    let removed = p.edits.get(&view).is_some_and(gone);
    let want = (!removed && p.edits.contains_key(&view)).then_some(view);
    if !removed && !rebound && p.shown == want {
        return;
    }
    if let Some(old) = p.shown {
        // Changed may still be queued. Drop just the pending preedit before copying.
        if let Some(edit) = p.edits.get_mut(&old) {
            p.input.update(cx, |i, _| {
                i.reset_undo_history();
                i.text().clone_into(&mut edit.text);
            });
            let _ = edit.completions.dismiss_completions();
            edit.completions.completion_answers.waiting = false;
            edit.completions.completion_answers.sent = false;
        }
        p.retire(cx);
    }
    if let Some(id) = want {
        let text = p.edits[&id].text.clone();
        p.input.update(cx, |i, cx| i.set_text(text, cx));
        p.shown = want;
    } else if let Some(edit) = p.edits.remove(&view)
        && edit.dirty()
        && live
    {
        // Another device removed the prompt: keep the change beside this chat's draft.
        cx.update_global::<Pcg, _>(|g, _| g.0.keep_text(view, edit.text));
    }
    // Identical projected rows can otherwise reuse the previous frame's listener.
    redraw_chat(ws, cx);
}

fn on_input(ws: &mut Ws, event: &ComposerInputEvent, cx: &mut Cx<'_>) {
    let p = &mut ws.prompts;
    let Some(edit) = p.shown.and_then(|v| p.edits.get_mut(&v)) else {
        return;
    };
    let blur_closes = !p.pending_focus && !edit.picking && !edit.dirty();
    match event {
        ComposerInputEvent::Changed(text) => {
            let send = edit.can_send();
            edit.text.clone_from(text);
            let send_changed = send != edit.can_send();
            let list_changed = extra::on_changed(ws, cx);
            if send_changed || list_changed {
                redraw_chat(ws, cx);
                cx.notify();
            }
        }
        ComposerInputEvent::Submit(_) => send_edit(ws, cx),
        ComposerInputEvent::Escape => {
            if extra::dismiss_completions(ws, cx) {
                redraw_chat(ws, cx);
                cx.notify();
            } else {
                close_edit(ws, true, cx);
            }
        }
        ComposerInputEvent::FocusChanged(false) if blur_closes => close_edit(ws, false, cx),
        ComposerInputEvent::FocusChanged(false) => {
            if extra::dismiss_completions(ws, cx) {
                redraw_chat(ws, cx);
                cx.notify();
            }
        }
        ComposerInputEvent::OpenSession(v) => _ = cc::open_session_ref(ws, v, cx),
        _ => {}
    }
}

fn close_edit(ws: &mut Ws, focus_root: bool, cx: &mut Cx<'_>) {
    let p = &mut ws.prompts;
    let Some(view) = p.shown else { return };
    p.edits.remove(&view);
    p.retire(cx);
    ws.pending_focus_root |= focus_root;
    refresh(ws, cx);
    cx.notify();
}

fn open_edit(ws: &mut Ws, id: &str, cx: &mut Cx<'_>) {
    follow_edit(ws, cx);
    let user = |m: &&TranscriptMessage| m.id == id && m.role == MessageRole::User;
    let found = ws.workspace.transcript.messages.iter().find(user);
    let Some(row) = found else { return };
    let view = view(ws, cx);
    let open = ws.prompts.edits.get(&view);
    // A different prompt cannot take the place of an unsent change.
    let i = ws.prompts.input.read(cx);
    let clean = |e: &Edit| !e.dirty() && i.marked_range().is_none() && i.text() == e.text;
    if open.is_none_or(|e| e.id != id && clean(e)) {
        if ws.prompts.shown.is_some() {
            ws.prompts.retire(cx);
        }
        let tab = cx.try_global::<Pcg>().and_then(|g| shown_tab(ws, &g.0));
        let edit = Edit {
            instance: ws.prompts.input.entity_id(),
            picking: false,
            generation: ws.live.connection_generation,
            binding: tab.map_or(0, |t| t.binding),
            profile: tab.map(|t| t.profile.clone()).unwrap_or_default(),
            session: tab.map(|t| t.chat.id.clone()).unwrap_or_default(),
            stored: tab.map(|t| t.chat.stored.clone()).unwrap_or_default(),
            id: id.to_owned(),
            original: row.content.clone(),
            text: row.content.clone(),
            images: Vec::new(),
            completions: extra::new_completions(),
        };
        ws.prompts.edits.insert(view, edit);
        follow_edit(ws, cx);
    }
    ws.prompts.pending_focus = true;
    refresh(ws, cx);
    cx.notify();
}

/// Runs prompt `id` again with `text`. False, with nothing changed, when it cannot go out whole.
fn resend(
    ws: &mut Ws,
    id: &str,
    text: Option<String>,
    added: &[EditImage],
    cx: &mut Cx<'_>,
) -> bool {
    let transcript = &ws.workspace.transcript;
    let Some(msg) = transcript.messages.iter().find(|m| m.id == id) else {
        return false;
    };
    let mut images = Vec::new();
    for att in msg.attachments.iter().filter(|a| a.is_image) {
        let Some(image) = transcript.attachment_images.get(&att.id) else {
            let body = format!("{}: {}", s::ASSISTANT_THREAD_ATTACHING_FILE, att.label);
            ws.push_toast(
                s::ASSISTANT_THREAD_EDIT_MESSAGE,
                Some(body),
                ToastTone::Warning,
            );
            cx.notify();
            return false;
        };
        use wings_transcript::model::AttachmentImageFormat as F;
        let ext = match image.format {
            F::Png => "png",
            F::Jpeg => "jpg",
            F::Webp => "webp",
            F::Gif => "gif",
        };
        images.push(Attachment::Bytes {
            name: format!("image-{}.{ext}", images.len() + 1),
            data: image.bytes.to_vec(),
        });
    }
    images.extend(added.iter().map(|img| img.data.clone()));
    let view = view(ws, cx);
    let Some(key) = row_key(id).filter(|_| ws.is_live_mode() && cx.has_global::<Pcg>()) else {
        return false;
    };
    let mut previous = None;
    let sent = cx.update_global::<Pcg, _>(|g, _| {
        if text.is_some() && ws.live.multi_window_pinned {
            previous = helpers::focus_view_guard(&mut g.0, view)?.1;
        }
        let tab = g.0.tabs.iter().find(|t| t.view_id == view)?;
        let ix = tab.rows().iter().position(|r| r.key == key)?;
        let edited = text.is_some();
        let text = text.unwrap_or_else(|| tab.rows()[ix].text.clone());
        Some(g.0.resend_prompt(view, ix, text, images, edited))
    });
    (ws.live.last_timeline_rev, ws.live.last_projection_key) = (None, None);
    ws.project_client_now(cx);
    if previous.is_some() {
        helpers::restore_view_guard(&mut cx.global_mut::<Pcg>().0, previous);
    }
    cx.notify();
    sent == Some(true)
}

fn send_edit(ws: &mut Ws, cx: &mut Cx<'_>) {
    // An action can beat the next draw. Never send into a replacement mount.
    let source = ws.prompts.input.entity_id();
    follow_edit(ws, cx);
    let p = &mut ws.prompts;
    let Some(view) = p.shown else { return };
    let input = p.input.read(cx);
    if p.input.entity_id() != source || input.marked_range().is_some() {
        return;
    }
    let Some(mut edit) = p.edits.remove(&view) else {
        return;
    };
    input.text().clone_into(&mut edit.text);
    if !edit.can_send() {
        if edit.dirty() {
            p.edits.insert(view, edit);
        } else {
            close_edit(ws, false, cx);
        }
        return;
    }
    if !ws.is_live_mode() {
        edit_fixture(ws, &edit);
    } else if !resend(ws, &edit.id, Some(edit.text.clone()), &edit.images, cx) {
        // Offline, read-only or a picture is missing: the change stays where it was made.
        ws.prompts.edits.insert(view, edit);
        return refresh(ws, cx);
    }
    close_edit(ws, true, cx);
}

fn edit_fixture(ws: &mut Ws, edit: &Edit) {
    let ws = &mut ws.workspace;
    let sid = ws.active_session_id.as_deref();
    let rec = sid.and_then(|s| ws.sessions.get_mut(s));
    let shown: &mut Vec<_> = &mut ws.transcript.messages;
    let lists = [shown].into_iter();
    for list in lists.chain(rec.map(|r| &mut r.messages)) {
        if let Some(i) = list.iter().position(|m| m.id == edit.id) {
            list[i].content.clone_from(&edit.text);
            list.truncate(i + 1);
        }
    }
}

/// Handles what the prompt and reply controls send. False for other actions.
pub(crate) fn handle(
    ws: &mut Ws,
    action: &Ta,
    window: Option<&mut Window>,
    cx: &mut Cx<'_>,
) -> bool {
    match action {
        Ta::EditMessage(id) => open_edit(ws, id, cx),
        // Dragging over a prompt selects its text; it does not open it.
        Ta::OpenPrompt(_)
            if ws
                .workspace
                .transcript
                .selection
                .takes_click(window.as_ref().map(|w| w.mouse_position())) => {}
        Ta::OpenPrompt(id) => {
            let live = ws.is_live_mode();
            let ui = &mut ws.workspace.transcript.prompt_ui;
            if ui.writable || !live {
                open_edit(ws, id, cx);
            } else {
                // A prompt that cannot be edited still opens.
                if !ui.opened.remove(id) {
                    ui.opened.insert(id.clone());
                }
                ws.workspace.transcript.refresh_facts();
                cx.notify();
            }
        }
        Ta::SendEdit => send_edit(ws, cx),
        Ta::CancelEdit => close_edit(ws, true, cx),
        Ta::AttachToEdit if !wings_webview::real_web_view_denied() => {
            add_picked(ws, |cx| open_prompt(cx), cx)
        }
        Ta::AttachToEdit => {}
        Ta::RemoveEditImage(i) => {
            let edit = ws.prompts.shown.and_then(|v| ws.prompts.edits.get_mut(&v));
            if let Some(edit) = edit.filter(|e| *i < e.images.len()) {
                edit.images.remove(*i);
            }
            ws.prompts.pending_focus = true;
            cx.notify();
        }
        Ta::StopTurn => {
            let stop = wings_composer::model::ComposerAction::Stop;
            ws.handle_composer_action(stop, cx);
        }
        Ta::RestorePrompt(id) => {
            let view = view(ws, cx);
            ws.prompts.restore = Some(Restore {
                view,
                id: id.clone(),
            });
            if let Some(window) = window {
                window.focus(&ws.prompts.dialog_focus.cancel, cx);
            }
            cx.notify();
        }
        Ta::CopyResponse(id) => {
            if let Some(text) = full_response(&ws.workspace.transcript.messages, id) {
                ws.handle_transcript_action(Ta::CopyCode(text), cx);
            }
        }
        Ta::JobsShown(id) => crate::job_undo::shown(ws, id, cx),
        Ta::UndoJob(job) => crate::job_undo::undo(ws, job, cx),
        Ta::ReadAloud { id, full } => manual::toggle(ws, id, *full, cx),
        Ta::Heart(id) => {
            let messages = &ws.workspace.transcript.messages;
            let on = |m: &&TranscriptMessage| m.id == *id && m.reactions.enabled;
            if messages.iter().any(|m| on(&m)) {
                // The gesture meant the reaction, not the word it selected.
                ws.workspace.transcript.selection.clear();
                ws.react_to_message(id, HEART, cx);
            }
        }
        Ta::TogglePromptPin => {
            let ui = &mut ws.workspace.transcript.prompt_ui;
            ui.unpinned = !ui.unpinned;
            let pinned = !ui.unpinned;
            ws.workspace.transcript.refresh_facts();
            save_pinned(ws, pinned);
            cx.notify();
        }
        _ => return false,
    }
    true
}

fn save_pinned(ws: &mut Ws, pinned: bool) {
    let value = Some(pinned.to_string());
    let shared = &mut ws.secondary.shared_prefs;
    shared.set_entry(PINNED_KEY.to_owned(), value.clone());
    if ws.options.state_preset.is_none()
        && !cfg!(test)
        && !wings_protocol::credentials::os_keychain_denied()
        && let Some(path) = prefs::default_path()
    {
        let updates = [(PINNED_KEY.to_owned(), value)].into_iter().collect();
        let _ = prefs::schedule_shared_ui_prefs_update(&path, &updates);
    }
}

fn answer_restore(ws: &mut Ws, agreed: bool, cx: &mut Cx<'_>) {
    let Some(ask) = ws.prompts.restore.take() else {
        return;
    };
    ws.pending_focus_root = true;
    cx.notify();
    let messages = &ws.workspace.transcript.messages;
    let offered = |m: &TranscriptMessage| m.id == ask.id && m.facts.rewindable;
    // The chat may have changed while the question was open.
    if agreed && ask.view == view(ws, cx) && messages.iter().any(offered) {
        resend(ws, &ask.id, None, &[], cx);
    }
}

/// Runs the turn of reply `id` again when its prompt carried files. False when it had none.
pub(crate) fn regenerate_with_files(ws: &mut Ws, id: &str, cx: &mut Cx<'_>) -> bool {
    let messages = &ws.workspace.transcript.messages;
    let at = messages.iter().position(|m| m.id == id);
    let prompt = at.and_then(|at| {
        messages[..=at]
            .iter()
            .rfind(|m| wings_transcript::turn_facts::is_turn_start(m))
            .filter(|m| m.role == MessageRole::User)
    });
    let Some(id) = prompt
        .filter(|m| !m.attachments.is_empty())
        .map(|m| m.id.clone())
    else {
        return false;
    };
    resend(ws, &id, None, &[], cx);
    true
}

/// Mounts the Restore question over the window.
pub(crate) fn attach(ws: &Ws, root: Div, theme: &Theme, cx: &Cx<'_>) -> Div {
    if ws.prompts.restore.is_none() {
        return root;
    }
    let weak = cx.weak_entity();
    let reply = move |agreed: bool, _: &mut Window, cx: &mut gpui::App| {
        let _ = weak.update(cx, |ws, cx| answer_restore(ws, agreed, cx));
    };
    let copy = ConfirmCopy {
        title: s::ASSISTANT_THREAD_RESTORE_TITLE,
        body: s::ASSISTANT_THREAD_RESTORE_BODY,
        accept: s::ASSISTANT_THREAD_RESTORE_CONFIRM,
    };
    root.children(render_confirm(
        &copy,
        &ws.prompts.dialog_focus,
        theme,
        reply,
    ))
}

/// True when the shown inline prompt editor currently has an open completion popover.
pub(crate) fn completion_open(ws: &Ws) -> bool {
    ws.prompts
        .shown
        .and_then(|v| ws.prompts.edits.get(&v))
        .is_some_and(|e| e.completions.completion_open)
}

/// Refreshes the shown inline prompt editor's emoji popover once the shared index loads.
pub(crate) fn on_emoji_loaded(ws: &mut Ws, cx: &mut Cx<'_>) {
    extra::on_emoji_loaded(ws, cx);
}

#[cfg(test)]
pub(crate) fn slot(ws: &Ws) -> Option<PromptEditorSlot> {
    slot_with_theme(ws, &Theme::dark())
}

/// The editor for this frame, when the prompt being edited belongs to the chat on screen.
pub(crate) fn slot_with_theme(ws: &Ws, theme: &Theme) -> Option<PromptEditorSlot> {
    let edit = ws.prompts.edits.get(&ws.prompts.shown?)?;
    let input = ws.prompts.input.clone();
    use wings_composer::attachments::attachment_preview;
    let preview = |img: &EditImage| attachment_preview(&thumbs::edit_chip_id(img.id));
    Some(PromptEditorSlot {
        mount: Rc::downgrade(&ws.prompts.mount),
        is_composing: Box::new(move |cx| input.read(cx).marked_range().is_some()),
        id: edit.id.clone(),
        input: ws.prompts.input.clone().into_any_element(),
        added: edit.images.iter().map(|img| img.name.clone()).collect(),
        added_previews: edit.images.iter().map(preview).collect(),
        can_send: edit.can_send(),
        wrap: Some(extra::wrap_bubble(ws, edit, theme)),
    })
}

fn run_app_commands(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    if !cx.has_global::<Pcg>() || !ws.is_live_mode() {
        return;
    }
    let view = view(ws, cx);
    let waiting = |t: &Tab| t.view_id == view && !t.replays.app.is_empty();
    if !cx.global::<Pcg>().0.tabs.iter().any(waiting) {
        return;
    }
    let commands = cx.update_global::<Pcg, _>(|g, _| {
        let tab = g.0.tabs.iter_mut().find(|t| t.view_id == view);
        tab.map(|t| std::mem::take(&mut t.replays.app))
            .unwrap_or_default()
    });
    cx.defer_in(window, move |ws, window, cx| {
        for command in commands {
            match command {
                AppCommand::Profile(name) => run_profile(ws, &name, window, cx),
                AppCommand::Wake(word) => run_wake(ws, &word, cx),
            }
        }
        cx.notify();
    });
}

fn run_profile(ws: &mut Ws, name: &str, window: &mut Window, cx: &mut Cx<'_>) {
    let client = &cx.global::<Pcg>().0;
    let known = client.agent_profiles().to_vec();
    if name.is_empty() {
        let current = client.tabs.get(client.selected).map(|t| t.profile.clone());
        let current = current.unwrap_or_default();
        let text = format!(
            "Agent: {current}. Use /profile <name> or the \"New chat\" picker to start a chat with another agent."
        );
        return ws.push_toast(&text, None, ToastTone::Neutral);
    }
    if client.phase != Phase::Online || !known.iter().any(|p| p == name) {
        let text = format!("No agent named “{name}”. Available: {}", known.join(", "));
        return ws.push_toast(s::DESKTOP_UNKNOWN_PROFILE, Some(text), ToastTone::Warning);
    }
    crate::teammate_waits_glue::agent_open::switch_profile(ws, name.to_owned(), window, cx);
    let text = function_signature("desktop.newChatsProfile")
        .and_then(|sig| sig.split_once("=> "))
        .map_or_else(|| name.to_owned(), |(_, t)| t.replace("{name}", name));
    ws.push_toast(&text, None, ToastTone::Success);
}

fn run_wake(ws: &mut Ws, word: &str, cx: &mut Cx<'_>) {
    let listening = crate::wake_glue::listening(cx);
    let toggle = match word {
        "on" => !listening,
        "off" => listening,
        "status" => false,
        _ => true,
    };
    if toggle {
        return ws.toggle_wake_word(cx);
    }
    let state = if listening { "on" } else { "off" };
    ws.push_toast(&format!("Wake word: {state}"), None, ToastTone::Neutral);
}

#[cfg(test)]
#[path = "prompt_glue_tests.rs"]
mod tests;
