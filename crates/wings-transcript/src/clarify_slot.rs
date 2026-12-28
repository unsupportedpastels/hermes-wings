//! Inline free-text slot injection for Clarify "Other" / open-ended questions.
//!
//! Keeps the resting clarify `Div` pixel-identical when inactive and un-drafted,
//! while letting the host (`wings-app`) inject a single `AnyElement` (wrapping
//! `Entity<ComposerInput>`) without adding a lateral leaf-crate dependency.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::rc::Rc;
use wings_ui::scale::{design, px};

#[cfg(test)]
use gpui::ScrollHandle;
use gpui::{
    AnyElement, App, Div, ElementId, InteractiveElement, MouseButton, MouseDownEvent,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
};
use wings_i18n::generated::strings;
use wings_tokens::generated::radius;
use wings_ui::{Theme, controls::keycap};

use crate::far_blocks;
use crate::hover::ChipBoundsMap;
use crate::model::{ActionHandler, ClarifyCardModel, TranscriptAction, TranscriptState};
use crate::widgets::{
    ClarifyRowState, ScrollPillState, action_hover_fill, build_clarify_input_box,
    build_clarify_key_badge, render_clarify_card_with_handler, split_recommended,
};
use crate::windowing::{Viewport, WindowMetrics};

const CLARIFY_PICK_PREFIX: char = '\x1e';
const CLARIFY_STATE_PREFIX: char = '\x1f';
/// Ordered `(qid, selected_choices)` entries packed inside `clarify_selections[card_id]`.
pub type ClarifyEntries = Vec<(String, Vec<String>)>;

/// Encodes a structured `(qid, choice, multi_select)` pick inside `SelectClarify`'s second field.
pub fn encode_clarify_pick(qid: &str, choice: &str, multi: bool) -> String {
    let mode = if multi { 'm' } else { 's' };
    format!("{CLARIFY_PICK_PREFIX}{mode}:{}:{qid}{choice}", qid.len())
}

pub(crate) fn decode_clarify_pick(raw: &str) -> Option<(bool, &str, &str)> {
    let (mode, rest) = raw.strip_prefix(CLARIFY_PICK_PREFIX)?.split_once(':')?;
    let multi = matches!(mode, "m");
    if !multi && mode != "s" {
        return None;
    }
    let (len_s, tail) = rest.split_once(':')?;
    let qlen: usize = len_s.parse().ok()?;
    Some((multi, tail.get(..qlen)?, tail.get(qlen..)?))
}

pub(crate) fn encode_clarify_state(entries: &ClarifyEntries) -> String {
    let mut out = String::from(CLARIFY_STATE_PREFIX);
    for (qid, choices) in entries {
        for c in choices {
            let _ = write!(out, "{}:{}:{qid}{c}", qid.len(), c.len());
        }
    }
    out
}

/// Decodes a structured `clarify_selections` value; returns `None` for legacy scalar strings.
pub fn decode_clarify_state(raw: &str) -> Option<ClarifyEntries> {
    let mut rest = raw.strip_prefix(CLARIFY_STATE_PREFIX)?;
    let mut entries: ClarifyEntries = Vec::new();
    while !rest.is_empty() {
        let (ql, tail) = rest.split_once(':')?;
        let (cl, tail) = tail.split_once(':')?;
        let (qlen, clen): (usize, usize) = (ql.parse().ok()?, cl.parse().ok()?);
        let (qid, after_q) = (tail.get(..qlen)?, tail.get(qlen..)?);
        let choice = after_q.get(..clen)?;
        rest = after_q.get(clen..)?;
        if let Some((_, list)) = entries.iter_mut().find(|(k, _)| k == qid) {
            list.push(choice.to_owned());
        } else {
            entries.push((qid.to_owned(), vec![choice.to_owned()]));
        }
    }
    Some(entries)
}

/// Maximum scrollable height for an active inline clarify input (`max-h-40` / `160px`).
pub(crate) const CLARIFY_INPUT_MAX_HEIGHT_PX: f32 = 160.0;

/// Host-injected text-input element mounted inside the matching clarify free-text box.
pub struct ClarifyInputSlot {
    pub card_id: String,
    pub qid: String,
    pub element: AnyElement,
}

