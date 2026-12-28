//! The Open pill over a link chip in the composer (`app/chat/composer/directive-actions.tsx`):
//! clicking the chip places the caret, so hovering it offers a way to follow the link.

use std::ops::Range;
use std::time::Duration;
use wings_ui::scale::px;

use gpui::{
    Anchor, AnyElement, Bounds, Context, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Pixels, Point, SharedString, StatefulInteractiveElement, Styled, Task, anchored,
    div, point,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::tooltip::{TipKind, effective_delay, tooltip_surface};
use wings_ui::z_order::{POPOVER, TOAST, deferred_layer};

use crate::input::{ComposerInput, ComposerInputEvent};
use crate::input_element::TextLayout;
use crate::ref_display::{chip_title, unwrap_ref_value};
use crate::refs::{ChipSpan, ChipTone, chip_spans};

/// Time to cross the gap between the chip and its pill.
const HIDE_DELAY: Duration = Duration::from_millis(500);

/// Vertical clearance reserved for a portal tooltip (`17.4px` line + `12px` pad + `2px` border + `4px` gap).
const TIP_BAND_H: f32 = 36.0;

/// Target opened when the user clicks a hovered chip's Open pill (`directive-text.tsx:364-375`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PillTarget {
    Url(String),
    Session(String),
}

struct HoverTip {
    raw_token: String,
    text: String,
    at: Point<Pixels>,
    below: bool,
    visible: bool,
    _show: Option<Task<()>>,
}

/// Floating overlays anchored to the hovered reference chip (Open pill and tooltip).
#[derive(Default)]
pub(crate) struct LinkPill {
    shown: Option<(PillTarget, String, Point<Pixels>)>,
    hide: Option<Task<()>>,
    tip: Option<HoverTip>,
}

impl LinkPill {
    /// Drops the tooltip and cancels its timer. Returns `true` when it was visible.
    pub(crate) fn dismiss_tip(&mut self) -> bool {
        self.tip.take().is_some_and(|t| t.visible)
    }

    /// Clears both the Open pill and the tooltip, canceling pending timers.
    pub(crate) fn clear(&mut self) {
        self.shown = None;
        self.hide = None;
        self.tip = None;
    }

    /// Dismisses the floating Open pill (and any tooltip). Returns `true` when the pill was shown.
    pub(crate) fn dismiss_shown(&mut self) -> bool {
        let had = self.shown.is_some();
        self.clear();
        had
    }
}

/// The chip that covers byte `at` of `text`, if any.
fn chip_at(text: &str, at: usize) -> Option<ChipSpan> {
    chip_spans(text).into_iter().find(|c| c.range.contains(&at))
}

/// Unquoted non-empty value after `@session:`, or `None` for empty/non-session tokens.
pub(crate) fn session_pill_value(token: &str) -> Option<&str> {
    let raw = token.strip_prefix("@session:")?;
    let val = unwrap_ref_value(raw);
    (!val.trim().is_empty()).then_some(val)
}

/// Actionable target of a chip, if it is an `http(s)` `@url:` or non-empty `@session:`.
fn pill_target_from_chip(text: &str, chip: &ChipSpan) -> Option<PillTarget> {
    let token = text.get(chip.range.clone())?;
    match chip.tone {
        ChipTone::Url => {
            let raw = token.strip_prefix("@url:")?;
            let url = unwrap_ref_value(raw);
            let web = url.starts_with("https://") || url.starts_with("http://");
            web.then(|| PillTarget::Url(url.to_owned()))
        }
        ChipTone::Session => session_pill_value(token).map(|v| PillTarget::Session(v.to_owned())),
        _ => None,
    }
}

/// The web address of the link chip that covers byte `at` of `text`.
#[cfg(test)]
fn link_at(text: &str, at: usize) -> Option<(Range<usize>, String)> {
    let chip = chip_at(text, at)?;
    match pill_target_from_chip(text, &chip)? {
        PillTarget::Url(url) => Some((chip.range, url)),
        PillTarget::Session(_) => None,
    }
}

