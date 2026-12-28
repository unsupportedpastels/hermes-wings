//! Inline clarify-question card and floating scroll-to-bottom pill for the chat transcript.
//! Geometry, spacing, and token mapping follow `519585b`:
//! - `components/assistant-ui/clarify/pending.tsx`
//! - `components/assistant-ui/clarify/core/{choice-row,question-block,shell,confirm-bar}.tsx`
//! - `components/chat/widget-shell.ts`
//! - `components/assistant-ui/thread/redesign.css:1643-1648`
//! - `app/chat/scroll-to-bottom-button.tsx:89-135`, `app/redesign/portal-composer.css:49-53`
use crate::markdown_render::BODY_LINE_HEIGHT_PX;
use crate::model::{
    ActionHandler, ClarifyCardModel, ClarifyEntries, TranscriptAction, decode_clarify_state,
    encode_clarify_pick, on_click_action,
};
use crate::timeline::TIMELINE_LAYER_PRIORITY;
pub use crate::turn_work::ScrollPillState;
use gpui::{
    App, AvailableSpace, Bounds, BoxShadow, ContentMask, Div, Element, ElementId, FontFeatures,
    GlobalElementId, HighlightStyle, Hsla, InspectorElementId, InteractiveElement, IntoElement,
    LayoutId, ParentElement, Pixels, Point, SharedString, Size, Stateful,
    StatefulInteractiveElement, Style, Styled, StyledText, Window, div, point,
    prelude::FluentBuilder, size,
};
use std::cell::RefCell;
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use wings_i18n::generated::{format_plural, strings};
use wings_icons::generated::Icon;
use wings_protocol::core::ClarifyQuestionItem;
use wings_tokens::generated::{colors, font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::controls::keycap;
use wings_ui::icon::icon;
use wings_ui::scale::{chat_px, design, px};
use wings_ui::theme::css_shadow_blur;
/// Trailing marker tagged by the backend on a preferred clarify choice (`store/clarify.ts:35`).
const RECOMMENDED_LABEL: &str = "(Recommended)";
/// Horizontal padding inside `[data-slot="clarify-inline"]` (`px-3.5` / `14px`, `widget-shell.ts:13`).
pub(crate) const CLARIFY_SHELL_PAD_X: f32 = 14.0;
/// Vertical padding inside `[data-slot="clarify-inline"]` (`py-3` / `12px`, `widget-shell.ts:13`).
pub(crate) const CLARIFY_SHELL_PAD_Y: f32 = 12.0;
/// Height of the floating scroll-to-bottom pill (`h-8` / `32px`, `scroll-to-bottom-button.tsx:99`).
pub(crate) const SCROLL_TO_BOTTOM_HEIGHT_PX: f32 = 32.0;
pub(crate) const SCROLL_TO_BOTTOM_BOTTOM_INSET_PX: f32 = 14.0;
pub(crate) const SCROLL_TO_BOTTOM_HOST_BOTTOM_INSET_PX: f32 = -3.0;
pub(crate) const SCROLL_TO_BOTTOM_DOCK_BUCKET_PX: f32 = 8.0;
pub(crate) const SCROLL_TO_BOTTOM_FADE_TRIM_PX: f32 = 2.0;
/// Distance past viewport bottom required to show the pill (`48px`, `use-thread-bottom-follow.ts:14`).
pub const SCROLL_TO_BOTTOM_SHOW_THRESHOLD_PX: f32 = 48.0;
/// Distance past viewport bottom at or below which the pill hides (`16px`, `use-thread-bottom-follow.ts:21`).
pub const SCROLL_TO_BOTTOM_HIDE_THRESHOLD_PX: f32 = 16.0;
/// Per-frame `(child_bottom, message_weight)` samples recorded during `column` prepaint.
pub(crate) type MessageBottoms = Rc<RefCell<Vec<(Pixels, usize)>>>;
/// Maps a zero-based clarify option index to its uppercase `KeyBadge` letter (`A`, `B`, `C`, ...).
pub(crate) fn clarify_letter(index: usize) -> SharedString {
    let ch = (b'A' + (index.min(25) as u8)) as char;
    SharedString::from(ch.to_string())
}
/// Splits a trailing `(Recommended)` suffix from `choice`, matching `store/clarify.ts:35-38`.
pub(crate) fn split_recommended(choice: &str) -> (&str, Option<&str>) {
    match choice.strip_suffix(RECOMMENDED_LABEL) {
        Some(prefix) => (prefix.trim_end(), Some(RECOMMENDED_LABEL)),
        None => (choice, None),
    }
}
/// Formats the header label for the clarify card (`en_clarify.ts:16-17`).
pub(crate) fn clarify_header_label(question_count: usize, answered_count: usize) -> SharedString {
    if question_count == 1 {
        SharedString::new_static(strings::ASSISTANT_CLARIFY_ONE_QUESTION)
    } else {
        SharedString::from(format!("{answered_count} of {question_count} answered"))
    }
}
/// Formats the floating scroll-to-bottom pill label (`en.ts:3481` `sidebar.messageCount`).
pub(crate) fn format_scroll_to_bottom_label(count: Option<usize>) -> SharedString {
    let plural = |n| format_plural("sidebar.messageCount", n).map(SharedString::from);
    count
        .filter(|&n| n > 0)
        .and_then(plural)
        .unwrap_or_else(|| SharedString::new_static(strings::ASSISTANT_THREAD_SCROLL_TO_BOTTOM))
}
pub(crate) fn action_hover_fill(theme: &Theme) -> gpui::Hsla {
    theme.token_color("chrome-action-hover", colors::CHROME_ACTION_HOVER)
}
fn col(gap: f32) -> Div {
    div().flex().flex_col().w_full().min_w_0().gap(px(gap))
}
fn row(gap: f32) -> Div {
    div().flex().w_full().min_w_0().gap(px(gap))
}
fn pad_r<E: Styled>(e: E, r: f32, x: f32, y: f32) -> E {
    e.rounded(px(r)).px(px(x)).py(px(y))
}
/// Text of a control or caption, which keeps its size when chat text grows.
fn label<E: Styled>(e: E, sz: f32, lh: f32, fg: Hsla) -> E {
    e.text_size(px(sz)).line_height(px(lh)).text_color(fg)
}
fn txt<E: Styled>(e: E, sz: f32, lh: f32, fg: Hsla) -> E {
    e.text_size(chat_px(sz))
        .line_height(chat_px(lh))
        .text_color(fg)
}
pub(crate) fn build_clarify_key_badge(
    letter: SharedString,
    preview: bool,
    selected: bool,
    theme: &Theme,
) -> Div {
    let badge = keycap(letter, theme).mt(px(1.0));
    if selected {
        badge
            .bg(theme.brand())
            .border_color(theme.brand())
            .text_color(theme.text_on_brand())
    } else if preview {
        badge
            .border_color(theme.text_brand())
            .text_color(theme.text_brand())
    } else {
        badge
    }
}
/// Visual state flags for a clarify option row (`choice-row.tsx:66-70`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClarifyRowState {
    pub(crate) active: bool,
    pub(crate) selected: bool,
}
enum ClarifyPicks<'a> {
    Empty,
    Single(&'a str),
    Batch(ClarifyEntries),
}
impl<'a> ClarifyPicks<'a> {
    fn from_raw(model: &ClarifyCardModel, raw: Option<&'a str>) -> Self {
        let Some(r) = raw else { return Self::Empty };
        match decode_clarify_state(r) {
            Some(es) => Self::Batch(es),
            None if model.questions.len() == 1 => Self::Single(r),
            None => Self::Empty,
        }
    }
    fn list(&self, qid: &str) -> Vec<&str> {
        match self {
            Self::Empty => Vec::new(),
            Self::Single(s) => vec![*s],
            Self::Batch(es) => es
                .iter()
                .find(|(k, _)| k == qid)
                .map_or_else(Vec::new, |(_, v)| v.iter().map(String::as_str).collect()),
        }
    }
    fn answered_count(&self, model: &ClarifyCardModel) -> usize {
        model
            .questions
            .iter()
            .filter(|q| !self.list(&q.qid).is_empty())
            .count()
    }
}
pub(crate) fn clarify_pick_action(
    id: &str,
    qid: &str,
    choice: &str,
    multi: bool,
    structured: bool,
) -> TranscriptAction {
    let p = if structured {
        encode_clarify_pick(qid, choice, multi)
    } else {
        choice.to_owned()
    };
    TranscriptAction::SelectClarify(id.to_owned(), p)
}
pub(crate) fn clarify_row_state(sel: bool, any: bool, qi: usize, ci: usize) -> ClarifyRowState {
    // use-clarify-keys.ts:34,54-57: default cursor is (0, 0); focusing Other moves it off choices.
    let active = crate::clarify_slot::row_active(sel, any, qi, ci);
    ClarifyRowState {
        active,
        selected: sel,
    }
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
fn json_str_array(picks: &[&str]) -> String {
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
fn confirm_answer_from_picks(model: &ClarifyCardModel, picks: &ClarifyPicks<'_>) -> Option<String> {
    if let [q] = model.questions.as_slice() {
        let list = picks.list(&q.qid);
        return if q.multi_select {
            (!list.is_empty()).then(|| json_str_array(&list))
        } else {
            list.first().map(|s| (*s).to_owned())
        };
    }
    let (mut out, mut any) = (String::from('{'), false);
    for q in &model.questions {
        let list = picks.list(&q.qid);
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
            split_recommended(list[0]).0
        };
        push_json_str(&mut out, val);
        any = true;
    }
    any.then(|| format!("{out}}}"))
}
/// Builds the `(Recommended)` highlight; scales `fade_out` from `base_ink.a` to `text_tertiary().a`
/// because GPUI's `Rgba::blend` preserves the base text alpha for translucent highlights.
pub(crate) fn recommended_highlight(base_ink: Hsla, theme: &Theme) -> HighlightStyle {
    let color = theme.text_tertiary();
    let fade_out =
        (base_ink.a > color.a.max(0.0)).then(|| (1.0 - color.a / base_ink.a).clamp(0.0, 1.0));
    HighlightStyle {
        color: Some(color),
        fade_out,
        ..HighlightStyle::default()
    }
}
pub(crate) fn build_clarify_choice_row(
    id: ElementId,
    letter: SharedString,
    choice: &str,
    row_state: ClarifyRowState,
    theme: &Theme,
    on_pick: TranscriptAction,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let ClarifyRowState { active, selected } = row_state;
    let (hover_bg, hover_ink) = (action_hover_fill(theme), theme.text_primary());
    let ink = if active || selected {
        hover_ink
    } else {
        theme.text_secondary()
    };
    let (bare, rec) = split_recommended(choice);
    let label_el = match rec {
        Some(tag) => {
            let full = format!("{bare} {tag}");
            let hi = recommended_highlight(ink, theme);
            StyledText::new(full)
                .with_highlights([(bare.len() + 1..bare.len() + 1 + tag.len(), hi)])
                .into_any_element()
        }
        None => SharedString::from(choice.to_owned()).into_any_element(),
    };
    let bg = if active {
        hover_bg
    } else {
        theme.transparent()
    };
    // choice-row.tsx:26-27: `flex w-full items-start gap-2 rounded-[0.25rem] px-1.5 py-1 text-left`.
    let r = pad_r(
        row(8.0).id(id).items_start(),
        radius::PORTAL_RADIUS_CARD,
        6.0,
        4.0,
    );
    let r = txt(
        r.cursor_pointer().bg(bg),
        font_size::PORTAL_TYPE_BODY_SIZE,
        BODY_LINE_HEIGHT_PX,
        ink,
    );
    r.font_weight(Theme::weight_regular())
        .hover(move |s| s.bg(hover_bg).text_color(hover_ink))
        .on_click(on_click_action(handler, on_pick))
        .child(build_clarify_key_badge(letter, active, selected, theme))
        .child(div().flex_1().min_w_0().child(label_el))
}
/// Resting `(border, inset)` alphas for `.desktop-input-chrome` in `(dark, light)` (`styles.css:462,469,641,644`).
pub(crate) const CLARIFY_INPUT_CHROME_ALPHAS: ((f32, f32), (f32, f32)) =
    ((0.04, 0.38), (0.07, 0.10));
pub(crate) fn build_clarify_input_box(placeholder: &'static str, theme: &Theme) -> Div {
    // 28e866ada7 control.ts:11,16 + styles.css:462,465,469,641,644,1627-1636: clarify sits
    // outside `portal-controls.css:255-270` (`portal-hud.css:12` is HUD-only).
    let (d, l) = CLARIFY_INPUT_CHROME_ALPHAS;
    let (border_a, inset_a) = if theme.is_dark() { d } else { l };
    let ring = theme.token_color("dt-composer-ring", colors::DT_COMPOSER_RING);
    let hover_border = ring.opacity(border_a * 2.0);
    let inset = BoxShadow {
        color: theme.color(colors::PORTAL_RAW_BLACK).opacity(inset_a),
        offset: point(px(0.0), px(1.0)),
        blur_radius: css_shadow_blur(1.0),
        spread_radius: px(0.0),
        inset: true,
    };
    let b = pad_r(div().flex_1().min_w_0().border_1(), 2.5, 8.0, 4.0)
        .border_color(ring.opacity(border_a))
        .bg(theme.transparent());
    let sz = font_size::PORTAL_TYPE_META_SIZE;
    let lh = line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT;
    let mut b = label(b.shadow(vec![inset]), sz, lh, theme.text_tertiary())
        .hover(move |s| s.border_color(hover_border));
    let id = SharedString::from(format!("clarify-input-box-{placeholder}"));
    b.interactivity().element_id = Some(ElementId::Name(id));
    crate::clarify_slot::finish_input_box(b, placeholder, theme)
}
pub(crate) fn build_clarify_other_row(letter: SharedString, theme: &Theme) -> Div {
    // question-block.tsx:79-99: `OPTION_ROW_CLASS` + `items-center` + `KeyBadge` + textarea.
    crate::clarify_slot::finish_other_row(row(8.0), letter, theme)
}
pub(crate) fn build_clarify_select_hint(hint: &'static str, theme: &Theme) -> Div {
    let p = pad_r(
        div().mt(px(1.0)).flex_none(),
        radius::PORTAL_RADIUS_CHIP,
        4.0,
        1.0,
    );
    // question-block.tsx:60 + redesign.css:19,787: `text-[0.625rem]` (10px) inheriting
    // `--dt-line-height: 1.6` (16px; pill height 1 + 16 + 1 = 18px).
    txt(
        p.bg(action_hover_fill(theme)),
        10.0,
        16.0,
        theme.text_tertiary(),
    )
    .whitespace_nowrap()
    .child(SharedString::new_static(hint))
}
fn build_question_block(
    card_id: &str,
    q_idx: usize,
    q: &ClarifyQuestionItem,
    sel: (&[&str], bool, bool),
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let (q_picks, any_sel, batch) = sel;
    let hint = [
        strings::ASSISTANT_CLARIFY_SINGLE_SELECT_HINT,
        strings::ASSISTANT_CLARIFY_MULTI_SELECT_HINT,
    ][usize::from(q.multi_select)];
    // question-block.tsx:55 + redesign.css:10: `leading-(--conversation-line-height)` (1.05rem).
    let title = txt(
        div().flex_1().min_w_0(),
        font_size::PORTAL_TYPE_BODY_SIZE,
        16.8,
        theme.text_primary(),
    )
    .font_weight(Theme::weight_medium())
    .child(SharedString::from(q.question.clone()));
    let header = row(8.0)
        .flex_wrap()
        .items_start()
        .child(title)
        .when(!q.choices.is_empty(), |r| {
            r.child(build_clarify_select_hint(hint, theme))
        });
    let block = col(4.0).child(header);
    if q.choices.is_empty() {
        return block.child(build_clarify_input_box(
            strings::ASSISTANT_CLARIFY_PLACEHOLDER,
            theme,
        ));
    }
    // question-block.tsx:66: `className="grid gap-px"`.
    let (structured, mut options) = (batch || q.multi_select, col(1.0));
    for (ci, ch) in q.choices.iter().enumerate() {
        let oid = ElementId::Name(SharedString::from(format!(
            "clarify-{card_id}-{q_idx}-{ci}"
        )));
        let st = clarify_row_state(q_picks.contains(&ch.as_str()), any_sel, q_idx, ci);
        let pick = clarify_pick_action(card_id, &q.qid, ch, q.multi_select, structured);
        options = options.child(build_clarify_choice_row(
            oid,
            clarify_letter(ci),
            ch,
            st,
            theme,
            pick,
            handler,
        ));
    }
    block.child(options.child(build_clarify_other_row(
        clarify_letter(q.choices.len()),
        theme,
    )))
}
/// Builds the `[data-slot="clarify-inline"]` card surface (`widget-shell.ts:13`,
/// `thread/redesign.css:1643-1648`).
pub(crate) fn build_clarify_shell(theme: &Theme) -> Div {
    let s = pad_r(
        col(12.0),
        radius::PORTAL_RADIUS_SURFACE,
        CLARIFY_SHELL_PAD_X,
        CLARIFY_SHELL_PAD_Y,
    );
    let s = s.bg(theme.card_inline()).border_color(theme.transparent());
    s.text_size(chat_px(font_size::PORTAL_TYPE_BODY_SIZE))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
        .debug_selector(|| "transcript-clarify-card".to_owned())
}
/// Builds the action emitted when clicking `Skip` on a clarify card.
pub(crate) fn clarify_skip_action(card_id: &str) -> TranscriptAction {
    TranscriptAction::AnswerClarify(card_id.to_owned(), String::new())
}
fn build_clarify_skip_button(id: &str, theme: &Theme, handler: &ActionHandler) -> Stateful<Div> {
    let sid = ElementId::Name(SharedString::from(format!("clarify-skip-{id}")));
    let (ink, sz) = (theme.text_primary(), font_size::PORTAL_TYPE_KEYCAP_SIZE);
    let lh = line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT;
    // confirm-bar.tsx:21-28 (`size="xs"` -> `px-2 py-0.5 text-[0.6875rem] leading-4`, 20px tall).
    let b = div().id(sid).flex_none().px(px(8.0)).py(px(2.0));
    label(b.cursor_pointer(), sz, lh, theme.text_tertiary())
        .font_weight(Theme::weight_medium())
        .hover(move |s| s.text_color(ink).underline())
        .on_click(on_click_action(handler, clarify_skip_action(id)))
        .child(SharedString::new_static(strings::ASSISTANT_CLARIFY_SKIP))
}
/// Resting, hover, active fills and ink for inline default buttons (`portal-controls.css:79-85`).
pub(crate) fn clarify_confirm_colors(t: &Theme) -> [Hsla; 4] {
    [
        t.primary(),
        t.brand_hover(),
        t.brand_pressed(),
        t.text_on_primary(),
    ]
}
pub(crate) fn build_clarify_confirm_button(
    card_id: &str,
    selected: Option<&str>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let cid = ElementId::Name(SharedString::from(format!("clarify-confirm-{card_id}")));
    let [bg, hover_bg, active_bg, fg] = clarify_confirm_colors(theme);
    let lbl = SharedString::new_static(strings::ASSISTANT_CLARIFY_CONFIRM_AND_CONTINUE_LABEL);
    let sz = font_size::PORTAL_TYPE_KEYCAP_SIZE;
    let lh = line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT;
    // confirm-bar.tsx:26-37, button.tsx:15,19,50; pre-composite over `stage()` (CSS group opacity).
    let (s, op) = (theme.stage(), theme.opacity_disabled());
    let mix = |c: Hsla| selected.map_or_else(|| s.blend(c.opacity(op)), |_| c);
    let b = div().id(cid).flex_none().flex().items_center().gap(px(4.0));
    let b = pad_r(b, radius::PORTAL_RADIUS_CONTROL, 8.0, 2.0).bg(mix(bg));
    let b = label(b.opacity(1.0), sz, lh, mix(fg));
    let enter = div().ml(px(2.0)).text_size(px(10.0)).opacity(0.7);
    b.font_weight(Theme::weight_medium())
        .when_some(selected, |el, choice| {
            let act = TranscriptAction::AnswerClarify(card_id.to_owned(), choice.to_owned());
            let el = el.cursor_pointer().hover(move |s| s.bg(hover_bg));
            el.active(move |s| s.bg(active_bg))
                .on_click(on_click_action(handler, act))
        })
        .child(lbl)
        .child(enter.child("⏎"))
}
fn build_clarify_confirm_bar(id: &str, sel: Option<&str>, theme: &Theme, h: &ActionHandler) -> Div {
    let b = row(4.0).flex_wrap().items_center().justify_end();
    b.child(build_clarify_skip_button(id, theme, h))
        .child(build_clarify_confirm_button(id, sel, theme, h))
}
/// Renders the stacked full-width inline clarify card matching `519585b` `ClarifyToolPending`.
pub(crate) fn render_clarify_card_with_handler(
    model: &ClarifyCardModel,
    selected: Option<&str>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    if model.questions.is_empty() {
        let msg = div()
            .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
            .text_color(theme.text_tertiary());
        let txt_s = SharedString::new_static(strings::ASSISTANT_CLARIFY_LOADING_QUESTION);
        let s = build_clarify_shell(theme).my(px(6.0)).min_h(px(48.0));
        return s.justify_center().items_center().child(msg.child(txt_s));
    }
    let picks = ClarifyPicks::from_raw(model, selected);
    let ans_n = picks.answered_count(model);
    let confirm = confirm_answer_from_picks(model, &picks);
    let sz = font_size::PORTAL_TYPE_KEYCAP_SIZE;
    let lh = line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT;
    let lbl = clarify_header_label(model.questions.len(), ans_n);
    let hdr_lbl = label(div().flex_1().min_w_0(), sz, lh, theme.text_tertiary()).child(lbl);
    let ico = icon(Icon::Info, 16.0, theme.text_tertiary());
    let hdr = row(8.0)
        .items_start()
        .child(hdr_lbl)
        .child(div().flex_none().mt(px(1.0)).child(ico));
    let mut shell = build_clarify_shell(theme).child(hdr);
    let (any_sel, batch) = (ans_n > 0, model.questions.len() > 1);
    for (qi, q) in model.questions.iter().enumerate() {
        let qp = picks.list(&q.qid);
        let blk = build_question_block(&model.id, qi, q, (&qp, any_sel, batch), theme, handler);
        shell = shell.child(blk);
    }
    // pending.tsx:331: `<form className="my-1.5 grid gap-4">`.
    let bar = build_clarify_confirm_bar(&model.id, confirm.as_deref(), theme, handler);
    col(16.0).my(px(6.0)).child(shell).child(bar)
}
/// Shared OpenType `tnum` features (`scroll-to-bottom-button.tsx:144` `tabular-nums`).
fn tabular_nums() -> FontFeatures {
    static TNUM: LazyLock<Arc<Vec<(String, u32)>>> =
        LazyLock::new(|| Arc::new(vec![("tnum".to_owned(), 1)]));
    FontFeatures(Arc::clone(&TNUM))
}
/// Builds the pill label (`28e866ada7` `scroll-to-bottom-button.tsx:141-149`).
pub(crate) fn build_scroll_to_bottom_label(count: Option<usize>) -> Div {
    let el = div().child(format_scroll_to_bottom_label(count));
    if count.is_some_and(|n| n > 0) {
        el.whitespace_nowrap().font_features(tabular_nums())
    } else {
        el.text_center()
    }
}
/// Half-viewport wrap cap for uncounted `left-1/2` pill (`scroll-to-bottom-button.tsx:113,142`).
pub(crate) fn scroll_pill_wrap_width(viewport_width: Pixels) -> Option<Pixels> {
    let w = design(viewport_width);
    (w.is_finite() && w > 0.0).then(|| px(w * 0.5))
}
/// Builds the interactive `32px` rounded-full scroll-to-bottom pill button.
pub(crate) fn build_scroll_to_bottom_pill(
    count: Option<usize>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let (rest_ink, hover_ink) = (theme.text_tertiary(), theme.text_primary());
    let pill_group = SharedString::new_static("transcript-scroll-bottom-btn");
    let border_color = theme
        .token_color("color-border", colors::COLOR_BORDER)
        .opacity(0.65);
    // scroll-to-bottom-button.tsx:109-149 + styles.css:444: only counted `<span>` is `whitespace-nowrap`.
    let id = "transcript-scroll-bottom";
    let p = div().id(id).group(pill_group.clone());
    let p = p.flex_none().flex().items_center();
    let p = p
        .justify_center()
        .gap(px(6.0))
        .h(px(SCROLL_TO_BOTTOM_HEIGHT_PX));
    let p = p.px(px(12.0)).rounded_full().bg(theme.composer_fill());
    let p = p.border_1().border_color(border_color).cursor_pointer();
    let sz = font_size::PORTAL_TYPE_META_SIZE;
    let lh = line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT;
    let arr = icon(Icon::ArrowDown, 14.0, rest_ink)
        .group_hover(pill_group, move |s| s.text_color(hover_ink));
    label(p.occlude(), sz, lh, rest_ink)
        .font_weight(Theme::weight_medium())
        .hover(move |s| s.text_color(hover_ink))
        .debug_selector(|| id.to_owned())
        .on_click(on_click_action(handler, TranscriptAction::ScrollToBottom))
        .child(arr)
        .child(build_scroll_to_bottom_label(count))
}
/// Computes the window-space origin horizontally centering `pill` along `vp`'s bottom.
pub(crate) fn compute_scroll_pill_origin(
    vp: Bounds<Pixels>,
    pill: Size<Pixels>,
    off: f32,
) -> Point<Pixels> {
    let x = vp.origin.x + ((vp.size.width - pill.width) * 0.5).max(px(0.0));
    point(x, vp.bottom() - pill.height - px(off))
}
/// Expands `viewport` downward when a negative inset places the pill past the host scroller edge.
pub(crate) fn compute_scroll_pill_mask(
    vp: Bounds<Pixels>,
    origin: Point<Pixels>,
    pill: Size<Pixels>,
) -> Bounds<Pixels> {
    let bottom = vp.bottom().max(origin.y + pill.height);
    Bounds::new(vp.origin, size(vp.size.width, bottom - vp.origin.y))
}
/// Counts messages whose laid-out bottom extends more than `1px` below `fold_y` (`use-messages-below.ts:143`).
pub(crate) fn count_messages_below(entries: &[(Pixels, usize)], fold_y: Pixels) -> usize {
    let cutoff = fold_y + px(1.0);
    entries
        .iter()
        .filter(|(b, _)| *b > cutoff)
        .map(|(_, w)| *w)
        .sum()
}
/// Keeps finite strictly positive pixel extensions; maps non-positive/non-finite inputs to `0.0`.
pub(crate) fn sanitize_fold_extension(ext: f32) -> f32 {
    if ext.is_finite() && ext > 0.0 {
        ext
    } else {
        0.0
    }
}
/// Downward fold extension below the stacked host scroller (`portal-composer.css:36-39`, `use-composer-metrics.ts:212,221`).
pub(crate) fn scroll_pill_fold_extension(dock_h: f32, surface_h: f32) -> f32 {
    if !dock_h.is_finite() || dock_h <= 0.0 || !surface_h.is_finite() || surface_h <= 0.0 {
        return 0.0;
    }
    let step = SCROLL_TO_BOTTOM_DOCK_BUCKET_PX;
    let db = (dock_h / step).round() * step;
    let sb = (surface_h.min(dock_h) / step).round() * step;
    sanitize_fold_extension((dock_h - db) + sb)
}
/// Adds a sanitized non-negative `fold_ext` to `viewport_bottom` via saturating finite addition.
pub(crate) fn scroll_pill_fold_y(vp_bottom: Pixels, fold_ext: f32) -> Pixels {
    let ext = sanitize_fold_extension(fold_ext);
    px(crate::markdown_render::inline_flow::add_finite(
        design(vp_bottom),
        ext,
    ))
}
/// Host-scrolled pill offset from dock height (`use-composer-metrics.ts:212`, `portal-composer.css:53`).
pub fn scroll_pill_bottom_inset(dock_h: f32) -> f32 {
    if !dock_h.is_finite() || dock_h <= 0.0 {
        return SCROLL_TO_BOTTOM_HOST_BOTTOM_INSET_PX;
    }
    let step = SCROLL_TO_BOTTOM_DOCK_BUCKET_PX;
    ((dock_h / step).round() * step - dock_h) - SCROLL_TO_BOTTOM_FADE_TRIM_PX
}
/// Applies `48px` show / `16px` hide hysteresis (`use-thread-bottom-follow.ts:54-77`).
pub fn resolve_scroll_pill_visible(dist: f32, was_visible: bool) -> bool {
    if !dist.is_finite() || dist <= SCROLL_TO_BOTTOM_HIDE_THRESHOLD_PX {
        false
    } else if dist > SCROLL_TO_BOTTOM_SHOW_THRESHOLD_PX {
        true
    } else {
        was_visible
    }
}
/// Returns `true` when content extends past `viewport_bottom` by more than `48px`.
pub(crate) fn is_scrolled_above_bottom(content_bottom: Pixels, viewport_bottom: Pixels) -> bool {
    resolve_scroll_pill_visible(design(content_bottom - viewport_bottom), false)
}
/// Zero-size sentinel at the bottom of the transcript scroll flow. Reads `content_mask().bounds`
/// and measured child bottoms in `prepaint`, then calls `window.defer_draw` below every menu (`scroll-to-bottom-button.tsx`).
pub(crate) struct FloatingScrollPill {
    fallback_count: usize,
    measured: Option<MessageBottoms>,
    bottom_offset_px: f32,
    pill_state: Option<ScrollPillState>,
    theme: Theme,
    handler: ActionHandler,
}
impl Element for FloatingScrollPill {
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
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            size: size(px(0.0).into(), px(0.0).into()),
            flex_shrink: 0.0,
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }
    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let viewport = window.content_mask().bounds;
        if !crate::view::sticky_prompt::is_valid_viewport(viewport) {
            return;
        }
        let (visible, bottom_offset_px, fold_ext) = match &self.pill_state {
            Some(state) => (
                state.update_visible(design(bounds.origin.y - viewport.bottom())),
                state.bottom_inset_px(),
                state.fold_extension_px(),
            ),
            None => (
                is_scrolled_above_bottom(bounds.origin.y, viewport.bottom()),
                self.bottom_offset_px,
                0.0,
            ),
        };
        if !visible {
            return;
        }
        let fold_y = scroll_pill_fold_y(viewport.bottom(), fold_ext);
        let count = self.measured.as_ref().and_then(|sink| {
            let entries = sink.borrow();
            (!entries.is_empty()).then(|| count_messages_below(&entries, fold_y))
        });
        let count = count.unwrap_or(self.fallback_count);
        let max_w = (count == 0)
            .then(|| scroll_pill_wrap_width(viewport.size.width))
            .flatten();
        let pill =
            build_scroll_to_bottom_pill((count > 0).then_some(count), &self.theme, &self.handler);
        let mut pill = pill
            .when_some(max_w, |el, w| el.max_w(w))
            .into_any_element();
        let avail = size(AvailableSpace::MaxContent, AvailableSpace::MinContent);
        let pill_size = pill.layout_as_root(avail, window, cx);
        let origin = compute_scroll_pill_origin(viewport, pill_size, bottom_offset_px);
        let mask = compute_scroll_pill_mask(viewport, origin, pill_size);
        let win_h = window.viewport_size().height;
        let (vp_b, bot) = (mask.bottom(), win_h.min(mask.bottom()));
        let clamped = if win_h > mask.origin.y { bot } else { vp_b };
        let bounds = Bounds::new(mask.origin, size(mask.size.width, clamped - mask.origin.y));
        window.defer_draw(
            pill,
            origin,
            TIMELINE_LAYER_PRIORITY,
            Some(ContentMask { bounds }),
        );
    }
    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}