struct ActiveClarifyCard {
    card_id: String,
    qids: Vec<String>,
    next_idx: usize,
    drafts: HashMap<String, String>,
    active_badges: HashSet<String>,
    slot_qid: Option<String>,
    slot_element: Option<AnyElement>,
    handler: ActionHandler,
}

struct BoxBinding {
    card_id: String,
    qid: String,
    handler: ActionHandler,
    slot_element: Option<AnyElement>,
    draft: Option<String>,
}

thread_local! {
    static PENDING_SLOT: RefCell<Option<ClarifyInputSlot>> = const { RefCell::new(None) };
    static ACTIVE_CARD: RefCell<Option<ActiveClarifyCard>> = const { RefCell::new(None) };
    static ACTIVE_CURSOR: std::cell::Cell<Option<(usize, usize)>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with the keyboard-navigation `(question, row)` cursor visible to `clarify_row_state`.
pub fn with_cursor<R>(cursor: Option<(usize, usize)>, f: impl FnOnce() -> R) -> R {
    let prev = ACTIVE_CURSOR.with(|c| c.replace(cursor));
    struct Reset(Option<(usize, usize)>);
    impl Drop for Reset {
        fn drop(&mut self) {
            ACTIVE_CURSOR.with(|c| c.set(self.0));
        }
    }
    let _guard = Reset(prev);
    f()
}

struct SlotGuard(Option<ClarifyInputSlot>);

impl Drop for SlotGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        let old = PENDING_SLOT
            .try_with(|cell| {
                cell.try_borrow_mut()
                    .ok()
                    .map(|mut slot| std::mem::replace(&mut *slot, prev))
            })
            .ok()
            .flatten();
        drop(old);
    }
}

struct CardGuard(Option<ActiveClarifyCard>);

impl Drop for CardGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        let old = ACTIVE_CARD
            .try_with(|cell| {
                cell.try_borrow_mut()
                    .ok()
                    .map(|mut card| std::mem::replace(&mut *card, prev))
            })
            .ok()
            .flatten();
        drop(old);
    }
}

/// Renders the host-scrolled Portal transcript with shared chip bounds, scroll-pill state,
/// and an optional active inline clarify input slot.
pub fn render_transcript_with_clarify_input(
    state: &TranscriptState,
    bounds_sink: Option<&ChipBoundsMap>,
    pill_state: Option<&ScrollPillState>,
    slot: Option<ClarifyInputSlot>,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    render_transcript_with_clarify_input_windowed(
        state,
        None,
        bounds_sink,
        pill_state,
        slot,
        theme,
        on_action,
    )
}

/// Renders the host-scrolled Portal transcript with optional [`WindowMetrics`] virtualization
/// when `state.messages.len() >= BLOCK_THRESHOLD`, keeping `< BLOCK_THRESHOLD` on the
/// unchanged unwindowed path.
pub fn render_transcript_with_clarify_input_windowed(
    state: &TranscriptState,
    windowing: Option<(Viewport, &WindowMetrics)>,
    bounds_sink: Option<&ChipBoundsMap>,
    pill_state: Option<&ScrollPillState>,
    slot: Option<ClarifyInputSlot>,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    let _guard = PENDING_SLOT.with(|cell| SlotGuard(cell.borrow_mut().replace_opt(slot)));
    let _far = windowing.map(|(view, metrics)| far_blocks::in_view(state, metrics, view, theme));
    if let Some((viewport, metrics)) = windowing
        && crate::windowing::is_windowed(state, metrics)
    {
        let timeline_sink = crate::timeline::active_message_tops_sink();
        let (eff_vp, _win_guard, tops_sync) =
            crate::windowing::begin_window_frame(metrics, state, viewport);
        let root = metrics.with_inner_metrics(|raw| {
            crate::view::render_transcript_with_pill_windowed(
                state,
                Some(eff_vp),
                Some(raw),
                bounds_sink,
                pill_state,
                theme,
                on_action,
            )
        });
        return match timeline_sink {
            Some(sink) => root.child(WindowTopsSync::new(
                metrics,
                tops_sync,
                &state.messages,
                sink,
            )),
            None => root,
        };
    }
    if let Some((_, metrics)) = windowing {
        metrics.reset_if_below_threshold(state.messages.len());
    }
    crate::view::render_transcript_with_pill(state, bounds_sink, pill_state, theme, on_action)
}

