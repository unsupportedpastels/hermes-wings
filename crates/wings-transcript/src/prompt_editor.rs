//! A prompt being edited in its own bubble (`user-edit-composer.tsx`). The host owns the text input
//! and hands it over for one frame, like [`crate::clarify_slot`].

use std::cell::RefCell;
use std::sync::Arc;
use wings_ui::scale::px;

use gpui::{
    AnyElement, Div, ElementId, ImageSource, InteractiveElement, IntoElement, MouseButton,
    ObjectFit, ParentElement, RenderImage, SharedString, StatefulInteractiveElement, Styled,
    StyledImage, div, img, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::image_memory::solid_1x1_color;
use wings_ui::reveal::{RevealBar, RevealButton};

use crate::message_actions::{action_plate, user_message_group_name};
use crate::model::{ActionHandler, TranscriptAction, on_click_action};

/// Tallest the text gets before it scrolls (`max-h-48`).
const MAX_TEXT_HEIGHT_PX: f32 = 192.0;
/// Square thumbnail edge for an image chip added while editing a prompt.
const EDIT_THUMB_SIZE_PX: f32 = 20.0;

type CompositionCheck = Box<dyn Fn(&gpui::App) -> bool>;

/// The open editor, for the prompt `id`.
pub struct PromptEditorSlot {
    pub id: String,
    /// One lifetime per mounted input, independent of the projected row id.
    pub mount: std::rc::Weak<gpui::EntityId>,
    pub input: AnyElement,
    /// Names of the pictures added to the prompt.
    pub added: Vec<String>,
    /// Optional decoded thumbnail matching each entry in [`Self::added`].
    pub added_previews: Vec<Option<Arc<RenderImage>>>,
    /// There is something new to send.
    pub can_send: bool,
    /// Check the input at press time; the candidate can change between frames.
    pub is_composing: CompositionCheck,
    /// Optional host wrapper around the edit bubble (completions, key capture, drag-and-drop).
    pub wrap: Option<Box<dyn FnOnce(Div) -> Div>>,
}

thread_local! {
    static OPEN: RefCell<Option<PromptEditorSlot>> = const { RefCell::new(None) };
}

struct Restore(Option<PromptEditorSlot>);

impl Drop for Restore {
    fn drop(&mut self) {
        OPEN.with(|cell| *cell.borrow_mut() = self.0.take());
    }
}

/// Draws the transcript with `slot` in the bubble of its prompt.
pub fn with_prompt_editor<R>(slot: Option<PromptEditorSlot>, draw: impl FnOnce() -> R) -> R {
    let _restore = Restore(OPEN.with(|cell| cell.replace(slot)));
    draw()
}

pub(crate) fn take_editor(id: &str) -> Option<PromptEditorSlot> {
    OPEN.with(|cell| cell.borrow_mut().take_if(|slot| slot.id == id))
}

fn button(
    id: String,
    glyph: Icon,
    label: &'static str,
    action: TranscriptAction,
    theme: &Theme,
    handler: &ActionHandler,
    is_composing: Option<CompositionCheck>,
) -> RevealButton {
    let id = ElementId::Name(id.into());
    // The press must not take the focus: leaving an unchanged editor closes it.
    let face = action_plate(&id, glyph, theme)
        .when_some(is_composing, |face, composing| {
            // Don't arm a click if the user commits before releasing the button.
            face.capture_any_mouse_down(move |event, window, cx| {
                if event.button == MouseButton::Left && composing(cx) {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            })
        })
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default());
    RevealButton::new(id, label, face, on_click_action(handler, action)).tooltip(label)
}

fn has_image_ext(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
                | "heic"
                | "heif"
                | "tif"
                | "tiff"
                | "bmp"
                | "svg"
        )
    })
}

fn edit_image_thumb(
    prefix: &str,
    index: usize,
    preview: Option<Arc<RenderImage>>,
    theme: &Theme,
) -> Div {
    let inner = match preview {
        Some(image) => match solid_1x1_color(&image) {
            Some(color) => div()
                .size_full()
                .bg(color)
                .debug_selector(|| "edit-attachment-thumb-image".to_owned())
                .into_any_element(),
            None => img(ImageSource::Render(image))
                .size_full()
                .object_fit(ObjectFit::Cover)
                .debug_selector(|| "edit-attachment-thumb-image".to_owned())
                .id(ElementId::Name(
                    format!("{prefix}-edit-image-thumb-{index}").into(),
                ))
                .into_any_element(),
        },
        None => icon(Icon::Image, 12.0, theme.text_muted()).into_any_element(),
    };
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(EDIT_THUMB_SIZE_PX))
        .overflow_hidden()
        .rounded(px(radius::RADIUS_MD))
        .child(inner)
}