/// Renders the floating pill pinned to the bottom center of the scroll viewport.
pub(crate) fn render_floating_scroll_to_bottom(
    fallback_count: usize,
    measured: Option<MessageBottoms>,
    bottom_offset_px: f32,
    pill_state: Option<ScrollPillState>,
    theme: &Theme,
    handler: &ActionHandler,
) -> FloatingScrollPill {
    let (theme, handler) = (*theme, Rc::clone(handler));
    FloatingScrollPill {
        fallback_count,
        measured,
        bottom_offset_px,
        pill_state,
        theme,
        handler,
    }
}
/// Builds the optional floating pill sentinel, clearing any host latch when unmounted.
pub(crate) fn optional_scroll_pill(
    count: Option<usize>,
    measured: Option<MessageBottoms>,
    self_scrolled: bool,
    pill_state: Option<&ScrollPillState>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<FloatingScrollPill> {
    let Some(n) = count else {
        let _ = pill_state.inspect(|s| s.hide());
        return None;
    };
    let (inset, state) = if self_scrolled {
        (SCROLL_TO_BOTTOM_BOTTOM_INSET_PX, None)
    } else {
        (SCROLL_TO_BOTTOM_HOST_BOTTOM_INSET_PX, pill_state.cloned())
    };
    Some(render_floating_scroll_to_bottom(
        n, measured, inset, state, theme, handler,
    ))
}
#[cfg(test)]
#[path = "widgets_tests.rs"]
mod tests;