/// Renders a transcript with optional scroll handle and active clarify slot (used by tests).
#[cfg(test)]
fn render_with_slot_and_scroll(
    state: &TranscriptState,
    scroll: Option<&ScrollHandle>,
    slot: Option<ClarifyInputSlot>,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    let _guard = PENDING_SLOT.with(|cell| SlotGuard(cell.borrow_mut().replace_opt(slot)));
    crate::view::render_transcript_with_scroll(state, scroll, theme, on_action)
}

trait ReplaceOpt<T> {
    fn replace_opt(&mut self, next: Option<T>) -> Option<T>;
}

impl<T> ReplaceOpt<T> for Option<T> {
    fn replace_opt(&mut self, next: Option<T>) -> Option<T> {
        std::mem::replace(self, next)
    }
}

fn on_focus_action(
    handler: &ActionHandler,
    card_id: String,
    qid: String,
) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    let handler = Rc::clone(handler);
    move |_, window, cx| {
        cx.stop_propagation();
        handler(
            TranscriptAction::FocusClarifyInput(card_id.clone(), qid.clone()),
            window,
            cx,
        );
    }
}

fn decoded_entries(model: &ClarifyCardModel, selected: Option<&str>) -> ClarifyEntries {
    let Some(raw) = selected else {
        return Vec::new();
    };
    if let Some(entries) = decode_clarify_state(raw) {
        return entries;
    }
    if let [q] = model.questions.as_slice() {
        return vec![(q.qid.clone(), vec![raw.to_owned()])];
    }
    Vec::new()
}

fn merged_picks_for(
    model: &ClarifyCardModel,
    qid: &str,
    multi_select: bool,
    entries: &ClarifyEntries,
    drafts: &HashMap<(String, String), String>,
) -> Vec<String> {
    let mut list: Vec<String> = entries
        .iter()
        .find(|(k, _)| k == qid)
        .map_or_else(Vec::new, |(_, v)| v.clone());
    if multi_select && let Some(raw) = drafts.get(&(model.id.clone(), qid.to_owned())) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !list.iter().any(|item| item == trimmed) {
            list.push(trimmed.to_owned());
        }
    }
    list
}

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => drop(write!(out, "\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_str_array(picks: &[String]) -> String {
    let mut out = String::from('[');
    for (i, p) in picks.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_json_str(&mut out, split_recommended(p).0);
    }
    out.push(']');
    out
}

/// Computes the serialized `AnswerClarify` payload combining `selected` choices with any
/// non-empty multi-select drafts in `drafts`.
pub fn clarify_submit_answer(
    model: &ClarifyCardModel,
    selected: Option<&str>,
    drafts: &HashMap<(String, String), String>,
) -> Option<String> {
    let entries = decoded_entries(model, selected);
    if let [q] = model.questions.as_slice() {
        let list = merged_picks_for(model, &q.qid, q.multi_select, &entries, drafts);
        return if q.multi_select {
            (!list.is_empty()).then(|| json_str_array(&list))
        } else {
            list.into_iter().next()
        };
    }
    let (mut out, mut any) = (String::from('{'), false);
    for q in &model.questions {
        let list = merged_picks_for(model, &q.qid, q.multi_select, &entries, drafts);
        if list.is_empty() {
            continue;
        }
        if any {
            out.push(',');
        }
        push_json_str(&mut out, &q.qid);
        out.push(':');
        let owned;
        let val = if q.multi_select {
            owned = json_str_array(&list);
            owned.as_str()
        } else {
            split_recommended(&list[0]).0
        };
        push_json_str(&mut out, val);
        any = true;
    }
    any.then(|| format!("{out}}}"))
}

