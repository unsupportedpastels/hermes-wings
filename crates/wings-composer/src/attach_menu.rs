//! `+` Attach dropdown, attach action model, and reference formatting for the composer.
//!
//! The menu follows `584faae` `portal-attach-menu.tsx`: Simple shows files/photos and link with
//! the drag-or-paste tip; Advanced adds folder and the directive tip. Plugin attachment providers
//! appear after a separator when present.

use std::ops::Range;
use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    Anchor, App, Deferred, Div, InteractiveElement, MouseButton, MouseDownEvent, ParentElement,
    Pixels, Point, StatefulInteractiveElement, Styled, Window, div, point, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_i18n::templates;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{
    MENU_ROW_PX, menu_row, menu_row_base, menu_section_label, menu_separator, menu_surface,
};

use crate::connection_notice::render_attach_button;
use crate::context_menu::{ContextMenuState, EditCommand, render_context_menu};
use crate::menus::{
    MenuAnchor, TriggerBounds, bind_trigger_bounds, should_dismiss_outside, wrap_deferred_popover,
};
use crate::model::{ActionHandler, ComposerAction, ComposerMenu, ComposerState, on_click_action};
use crate::refs::format_ref_value;
use crate::view::CONTROL_SIZE_PX;

#[path = "plugin_rows.rs"]
pub(crate) mod plugin_rows;

#[path = "attach_dialogs.rs"]
pub mod dialogs;

/// Attach menu width (`w-60` / `240px`).
const ATTACH_MENU_WIDTH: f32 = 240.0;
/// Gap between the `+` trigger and the menu (`sideOffset={6}`).
const ATTACH_MENU_GAP: f32 = 6.0;

/// Starter prompts offered by the Prompt snippets dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptSnippet {
    CodeReview,
    ImplementationPlan,
    ExplainThis,
}

impl PromptSnippet {
    /// Every snippet in display order.
    pub const ALL: [Self; 3] = [
        Self::CodeReview,
        Self::ImplementationPlan,
        Self::ExplainThis,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::CodeReview => strings::COMPOSER_SNIPPETS_CODE_REVIEW_LABEL,
            Self::ImplementationPlan => strings::COMPOSER_SNIPPETS_IMPLEMENTATION_PLAN_LABEL,
            Self::ExplainThis => strings::COMPOSER_SNIPPETS_EXPLAIN_THIS_LABEL,
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::CodeReview => strings::COMPOSER_SNIPPETS_CODE_REVIEW_DESCRIPTION,
            Self::ImplementationPlan => strings::COMPOSER_SNIPPETS_IMPLEMENTATION_PLAN_DESCRIPTION,
            Self::ExplainThis => strings::COMPOSER_SNIPPETS_EXPLAIN_THIS_DESCRIPTION,
        }
    }

    /// Text inserted into the draft.
    pub const fn text(self) -> &'static str {
        match self {
            Self::CodeReview => strings::COMPOSER_SNIPPETS_CODE_REVIEW_TEXT,
            Self::ImplementationPlan => strings::COMPOSER_SNIPPETS_IMPLEMENTATION_PLAN_TEXT,
            Self::ExplainThis => strings::COMPOSER_SNIPPETS_EXPLAIN_THIS_TEXT,
        }
    }
}

/// Actions emitted by the Attach menu, its dialogs, and the right-click context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachAction {
    Folder,
    Images,
    PasteImage,
    OpenUrl,
    OpenSnippets,
    /// Submits the URL currently typed in the host-owned dialog input.
    SubmitUrl,
    InsertSnippet(PromptSnippet),
    CloseDialog,
    /// Opens the context menu at a window-space position.
    OpenContext(Point<Pixels>),
    Edit(EditCommand),
    /// Replaces a misspelled word if `range` still holds `word`.
    ReplaceWord {
        range: Range<usize>,
        word: String,
        replacement: String,
    },
    /// Adds a misspelled word to the user's custom spellcheck dictionary.
    AddToDictionary(String),
    /// Runs what a plugin attached to its item in `area`.
    Plugin {
        area: &'static str,
        plugin: String,
        id: String,
    },
}

/// Attach dialog currently open above the composer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ComposerModal {
    #[default]
    None,
    Url,
    Snippets,
}

/// Right-click snapshot plus the active attach dialog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AttachUiState {
    pub context: ContextMenuState,
    pub modal: ComposerModal,
    /// Host-defined chat identity the dialog was opened for.
    pub modal_scope: Option<String>,
}

/// Applies the pure state transition for `act`; drafts, pickers, and the clipboard stay
/// with the host.
pub(crate) fn apply_attach_action(state: &mut ComposerState, act: AttachAction) -> bool {
    if let AttachAction::OpenContext(position) = act {
        let context = ContextMenuState {
            position,
            ..ContextMenuState::default()
        };
        let changed =
            state.open_menu != ComposerMenu::Context || state.menu_ui.context.position != position;
        state.open_menu = ComposerMenu::Context;
        state.menu_ui.context = context;
        state.reset_model_menu_transient();
        return state.dismiss_completions() | changed;
    }
    let modal = match act {
        AttachAction::OpenUrl => ComposerModal::Url,
        AttachAction::OpenSnippets => ComposerModal::Snippets,
        _ => ComposerModal::None,
    };
    let changed = std::mem::replace(&mut state.menu_ui.modal, modal) != modal;
    if modal == ComposerModal::None {
        state.menu_ui.modal_scope = None;
    }
    state.apply_action(ComposerAction::DismissMenu) | state.dismiss_completions() | changed
}