impl ComposerInput {
    /// Returns the chip under `position` along with its first visual row box.
    fn hovered_chip(
        &self,
        position: Point<Pixels>,
    ) -> Option<(Range<usize>, ChipSpan, Bounds<Pixels>)> {
        let (at, _) = self.hit_test_position(position);
        let text = self.text();
        let chip =
            chip_at(text, at).or_else(|| at.checked_sub(1).and_then(|prev| chip_at(text, prev)))?;
        let rects = self.link_rects(&chip.range);
        // The nearest character is not always the one under the pointer.
        let hit = rects.iter().any(|r| r.contains(&position));
        let first = *rects.first().filter(|_| hit)?;
        Some((chip.range.clone(), chip, first))
    }

    fn caret_overlaps_tip(
        &self,
        layout: &TextLayout,
        bounds: Bounds<Pixels>,
        chip: Bounds<Pixels>,
        label: &str,
        below: bool,
    ) -> bool {
        if !self.draft.selection().is_empty() || layout.rows.is_empty() {
            return false;
        }
        let head = self.draft.state.head;
        let row = layout.caret_row(head, self.upstream);
        if row >= layout.rows.len() {
            return false;
        }
        let lh = layout.line_height.max(px(1.0));
        let c_top = bounds.top() + lh * row as f32;
        let c_bot = c_top + lh;
        let (b_top, b_bot) = if below {
            (chip.bottom(), chip.bottom() + px(TIP_BAND_H))
        } else {
            (chip.top() - px(TIP_BAND_H), chip.top())
        };
        if c_top >= b_bot || c_bot <= b_top {
            return false;
        }
        let d_head = layout.to_display(head);
        let c_x = bounds.left() + layout.x_for_display(row, d_head) - self.scroll_x;
        let est_w = (label.chars().count() as f32 * 7.5 + 24.0).max(60.0);
        c_x >= chip.left() - px(4.0) && c_x <= chip.left() + px(est_w) + px(4.0)
    }

    fn update_ref_tip(
        &mut self,
        next: Option<(String, String, Bounds<Pixels>, bool)>,
        cx: &mut Context<Self>,
    ) {
        let resolved = next.and_then(|(raw_token, title, first, has_pill)| {
            let (bounds, layout) = (self.last_bounds?, self.cached_layout()?);
            let mut below = has_pill;
            if self.caret_overlaps_tip(layout, bounds, first, &title, below) {
                if !has_pill && !self.caret_overlaps_tip(layout, bounds, first, &title, !below) {
                    below = !below;
                } else {
                    return None;
                }
            }
            let at = if below {
                point(first.left(), first.bottom())
            } else {
                first.origin
            };
            Some((raw_token, title, at, below))
        });
        let Some((raw_token, title, at, below)) = resolved else {
            if self.link_pill.dismiss_tip() {
                cx.notify();
            }
            return;
        };
        if self.link_pill.tip.as_ref().is_some_and(|t| {
            t.raw_token == raw_token && t.text == title && t.at == at && t.below == below
        }) {
            return;
        }
        let was_visible = self.link_pill.tip.as_ref().is_some_and(|t| t.visible);
        let delay = if was_visible {
            Duration::ZERO
        } else {
            effective_delay(TipKind::Default)
        };
        if delay.is_zero() {
            self.link_pill.tip = Some(HoverTip {
                raw_token,
                text: title,
                at,
                below,
                visible: true,
                _show: None,
            });
            cx.notify();
        } else {
            let task = cx.spawn(async move |weak, cx| {
                cx.background_executor().timer(delay).await;
                let _ = weak.update(cx, |input, cx| {
                    if let Some(tip) = input.link_pill.tip.as_mut() {
                        tip.visible = true;
                        tip._show = None;
                        cx.notify();
                    }
                });
            });
            self.link_pill.tip = Some(HoverTip {
                raw_token,
                text: title,
                at,
                below,
                visible: false,
                _show: Some(task),
            });
        }
    }