/// The bubble with the text input, the added pictures, and Cancel and Send at its end.
pub(crate) fn render_editor(
    prefix: &str,
    slot: PromptEditorSlot,
    bubble: Div,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    // A release can reach either this frame's listener or the next frame's listener.
    let Some(mount) = slot.mount.upgrade() else {
        return bubble;
    };
    let dispatch = handler.clone();
    let current: ActionHandler = std::rc::Rc::new(move |action, window, cx| {
        if slot.mount.upgrade().is_some() {
            dispatch(action, window, cx);
        }
    });
    let handler = &current;
    let mut previews = slot.added_previews.into_iter();
    let added = slot.added.into_iter().enumerate().map(|(i, name)| {
        let preview = previews.next().flatten();
        let show_thumb = preview.is_some() || has_image_ext(&name);
        let click = on_click_action(handler, TranscriptAction::RemoveEditImage(i));
        let label = SharedString::from(format!(
            "{} {name}",
            strings::BOTS_CANONICAL_REMOVE_ATTACHMENT
        ));
        div()
            .id(ElementId::Name(format!("{prefix}-edit-image-{i}").into()))
            .flex()
            .items_center()
            .gap(px(4.0))
            .px(px(6.0))
            .py(px(2.0))
            .rounded(px(radius::RADIUS_MD))
            .border_1()
            .border_color(theme.border_edge())
            .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
            .cursor_pointer()
            .focusable()
            .tab_stop(true)
            .aria_label(label)
            .on_click(click)
            .when(show_thumb, |el| {
                el.child(edit_image_thumb(prefix, i, preview, theme))
            })
            .child(SharedString::from(format!("{name} ×")))
    });
    let bar_id = SharedString::from(format!("{prefix}-edit-actions"));
    // At the end of the last line, without making a one-line prompt taller.
    let layout = div().flex_none().flex().gap(px(2.0)).my(px(-4.0));
    let group = user_message_group_name(prefix);
    let mut bar = RevealBar::new(bar_id, group, layout, theme).always_shown();
    bar = bar.button(button(
        format!("{prefix}-edit-attach"),
        Icon::Paperclip,
        strings::BOTS_CANONICAL_ATTACH_FILES,
        TranscriptAction::AttachToEdit,
        theme,
        handler,
        None,
    ));
    bar = bar.button(button(
        format!("{prefix}-edit-cancel"),
        Icon::Close,
        strings::COMMON_CANCEL,
        TranscriptAction::CancelEdit,
        theme,
        handler,
        None,
    ));
    if slot.can_send {
        bar = bar.button(button(
            format!("{prefix}-edit-send"),
            Icon::Send,
            strings::ASSISTANT_THREAD_SEND_EDITED,
            TranscriptAction::SendEdit,
            theme,
            handler,
            Some(slot.is_composing),
        ));
    }
    let text = div()
        .id(ElementId::Name(format!("{prefix}-edit-text").into()))
        .flex_1()
        .min_w_0()
        .max_h(px(MAX_TEXT_HEIGHT_PX))
        .overflow_y_scroll()
        .child(slot.input);
    let mut chips = added.peekable();
    let has_added = chips.peek().is_some();
    let outer = div().flex().flex_col().w_full().min_w_0().child(
        bubble
            .id(("inline-editor", *mount))
            .w_full()
            .max_w_full()
            .border_color(theme.focus_ring())
            .debug_selector(|| "aui_edit-composer-root".to_owned())
            .on_mouse_down(MouseButton::Left, crate::model::stop_selection_press)
            .child(div().flex().items_end().w_full().child(text).child(bar))
            .when(has_added, |el| {
                el.child(div().flex().flex_wrap().gap(px(4.0)).children(chips))
            }),
    );
    match slot.wrap {
        Some(wrap) => wrap(outer),
        None => outer,
    }
}