/// Returns the next unanswered single-select `qid` after `current_qid` (wrapping around),
/// or `None` when the card is single-question or every other single-select question has a pick.
pub fn next_unanswered_single_qid<'a>(
    model: &'a ClarifyCardModel,
    selected: Option<&str>,
    drafts: &HashMap<(String, String), String>,
    current_qid: &str,
) -> Option<&'a str> {
    if model.questions.len() <= 1 {
        return None;
    }
    let entries = decoded_entries(model, selected);
    let start = model
        .questions
        .iter()
        .position(|q| q.qid == current_qid)
        .map_or(0, |i| i + 1);
    let len = model.questions.len();
    for offset in 0..len {
        let q = &model.questions[(start + offset) % len];
        if q.multi_select || q.qid == current_qid {
            continue;
        }
        if merged_picks_for(model, &q.qid, false, &entries, drafts).is_empty() {
            return Some(q.qid.as_str());
        }
    }
    None
}

/// Synchronizes a single-select question's `clarify_selections` entry with the edited
/// free-text draft (`trimmed`, or cleared when blank).
pub fn sync_single_other_selection(
    state: &mut TranscriptState,
    card_id: &str,
    qid: &str,
    raw_text: &str,
    batch: bool,
) {
    let trimmed = raw_text.trim();
    if !batch {
        if trimmed.is_empty() {
            state.clarify_selections.remove(card_id);
        } else {
            state.select_clarify(card_id, trimmed);
        }
        return;
    }
    let mut entries = state
        .clarify_selections
        .get(card_id)
        .and_then(|raw| decode_clarify_state(raw))
        .unwrap_or_default();
    if let Some(pos) = entries.iter().position(|(k, _)| k == qid) {
        if trimmed.is_empty() {
            entries.remove(pos);
        } else {
            entries[pos].1 = vec![trimmed.to_owned()];
        }
    } else if !trimmed.is_empty() {
        entries.push((qid.to_owned(), vec![trimmed.to_owned()]));
    }
    if entries.is_empty() {
        state.clarify_selections.remove(card_id);
    } else {
        state
            .clarify_selections
            .insert(card_id.to_owned(), encode_clarify_state(&entries));
    }
}

struct ResolvedCard {
    active: ActiveClarifyCard,
    encoded_merged: Option<String>,
}

fn resolve_card(
    model: &ClarifyCardModel,
    selected: Option<&str>,
    state: &TranscriptState,
    matched_slot: Option<ClarifyInputSlot>,
    handler: &ActionHandler,
) -> ResolvedCard {
    let mut drafts = HashMap::new();
    for ((cid, qid), text) in &state.clarify_drafts {
        if cid == &model.id && !text.trim().is_empty() {
            drafts.insert(qid.clone(), text.clone());
        }
    }
    let entries = decoded_entries(model, selected);
    let mut merged_entries: Option<ClarifyEntries> = None;
    // question-block.tsx:43,45: `otherActive` (focused slot -> preview outline) is distinct
    // from `otherSelected` (non-empty trimmed draft -> solid fill).
    let mut active_badges = HashSet::new();
    for q in &model.questions {
        let Some(draft) = drafts.get(&q.qid) else {
            continue;
        };
        let trimmed = draft.trim();
        if trimmed.is_empty() {
            continue;
        }
        if q.multi_select {
            active_badges.insert(q.qid.clone());
            let target = merged_entries.get_or_insert_with(|| entries.clone());
            if let Some((_, list)) = target.iter_mut().find(|(k, _)| k == &q.qid) {
                if !list.iter().any(|item| item == trimmed) {
                    list.push(trimmed.to_owned());
                }
            } else {
                target.push((q.qid.clone(), vec![trimmed.to_owned()]));
            }
        } else {
            let picked = entries
                .iter()
                .find(|(k, _)| k == &q.qid)
                .map(|(_, v)| v.as_slice());
            let matches_choice = q.choices.iter().any(|c| c == trimmed);
            if picked.is_some_and(|v| v.len() == 1 && v[0] == trimmed) && !matches_choice {
                active_badges.insert(q.qid.clone());
            }
        }
    }
    let encoded_merged = merged_entries.as_ref().map(encode_clarify_state);
    let (slot_qid, slot_element) = match matched_slot {
        Some(s) => (Some(s.qid), Some(s.element)),
        None => (None, None),
    };
    let active = ActiveClarifyCard {
        card_id: model.id.clone(),
        qids: model.questions.iter().map(|q| q.qid.clone()).collect(),
        next_idx: 0,
        drafts,
        active_badges,
        slot_qid,
        slot_element,
        handler: Rc::clone(handler),
    };
    ResolvedCard {
        active,
        encoded_merged,
    }
}