/// Formats a `@kind:value` reference, refusing values the reference syntax cannot carry.
fn reference(kind: &str, value: &str) -> Option<String> {
    let unquotable = ['`', '"', '\''].iter().all(|q| value.contains(*q));
    let unsafe_char = |c: char| {
        c.is_control()
            || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
    };
    if value.is_empty() || unquotable || value.contains(unsafe_char) {
        return None;
    }
    Some(format!("@{kind}:{}", format_ref_value(value, Some(kind))))
}

/// Returns the `@url:` reference for a complete `http(s)://` URL without credentials.
pub fn url_reference(raw: &str) -> Option<String> {
    let url = raw.trim();
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or_default();
    if authority.is_empty()
        || authority.starts_with(':')
        || authority.contains('@')
        || url.contains(char::is_whitespace)
    {
        return None;
    }
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    reference("url", url)
}

/// Returns the `@folder:` reference for a picked directory path.
pub fn folder_reference(path: &str) -> Option<String> {
    reference("folder", path)
}

/// Returns the `@file:` reference for a file path.
pub fn file_reference(path: &str) -> Option<String> {
    reference("file", path)
}

/// Returns the `@line:` reference for lines `start` to `end` of a file, counted from 1.
pub fn line_reference(path: &str, start: usize, end: usize) -> Option<String> {
    let lines = if end > start {
        format!("{start}-{end}")
    } else {
        start.to_string()
    };
    reference("line", &format!("{path}:{lines}"))
}

/// One selectable row in the Attach or context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RowSpec {
    pub(crate) key: &'static str,
    pub(crate) label: &'static str,
    pub(crate) icon: Option<Icon>,
    pub(crate) action: ComposerAction,
    pub(crate) enabled: bool,
}

/// Returns the `+` menu's built-in rows (`portal-attach-menu.tsx:99-112`). Simple mode omits
/// Folder; images, paste, and snippets stay in the context menu.
pub(crate) fn plus_rows(advanced: bool) -> Vec<RowSpec> {
    let row = |key, label, icon, action| RowSpec {
        key,
        label,
        icon: Some(icon),
        action,
        enabled: true,
    };
    let act = ComposerAction::Attach;
    let mut rows = vec![
        row(
            "files",
            strings::COMPOSER_FILES_AND_PHOTOS,
            Icon::FileText,
            ComposerAction::AttachFile,
        ),
        row(
            "url",
            strings::COMPOSER_LINK,
            Icon::Link,
            act(AttachAction::OpenUrl),
        ),
    ];
    if advanced {
        rows.push(row(
            "folder",
            strings::COMPOSER_FOLDER,
            Icon::Folder,
            act(AttachAction::Folder),
        ));
    }
    rows
}

/// Returns the five attach rows of the context menu.
pub(crate) fn attach_rows(enabled: bool, paste_image: bool) -> [RowSpec; 5] {
    let row = |key, label, icon, action, enabled| RowSpec {
        key,
        label,
        icon: Some(icon),
        action,
        enabled,
    };
    let act = ComposerAction::Attach;
    [
        row(
            "files",
            strings::COMPOSER_FILES,
            Icon::FileText,
            ComposerAction::AttachFile,
            enabled,
        ),
        row(
            "folder",
            strings::COMPOSER_FOLDER,
            Icon::Folder,
            act(AttachAction::Folder),
            enabled,
        ),
        row(
            "images",
            strings::COMPOSER_IMAGES,
            Icon::Image,
            act(AttachAction::Images),
            enabled,
        ),
        row(
            "paste-image",
            strings::COMPOSER_PASTE_IMAGE,
            Icon::Clipboard,
            act(AttachAction::PasteImage),
            enabled && paste_image,
        ),
        row(
            "url",
            strings::COMPOSER_URL,
            Icon::Link,
            act(AttachAction::OpenUrl),
            enabled,
        ),
    ]
}

/// Returns the row opening the Prompt snippets dialog.
pub(crate) fn snippets_row() -> RowSpec {
    RowSpec {
        key: "snippets",
        label: strings::COMPOSER_PROMPT_SNIPPETS,
        icon: Some(Icon::MessageText),
        action: ComposerAction::Attach(AttachAction::OpenSnippets),
        enabled: true,
    }
}