    pub(crate) fn hover_link(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if self.masked || self.single_line {
            if self.link_pill.shown.is_some() || self.link_pill.tip.is_some() {
                self.link_pill.clear();
                cx.notify();
            }
            return;
        }
        let hit = self.hovered_chip(position);
        let (pill, tip) = match hit {
            Some((range, chip, first)) => {
                let token = self.text().get(range).unwrap_or_default().to_owned();
                let pill = pill_target_from_chip(self.text(), &chip)
                    .map(|target| (target, token.clone(), first.origin));
                let has_pill = pill.is_some();
                let title = chip_title(&token).map(str::to_owned);
                let tip = title.map(|t| (token, t, first, has_pill));
                (pill, tip)
            }
            None => (None, None),
        };
        self.update_ref_tip(tip, cx);
        match pill {
            Some(found) => {
                self.link_pill.hide = None;
                if self.link_pill.shown.as_ref() != Some(&found) {
                    self.link_pill.shown = Some(found);
                    cx.notify();
                }
            }
            None => self.schedule_hide_pill(cx),
        }
    }

    fn schedule_hide_pill(&mut self, cx: &mut Context<Self>) {
        if self.link_pill.shown.is_none() || self.link_pill.hide.is_some() {
            return;
        }
        self.link_pill.hide = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(HIDE_DELAY).await;
            let _ = weak.update(cx, |input, cx| {
                input.link_pill.shown = None;
                input.link_pill.hide = None;
                cx.notify();
            });
        }));
    }

    pub(crate) fn leave_link(&mut self, cx: &mut Context<Self>) {
        if self.link_pill.dismiss_tip() {
            cx.notify();
        }
        self.schedule_hide_pill(cx);
    }

    pub(crate) fn render_ref_overlays(&self, theme: &Theme, cx: &Context<Self>) -> Vec<AnyElement> {
        [
            self.render_link_pill(theme, cx),
            self.render_ref_tooltip(theme, cx),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    pub(crate) fn render_ref_tooltip(
        &self,
        theme: &Theme,
        _cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if self.masked || self.single_line {
            return None;
        }
        let tip = self.link_pill.tip.as_ref().filter(|t| t.visible)?;
        if !self.text().contains(&tip.raw_token) {
            return None;
        }
        let bubble = div()
            .id("composer-ref-tooltip")
            .debug_selector(|| "composer-ref-tooltip".to_owned())
            .child(tooltip_surface(SharedString::from(tip.text.clone()), theme));
        let padded = if tip.below {
            div().pt(px(4.0)).child(bubble)
        } else {
            div().pb(px(4.0)).child(bubble)
        };
        let anchor = anchored()
            .position(tip.at)
            .anchor(if tip.below {
                Anchor::TopLeft
            } else {
                Anchor::BottomLeft
            })
            .snap_to_window_with_margin(px(8.0))
            .child(padded);
        Some(deferred_layer(anchor, TOAST).into_any_element())
    }

    fn activate_pill(&mut self, target: PillTarget, external: bool, cx: &mut Context<Self>) {
        self.link_pill = LinkPill::default();
        match target {
            PillTarget::Url(url) => cx.emit(ComposerInputEvent::OpenLink(url, external)),
            PillTarget::Session(val) => cx.emit(ComposerInputEvent::OpenSession(val)),
        }
        cx.notify();
    }

    pub(crate) fn render_link_pill(&self, theme: &Theme, cx: &Context<Self>) -> Option<AnyElement> {
        if self.masked || self.single_line {
            return None;
        }
        let (target, raw_token, at) = self.link_pill.shown.clone()?;
        // The chip may have been edited away under a parked pointer.
        if !self.text().contains(&raw_token) {
            return None;
        }
        let hover = theme.floating().blend(theme.control_hover());
        let ink = theme.text_primary();
        let pill = div()
            .id("composer-link-open")
            .debug_selector(|| "composer-link-open".to_owned())
            .flex()
            .items_center()
            .gap(px(6.0))
            .h(px(spacing::COMPOSER_CONTROL_SIZE))
            .px(px(10.0))
            .rounded_full()
            .border_1()
            .border_color(theme.border_floating())
            .bg(theme.floating())
            .shadow(theme.shadow_floating())
            .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
            .text_color(theme.text_secondary())
            .cursor_pointer()
            .occlude()
            .hover(move |s| s.bg(hover).text_color(ink))
            .on_hover(cx.listener(|input, over: &bool, _, cx| {
                if *over {
                    input.link_pill.hide = None;
                } else {
                    input.leave_link(cx);
                }
            }))
            // The press must not reach the editor and move the caret.
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(cx.listener(move |input, event: &gpui::ClickEvent, _, cx| {
                let external = event.modifiers().secondary(cx);
                input.activate_pill(target.clone(), external, cx);
            }))
            .child(icon(Icon::ExternalLink, 12.0, theme.text_tertiary()))
            .child(SharedString::new_static(strings::COMPOSER_OPEN_DIRECTIVE));
        let anchor = anchored()
            .position(at)
            .anchor(Anchor::BottomLeft)
            .snap_to_window_with_margin(px(8.0))
            .child(div().pb(px(4.0)).child(pill));
        Some(deferred_layer(anchor, POPOVER).into_any_element())
    }

    #[cfg(test)]
    pub(crate) fn active_ref_tip_text(&self) -> Option<&str> {
        self.link_pill
            .tip
            .as_ref()
            .filter(|t| t.visible)
            .map(|t| t.text.as_str())
    }

    #[cfg(test)]
    pub(crate) fn active_ref_tip_below(&self) -> Option<bool> {
        self.link_pill
            .tip
            .as_ref()
            .filter(|t| t.visible)
            .map(|t| t.below)
    }
    #[cfg(test)]
    pub(crate) fn active_pill_session(&self) -> Option<&str> {
        match self.link_pill.shown.as_ref().map(|(t, _, _)| t) {
            Some(PillTarget::Session(v)) => Some(v.as_str()),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn activate_link_pill_for_test(&mut self, external: bool, cx: &mut Context<Self>) {
        if let Some((target, _, _)) = self.link_pill.shown.clone() {
            self.activate_pill(target, external, cx);
        }
    }

    #[cfg(test)]
    pub(crate) fn active_pill_snapshot(&self) -> Option<(PillTarget, String, Point<Pixels>)> {
        self.link_pill.shown.clone()
    }

    #[cfg(test)]
    pub(crate) fn active_tip_snapshot(&self) -> Option<(String, String, Point<Pixels>, bool)> {
        self.link_pill
            .tip
            .as_ref()
            .map(|t| (t.raw_token.clone(), t.text.clone(), t.at, t.visible))
    }
}

#[cfg(test)]
#[path = "ref_hover_tests.rs"]
mod hover_tests;

#[cfg(test)]
mod tests {
    use super::link_at;

    #[test]
    fn only_web_links_offer_open() {
        let url = |text: &str, at: usize| link_at(text, at).map(|(_, url)| url);
        let text = "see @url:https://example.com/a and @file:src/a.rs";
        assert_eq!(url(text, 6).as_deref(), Some("https://example.com/a"));
        assert_eq!(url(text, 1), None);
        assert_eq!(url(text, 40), None);
        let quoted = "@url:`https://example.com/a_(b)`";
        assert_eq!(url(quoted, 3).as_deref(), Some("https://example.com/a_(b)"));
        for bad in [
            "@url:javascript:alert(1)",
            "@url:file:///etc/passwd",
            "@url:x",
        ] {
            assert_eq!(url(bad, 3), None, "{bad}");
        }
    }
}