/// Renders `model` while exposing any matching host-injected clarify slot, saved drafts,
/// and click handler to `widgets::build_clarify_input_box` / `build_clarify_other_row`.
pub(crate) fn render_card(
    model: &ClarifyCardModel,
    selected: Option<&str>,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    if model.questions.is_empty() {
        return render_clarify_card_with_handler(model, selected, theme, handler);
    }
    let matched_slot = PENDING_SLOT.with(|cell| {
        let mut slot = cell.borrow_mut();
        slot.take_if(|s| s.card_id == model.id)
    });
    let resolved = resolve_card(model, selected, state, matched_slot, handler);
    let eff_selected = resolved.encoded_merged.as_deref().or(selected);
    let _guard =
        ACTIVE_CARD.with(|cell| CardGuard(cell.borrow_mut().replace_opt(Some(resolved.active))));
    render_clarify_card_with_handler(model, eff_selected, theme, handler)
}

/// Returns the upcoming clarify "Other" row's `(active/focused, selected)` state
/// (does not advance the active question cursor).
pub(crate) fn peek_other_state() -> ClarifyRowState {
    ACTIVE_CARD.with(|cell| {
        let guard = cell.borrow();
        let Some(card) = guard.as_ref() else {
            return ClarifyRowState::default();
        };
        let Some(qid) = card.qids.get(card.next_idx) else {
            return ClarifyRowState::default();
        };
        ClarifyRowState {
            active: card.slot_qid.as_deref() == Some(qid.as_str()),
            selected: card.active_badges.contains(qid),
        }
    })
}

/// Returns `true` when any free-text input slot on the active clarify card is focused.
pub(crate) fn has_focused_slot() -> bool {
    ACTIVE_CARD.with(|cell| cell.borrow().as_ref().is_some_and(|c| c.slot_qid.is_some()))
}

/// Computes whether clarify choice `(qi, ci)` should display the active cursor highlight.
pub(crate) fn row_active(sel: bool, any: bool, qi: usize, ci: usize) -> bool {
    if has_focused_slot() {
        return false;
    }
    match ACTIVE_CURSOR.with(std::cell::Cell::get) {
        Some((cq, cr)) => cq == qi && cr == ci,
        None if any => sel,
        None => qi == 0 && ci == 0,
    }
}

fn build_other_badge(letter: SharedString, st: ClarifyRowState, theme: &Theme) -> Div {
    if st.active || st.selected {
        build_clarify_key_badge(letter, st.active, st.selected, theme)
    } else {
        keycap(letter, theme)
    }
}

/// Completes `build_clarify_other_row` with its resting, preview, or selected badge,
/// click-to-focus handler, and paired free-text input box.
pub(crate) fn finish_other_row(row: Div, letter: SharedString, theme: &Theme) -> Div {
    let st = peek_other_state();
    let badge = build_other_badge(letter, st, theme);
    let row = row
        .items_center()
        .rounded(px(radius::PORTAL_RADIUS_CARD))
        .px(px(6.0))
        .py(px(4.0));
    let row = if st.active {
        row.bg(action_hover_fill(theme))
    } else {
        row
    };
    let binding = ACTIVE_CARD.with(|cell| {
        let guard = cell.borrow();
        let card = guard.as_ref()?;
        let qid = card.qids.get(card.next_idx)?.clone();
        Some((card.card_id.clone(), qid, Rc::clone(&card.handler)))
    });
    let row = match binding {
        Some((card_id, qid, handler)) => row
            .cursor_text()
            .on_mouse_down(MouseButton::Left, on_focus_action(&handler, card_id, qid)),
        None => row,
    };
    row.child(badge).child(build_clarify_input_box(
        strings::ASSISTANT_CLARIFY_OTHER,
        theme,
    ))
}