/// Renders `spec`, dropping hover and click while it is disabled.
pub(crate) fn render_row(
    scope: &'static str,
    spec: RowSpec,
    theme: &Theme,
    handler: &ActionHandler,
) -> wings_ui::menu_nav::NavRow {
    let id = format!("{scope}-{}", spec.key);
    let selector = id.clone();
    let label = spec.label;
    let name = gpui::SharedString::from(label);
    let enabled = spec.enabled;
    let nav_action = spec.action.clone();
    let row = if enabled {
        menu_row(gpui::SharedString::from(id), label, spec.icon, false, theme)
            .on_click(on_click_action(handler, spec.action))
    } else {
        menu_row_base(theme)
            .id(gpui::SharedString::from(id))
            .cursor_default()
            .opacity(theme.opacity_disabled())
            .when_some(spec.icon, |el, kind| {
                el.child(icon(kind, spacing::PORTAL_ICON_SIZE, theme.text_tertiary()))
            })
            .child(div().min_w_0().child(label))
    }
    .debug_selector(move || selector)
    .role(gpui::accesskit::Role::MenuItem)
    .aria_label(name);
    if enabled {
        crate::menu_nav::row(scope, label, nav_action, theme, handler, row)
    } else {
        wings_ui::menu_nav::disabled_item(scope, label, row)
    }
}

/// Returns the Attach menu footer tip (`portal-attach-menu.tsx:122`).
pub(crate) fn tip_text_for(advanced: bool, is_macos: bool) -> String {
    if advanced {
        strings::COMPOSER_ATTACH_TIP_ADVANCED.to_owned()
    } else {
        let paste = if is_macos { "\u{2318}V" } else { "Ctrl+V" };
        templates::attach_tip_simple(paste)
    }
}

fn build_tip_row(advanced: bool, theme: &Theme) -> Div {
    div()
        .flex_none()
        .debug_selector(|| "portal-composer-attach-tip".to_owned())
        .px(px(MENU_ROW_PX))
        .py(px(4.0))
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .text_color(theme.text_secondary())
        .child(tip_text_for(advanced, cfg!(target_os = "macos")))
}

/// Closes a menu on a press outside it, except on the button that opened it.
pub(crate) fn dismiss_beside_trigger(
    handler: &ActionHandler,
    anchor: MenuAnchor,
) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    let handler = Rc::clone(handler);
    move |ev, window, cx| {
        // A left press on that button closes through its own toggle; dismissing here would reopen it.
        let trigger = match anchor {
            MenuAnchor::Bounds(b) if ev.button == MouseButton::Left => Some(b),
            _ => None,
        };
        if should_dismiss_outside(ev.position, None, trigger) {
            handler(ComposerAction::DismissMenu, window, cx);
        }
    }
}

fn build_attach_menu_surface(
    anchor: MenuAnchor,
    advanced: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let scope = crate::menu_nav::ATTACH_MENU_ID;
    let plugins = plugin_rows::attach(theme, handler);
    let surface = menu_surface(theme)
        .w(px(ATTACH_MENU_WIDTH))
        .debug_selector(move || scope.to_owned())
        .on_mouse_down_out(dismiss_beside_trigger(handler, anchor))
        .child(menu_section_label(strings::COMPOSER_ATTACH_LABEL, theme))
        .children(
            plus_rows(advanced)
                .into_iter()
                .map(|r| render_row(scope, r, theme, handler)),
        )
        .when(!plugins.is_empty(), |el| {
            el.child(
                menu_separator(theme).debug_selector(|| "composer-attach-plugin-sep".to_owned()),
            )
        })
        .children(plugins)
        .child(menu_separator(theme))
        .child(build_tip_row(advanced, theme));
    crate::menu_nav::wrap_surface(scope, surface)
}

/// Renders the Attach menu above the `+` trigger.
pub(crate) fn render_attach_menu(
    anchor: MenuAnchor,
    advanced: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Deferred {
    wrap_deferred_popover(
        anchor,
        Anchor::BottomLeft,
        Anchor::TopLeft,
        point(px(0.0), px(-ATTACH_MENU_GAP)),
        build_attach_menu_surface(anchor, advanced, theme, handler),
    )
}

/// Renders the `+` trigger with its Attach menu, and mounts the context menu while open.
pub(crate) fn render_attach_slot(
    state: &ComposerState,
    anchor: MenuAnchor,
    sink: Option<&TriggerBounds>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let open = state.open_menu == ComposerMenu::Attach && !state.send_disabled;
    let open_bg = theme.token_color("portal-raw-ink-10", colors::PORTAL_RAW_INK_10);
    let trigger = render_attach_button(state.send_disabled, CONTROL_SIZE_PX, theme, handler)
        .debug_selector(|| "composer-attach".to_owned())
        .when(open, |el| el.bg(open_bg));
    let menu = if open {
        Some(render_attach_menu(
            anchor,
            !state.status_ui.simple,
            theme,
            handler,
        ))
    } else if state.open_menu == ComposerMenu::Context {
        Some(render_context_menu(state, theme, handler))
    } else {
        None
    };
    let wrap = div()
        .flex_none()
        .flex()
        .items_start()
        .child(trigger)
        .when_some(menu, |el, menu| {
            el.child(div().flex_none().w_0().h_0().child(menu))
        });
    bind_trigger_bounds(wrap, ComposerMenu::Attach, sink)
}

#[cfg(test)]
#[path = "attach_menu_tests.rs"]
mod tests;