/// Completes `build_clarify_input_box` by mounting the injected input element when active,
/// rendering a saved draft in primary ink, or keeping the exact unchanged resting placeholder.
pub(crate) fn finish_input_box(base: Div, placeholder: &'static str, theme: &Theme) -> Div {
    let binding = ACTIVE_CARD.with(|cell| {
        let mut guard = cell.borrow_mut();
        let card = guard.as_mut()?;
        let qid = card.qids.get(card.next_idx)?.clone();
        card.next_idx += 1;
        let slot_element = if card.slot_qid.as_deref() == Some(qid.as_str()) {
            card.slot_element.take()
        } else {
            None
        };
        let draft = card.drafts.remove(&qid).filter(|s| !s.trim().is_empty());
        Some(BoxBinding {
            card_id: card.card_id.clone(),
            qid,
            handler: Rc::clone(&card.handler),
            slot_element,
            draft,
        })
    });
    let Some(b) = binding else {
        return base
            .text_color(theme.text_tertiary())
            .child(SharedString::new_static(placeholder));
    };
    let on_down = on_focus_action(&b.handler, b.card_id.clone(), b.qid.clone());
    if let Some(element) = b.slot_element {
        let scroll_id = ElementId::Name(SharedString::from(format!(
            "clarify-input-{}-{}",
            b.card_id, b.qid
        )));
        return base
            .text_color(theme.text_primary())
            .cursor_text()
            .on_mouse_down(MouseButton::Left, on_down)
            .child(
                div()
                    .id(scroll_id)
                    .w_full()
                    .min_w_0()
                    .max_h(px(CLARIFY_INPUT_MAX_HEIGHT_PX))
                    .overflow_y_scroll()
                    .child(element),
            );
    }
    if let Some(draft) = b.draft {
        return base
            .text_color(theme.text_primary())
            .cursor_text()
            .on_mouse_down(MouseButton::Left, on_down)
            .child(draft_scroll_box(&b.card_id, &b.qid, draft));
    }
    base.text_color(theme.text_tertiary())
        .cursor_text()
        .on_mouse_down(MouseButton::Left, on_down)
        .child(SharedString::new_static(placeholder))
}

fn draft_scroll_box(card_id: &str, qid: &str, draft: String) -> Stateful<Div> {
    let scroll_id = ElementId::Name(SharedString::from(format!("clarify-draft-{card_id}-{qid}")));
    div()
        .id(scroll_id)
        .w_full()
        .min_w_0()
        .max_h(px(CLARIFY_INPUT_MAX_HEIGHT_PX))
        .overflow_y_scroll()
        .child(SharedString::from(draft))
}

struct WindowTopsSync {
    metrics: WindowMetrics,
    generation: u64,
    col_origin_y: std::rc::Rc<std::cell::Cell<Option<f32>>>,
    user_ids: Vec<(usize, String)>,
    sink: crate::timeline_data::MessageTops,
}

impl WindowTopsSync {
    fn new(
        metrics: &WindowMetrics,
        (generation, col_origin_y): (u64, std::rc::Rc<std::cell::Cell<Option<f32>>>),
        msgs: &[crate::model::TranscriptMessage],
        sink: crate::timeline_data::MessageTops,
    ) -> Self {
        let user_ids = msgs
            .iter()
            .enumerate()
            .filter(|(_, m)| m.role == crate::model::MessageRole::User && !m.id.is_empty())
            .map(|(i, m)| (i, m.id.clone()))
            .collect();
        Self {
            metrics: metrics.clone(),
            generation,
            col_origin_y,
            user_ids,
            sink,
        }
    }
}

impl gpui::Element for WindowTopsSync {
    type RequestLayoutState = ();
    type PrepaintState = ();
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (gpui::LayoutId, ()) {
        let zero = gpui::size(px(0.0).into(), px(0.0).into());
        let style = gpui::Style {
            size: zero,
            flex_shrink: 0.0,
            ..gpui::Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }
    fn prepaint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: gpui::Bounds<gpui::Pixels>,
        _: &mut (),
        window: &mut Window,
        _: &mut App,
    ) {
        let vp = window.content_mask().bounds;
        let Some(col_y) = self.col_origin_y.get().filter(|y| y.is_finite()) else {
            return;
        };
        if !crate::view::sticky_prompt::is_valid_viewport(vp) {
            return;
        }
        self.metrics.fill_missing_tops(
            self.generation,
            col_y,
            design(vp.origin.y),
            &self.user_ids,
            &self.sink,
        );
    }
    fn paint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: gpui::Bounds<gpui::Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

#[cfg(test)]
#[path = "clarify_slot_tests.rs"]
mod tests;
