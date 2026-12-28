//! Connect and Install cards (`components/assistant-ui/connector-tool.tsx`, `mcp-setup-tool.tsx`,
//! `catalog-install-tool.tsx`, `components/ui/connector-card.tsx`): one quiet surface, one row per
//! app, one verb per row. A row's state comes from the backend alone. Nothing here approves
//! anything: every answer starts with a click on that row.

use gpui::{
    Div, ElementId, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement, SharedString,
    Stateful, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::{format_plural, get, strings as s};
use wings_i18n::text;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::icon::{icon, spinner};
use wings_ui::scale::{chat_px, px};
use wings_ui::theme::FONT_MONO;

use crate::hover::conversation_fill;
use crate::model::{ActionHandler, TranscriptAction, on_click_action};

#[path = "connection_logo.rs"]
mod logo;
#[path = "connection_card_model.rs"]
mod model;
use model::platform;
pub use model::{
    ConnectionCard, ConnectionTargetItem, ConnectionUi, ConnectionVerb, app_title, row_key,
    safe_link,
};

const MAX_WIDTH_PX: f32 = 512.0;
const ROW_PADDING_PX: f32 = 14.0;
const LOGO_PX: f32 = 24.0;
const SMALL_PX: f32 = 11.0;
const CATALOG_LINE_PX: f32 = 18.0;

fn mcp_verb(t: &ConnectionTargetItem) -> &'static str {
    match t.action.as_str() {
        "authorize" => s::ASSISTANT_MCP_SETUP_AUTHORIZE_ACTION,
        "disable" => s::ASSISTANT_MCP_SETUP_DISABLE_ACTION,
        "enable" => s::ASSISTANT_MCP_SETUP_ENABLE_ACTION,
        "remove" => s::ASSISTANT_MCP_SETUP_REMOVE_ACTION,
        _ if t.update => s::ASSISTANT_MCP_SETUP_UPDATE_ACTION,
        _ => s::ASSISTANT_MCP_SETUP_INSTALL_ACTION,
    }
}

struct View<'a> {
    card: &'a ConnectionCard,
    ui: &'a ConnectionUi,
    theme: &'a Theme,
    handler: &'a ActionHandler,
}

impl View<'_> {
    fn id(&self, part: &str, row: &str) -> ElementId {
        ElementId::Name(format!("conn-{part}-{}-{row}", self.card.op_id).into())
    }

    fn on(
        &self,
        verb: ConnectionVerb,
    ) -> impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static {
        let action = TranscriptAction::Connection {
            op_id: self.card.op_id.clone(),
            verb,
        };
        on_click_action(self.handler, action)
    }

    fn small(&self, text: impl Into<SharedString>, color: Hsla) -> Div {
        div()
            .min_w_0()
            .text_size(chat_px(font_size::CONVERSATION_CAPTION_FONT_SIZE))
            .line_height(chat_px(line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT))
            .text_color(color)
            .child(text.into())
    }

    /// The row's one main verb: a tinted 24 px box on the row's edge.
    fn main_button(
        &self,
        row: &str,
        label: &'static str,
        verb: Option<ConnectionVerb>,
        busy: bool,
    ) -> Stateful<Div> {
        let primary = self.theme.token_color("dt-primary", colors::DT_PRIMARY);
        let hover = primary.opacity(0.18);
        div()
            .id(self.id("main", row))
            .debug_selector(|| "connection-main".to_owned())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(4.0))
            .h(px(24.0))
            .min_w(px(if self.card.is_catalog() { 0.0 } else { 88.0 }))
            .px(px(10.0))
            .rounded(px(radius::PORTAL_RADIUS_SURFACE))
            .border_1()
            .border_color(primary.opacity(0.25))
            .bg(primary.opacity(0.10))
            .text_size(px(12.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(primary)
            .whitespace_nowrap()
            .when(busy, |b| b.child(spinner(12.0, primary)))
            .child(label)
            .map(|b| match verb.filter(|_| !busy) {
                Some(verb) => b
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(self.on(verb)),
                None => b.opacity(self.theme.opacity_disabled()),
            })
    }

    fn quiet_button(
        &self,
        part: &str,
        row: &str,
        label: &'static str,
        verb: ConnectionVerb,
    ) -> Stateful<Div> {
        let ink = self.theme.text_primary();
        div()
            .id(self.id(part, row))
            .flex()
            .flex_none()
            .items_center()
            .h(px(24.0))
            .px(px(6.0))
            .rounded(px(radius::PORTAL_RADIUS_TILE))
            .text_size(px(12.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(self.theme.text_tertiary())
            .cursor_pointer()
            .hover(move |s| s.text_color(ink))
            .on_click(self.on(verb))
            .child(label)
    }

    fn logo(&self, name: &str, title: &str, size: f32) -> Div {
        logo::render(name, title, size, self.ui, self.theme)
    }

    fn success(&self) -> Hsla {
        self.theme
            .token_color("color-ds-success", colors::COLOR_DS_SUCCESS)
    }

    fn danger(&self) -> Hsla {
        self.theme
            .token_color("color-ds-danger", colors::COLOR_DS_DANGER)
    }

    fn connector_row(&self, t: &ConnectionTargetItem) -> Div {
        let theme = self.theme;
        let key = row_key(&self.card.op_id, &t.name);
        let verb = self.card.verb(t);
        let link = matches!(verb, Some(ConnectionVerb::OpenLink(_)));
        let mcp = t.kind == "mcp";
        let waits = matches!(t.state.as_str(), "pending" | "initiated");
        let waiting = (link && waits && self.ui.opened.contains(&key))
            || (mcp && t.state == "initiated" && !link);
        let reissuing = self.ui.reissuing.contains(&key);
        let cue = if waiting && (link || !mcp) {
            Some((s::CONNECTORS_WAITING.to_owned(), theme.text_tertiary()))
        } else if t.failed() {
            let detail = if mcp { t.detail.trim() } else { "" };
            Some((detail.to_owned(), self.danger()))
        } else if mcp && !t.detail.trim().is_empty() && !t.resolved() {
            Some((t.detail.trim().to_owned(), theme.text_tertiary()))
        } else {
            None
        };
        let label = match &verb {
            Some(ConnectionVerb::Reissue(_)) => s::CONNECTORS_RETRY,
            Some(ConnectionVerb::OpenLink(_)) if mcp && t.action != "authorize" => {
                s::CONNECTORS_OPEN_IN_BROWSER
            }
            _ if mcp => mcp_verb(t),
            _ => s::CONNECTORS_CONNECT,
        };
        let right = if t.state == "connected" {
            let ok = self.success();
            let words = self.small(s::CONNECTORS_CONNECTED, ok);
            Some(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(icon(Icon::Check, 16.0, ok))
                    .child(words),
            )
        } else if matches!(t.state.as_str(), "not_connected" | "skipped") {
            None
        } else {
            // A row with no link yet keeps its button, held, so the row does not jump.
            let busy = reissuing || t.sending || (mcp && t.state == "initiated" && !link);
            let button = self.main_button(&t.name, label, verb, busy);
            Some(div().flex_none().child(button))
        };
        let title = t.title();
        let glyph = cue.as_ref().map(|(_, color)| {
            if waiting {
                spinner(14.0, theme.token_color("dt-primary", colors::DT_PRIMARY))
                    .into_any_element()
            } else {
                icon(Icon::Error, 14.0, *color).into_any_element()
            }
        });
        let head = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .min_h(px(32.0))
            .gap_x(px(10.0))
            .gap_y(px(6.0))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(10.0))
                    .child(self.logo(&t.name, &title, LOGO_PX))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_x(px(8.0))
                            .child(div().min_w_0().child(SharedString::from(title)))
                            .when_some(cue, |line, (words, color)| {
                                line.child(
                                    div()
                                        .flex()
                                        .min_w_0()
                                        .items_center()
                                        .gap(px(4.0))
                                        .text_size(px(SMALL_PX))
                                        .text_color(color)
                                        .children(glyph)
                                        .child(div().min_w_0().child(SharedString::from(words))),
                                )
                            }),
                    ),
            )
            .children(right);
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .py(px(ROW_PADDING_PX))
            .child(head)
            .children(
                t.launch
                    .as_ref()
                    .filter(|_| !t.resolved())
                    .map(|l| self.launch(l)),
            )
    }

    /// What an MCP row runs or contacts, so the user knows what they allow.
    fn launch(&self, [kind, target, previous, cwd, env]: &[String; 5]) -> Div {
        let first = if kind == "remote" {
            text("assistant.mcpSetup.launchRemote", &[("target", target)])
        } else {
            text("assistant.mcpSetup.launchCommand", &[("target", target)])
        };
        let extra = [
            ("assistant.mcpSetup.launchPrevious", "target", previous),
            ("assistant.mcpSetup.launchCwd", "dir", cwd),
            ("assistant.mcpSetup.launchEnv", "keys", env),
        ];
        let lines = extra
            .into_iter()
            .filter(|(_, _, value)| !value.is_empty())
            .map(|(key, arg, value)| text(key, &[(arg, value.as_str())]));
        div()
            .pl(px(LOGO_PX + 10.0))
            .font_family(FONT_MONO)
            .text_size(px(SMALL_PX))
            .line_height(px(16.0))
            .text_color(self.theme.text_tertiary())
            .children(
                std::iter::once(first)
                    .chain(lines)
                    .map(|l| div().min_w_0().child(SharedString::from(l))),
            )
    }

    fn badge(&self, label: &'static str, tier: bool, fill: Hsla, ink: Hsla) -> Div {
        div()
            .flex_none()
            .px(px(6.0))
            .rounded_full()
            .bg(fill)
            .text_size(px(if tier { SMALL_PX } else { 12.0 }))
            .line_height(px(16.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(ink)
            .child(label)
    }

    fn catalog_row(&self, t: &ConnectionTargetItem) -> Div {
        let theme = self.theme;
        let word = |key: String| get(&key).unwrap_or_default();
        let kind = word(format!("assistant.catalogInstall.kind.{}", t.kind));
        let tier = word(format!("assistant.catalogInstall.tier.{}", t.tier));
        let title = if t.display.trim().is_empty() {
            t.name.clone()
        } else {
            t.display.trim().to_owned()
        };
        let description = t.description.trim();
        let repeated = [title.as_str(), t.name.as_str(), kind, tier];
        let says_more = !description.is_empty()
            && !repeated.iter().any(|w| w.eq_ignore_ascii_case(description));
        let mut needs: Vec<String> = t.platforms.iter().map(|p| platform(p).to_owned()).collect();
        if !t.requires_hermes.is_empty() {
            let range = [("range", t.requires_hermes.as_str())];
            needs.push(text("assistant.catalogInstall.requiresHermes", &range));
        }
        let type_fill = theme.token_color("ui-surface-type-badge", colors::UI_SURFACE_TYPE_BADGE);
        let tier_fill = theme.token_color("ui-bg-quaternary", colors::UI_BG_QUATERNARY);
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(px(2.0))
            .line_height(chat_px(CATALOG_LINE_PX))
            .py(px(ROW_PADDING_PX))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(6.0))
                    .gap_y(px(4.0))
                    .child(
                        div()
                            .min_w_0()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(title.clone())),
                    )
                    .child(self.badge(kind, false, type_fill, theme.text_secondary()))
                    .when(!tier.is_empty(), |line| {
                        line.child(self.badge(tier, true, tier_fill, theme.text_muted()))
                    }),
            )
            .when(says_more, |row| {
                row.child(
                    div()
                        .min_w_0()
                        .text_color(theme.text_secondary())
                        .child(SharedString::from(description.to_owned())),
                )
            })
            .when(!needs.is_empty(), |row| {
                row.child(self.small(needs.join(" \u{b7} "), theme.text_tertiary()))
            })
            .child(self.catalog_outcome(t).mt(px(4.0)))
    }

    fn installed(&self, t: &ConnectionTargetItem) -> Div {
        let key = row_key(&self.card.op_id, &t.name);
        let open = self.ui.tools_open.contains(&key);
        let mut parts = vec![s::ASSISTANT_CATALOG_INSTALL_INSTALLED.to_owned()];
        if !t.tools.is_empty() {
            parts.extend(format_plural("assistant.mcpSetup.toolCount", t.tools.len()));
        }
        if !t.skill.is_empty() {
            parts.push(text(
                "assistant.catalogInstall.skill",
                &[("name", &t.skill)],
            ));
        }
        let mut notes: Vec<String> = Vec::new();
        for (server, reason) in &t.server_errors {
            let args = [("server", server.as_str()), ("reason", reason.as_str())];
            notes.push(text("assistant.catalogInstall.serverNotConnected", &args));
        }
        if t.enabled == Some(false) {
            notes.push(s::ASSISTANT_CATALOG_INSTALL_NOT_ENABLED.to_owned());
        }
        if !t.missing_env.is_empty() {
            let names = t.missing_env.join(", ");
            notes.push(text(
                "assistant.catalogInstall.missingEnv",
                &[("names", &names)],
            ));
        }
        if t.already_installed {
            notes.push(s::ASSISTANT_CATALOG_INSTALL_ALREADY_INSTALLED.to_owned());
        }
        let names = if open {
            s::ASSISTANT_CATALOG_INSTALL_HIDE_NAMES
        } else {
            s::ASSISTANT_CATALOG_INSTALL_SHOW_NAMES
        };
        let ok = self.success();
        let line = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(icon(Icon::Check, 14.0, ok))
            .child(self.small(parts.join(" \u{b7} "), ok))
            .when(!t.tools.is_empty(), |line| {
                line.child(
                    self.small(names, ok)
                        .id(self.id("tools", &t.name))
                        .cursor_pointer()
                        .hover(gpui::Styled::underline)
                        .on_click(self.on(ConnectionVerb::ToggleTools(t.name.clone()))),
                )
            });
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(line)
            .when(!notes.is_empty(), |c| {
                c.child(self.small(notes.join(" \u{b7} "), self.theme.text_tertiary()))
            })
            .when(open, |c| {
                let list = t
                    .tools
                    .iter()
                    .map(|n| div().child(SharedString::from(n.clone())));
                c.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x(px(12.0))
                        .gap_y(px(2.0))
                        .font_family(FONT_MONO)
                        .text_size(px(SMALL_PX))
                        .line_height(px(16.0))
                        .text_color(self.theme.text_secondary())
                        .children(list),
                )
            })
    }

    /// The third line: the verbs while the row waits on the user, else what happened to it.
    fn catalog_outcome(&self, t: &ConnectionTargetItem) -> Div {
        let faint = self.theme.text_tertiary();
        let verbs = div().flex().flex_wrap().items_center().gap(px(10.0));
        match t.state.as_str() {
            "connected" => return self.installed(t),
            "skipped" => return self.small(s::CONNECTORS_SKIPPED, faint),
            "failed" | "expired" => {
                let failed = s::ASSISTANT_CATALOG_INSTALL_FAILED;
                let words = if t.detail.trim().is_empty() {
                    failed.to_owned()
                } else {
                    format!("{failed} \u{b7} {}", t.detail.trim())
                };
                let again = self.card.verb(t);
                return verbs
                    .child(self.small(words, self.theme.text_danger()))
                    .children(
                        again.map(|v| self.quiet_button("again", &t.name, s::CONNECTORS_RETRY, v)),
                    );
            }
            _ if self.card.settled => {
                return self.small(s::ASSISTANT_CATALOG_INSTALL_NOT_INSTALLED, faint);
            }
            _ => {}
        }
        if t.state == "initiated" || t.sending {
            let phase = get(&format!("assistant.catalogInstall.phase.{}", t.phase));
            let words = s::ASSISTANT_CATALOG_INSTALL_INSTALLING;
            let primary = self.theme.token_color("dt-primary", colors::DT_PRIMARY);
            return div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(self.small(words, faint))
                .child(div().h(px(2.0)).rounded_full().bg(primary.opacity(0.6)))
                .children(phase.map(|p| self.small(p, self.theme.text_muted())));
        }
        let name = || t.name.clone();
        verbs
            .child(self.main_button(
                &t.name,
                s::ASSISTANT_CATALOG_INSTALL_INSTALL,
                self.card.verb(t),
                false,
            ))
            .child(self.quiet_button(
                "advanced",
                &t.name,
                s::ASSISTANT_CATALOG_INSTALL_ADVANCED,
                ConnectionVerb::Setup(name()),
            ))
            .when(self.card.targets.len() > 1, |line| {
                line.child(self.quiet_button(
                    "skip",
                    &t.name,
                    s::ASSISTANT_CATALOG_INSTALL_SKIP,
                    ConnectionVerb::Skip(name()),
                ))
            })
    }

    fn rest_button(&self, label: &'static str, verb: ConnectionVerb) -> Stateful<Div> {
        let hover = self.theme.control_hover();
        let ink = self.theme.text_primary();
        div()
            .id(self.id("rest", ""))
            .debug_selector(|| "connection-rest".to_owned())
            .flex()
            .flex_none()
            .items_center()
            .h(px(20.0))
            .px(px(8.0))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .bg(self.theme.control())
            .text_size(px(SMALL_PX))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(self.theme.text_secondary())
            .cursor_pointer()
            .hover(move |s| s.bg(hover).text_color(ink))
            .on_click(self.on(verb))
            .child(label)
    }

    /// A finished connect card: one line per app, no controls.
    fn summary(&self) -> Div {
        let theme = self.theme;
        let rows = self.card.targets.iter().map(|t| {
            let title = t.title();
            let ok = t.state == "connected";
            let ends = matches!(t.action.as_str(), "disable" | "remove") && t.kind == "mcp";
            let status = match (t.state.as_str(), t.action.as_str()) {
                ("connected", "disable") if ends => {
                    text("assistant.mcpSetup.disabled", &[("server", &title)])
                }
                ("connected", "remove") if ends => {
                    text("assistant.mcpSetup.removed", &[("server", &title)])
                }
                ("connected", _) => s::CONNECTORS_CONNECTED.to_owned(),
                ("skipped", _) => s::CONNECTORS_SKIPPED.to_owned(),
                _ => s::CONNECTORS_NOT_CONNECTED.to_owned(),
            };
            let detail = if !ok || ends || t.kind != "mcp" {
                None
            } else if t.discovery_error {
                Some(s::CONNECTORS_AUTHORIZED_TOOLS_UNAVAILABLE.to_owned())
            } else if t.tools.is_empty() {
                None
            } else {
                format_plural("assistant.mcpSetup.toolCount", t.tools.len())
            };
            let faint = theme.text_tertiary();
            let tone = if ok && !ends { self.success() } else { faint };
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_size(chat_px(font_size::CONVERSATION_TOOL_FONT_SIZE))
                .child(self.logo(&t.name, &title, 16.0))
                .child(div().truncate().child(SharedString::from(title)))
                .child(div().text_color(faint).child("\u{b7}"))
                .child(div().text_color(tone).child(SharedString::from(status)))
                .when_some(detail, |row, detail| {
                    row.child(div().text_color(faint).child("\u{b7}"))
                        .child(div().text_color(faint).child(SharedString::from(detail)))
                })
        });
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .children(rows)
            .children(self.named_accounts())
    }

    /// One line per account the agent named, with a way to rename it.
    fn named_accounts(&self) -> Option<Div> {
        let named = |t: &&ConnectionTargetItem| t.state == "connected" && !t.alias.is_empty();
        let named: Vec<_> = self.card.targets.iter().filter(named).collect();
        if named.is_empty() {
            return None;
        }
        let lines = named.into_iter().map(|t| {
            let app = app_title(&t.name);
            let line = text(
                "connectors.namedAccount",
                &[("app", &app), ("alias", &t.alias)],
            );
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x(px(6.0))
                .child(self.small(line, self.theme.text_secondary()))
                .when(!t.connection_id.is_empty(), |l| {
                    l.child(self.quiet_button(
                        "rename",
                        &t.name,
                        s::CONNECTORS_RENAME_ACCOUNT,
                        ConnectionVerb::Rename(t.name.clone()),
                    ))
                })
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .px(px(14.0))
                .children(lines),
        )
    }

    fn shell(&self) -> Div {
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .px(px(14.0))
            .rounded(px(radius::PORTAL_RADIUS_CONNECTOR_CARD))
            .bg(self.theme.card_inline())
            .text_size(chat_px(font_size::CONVERSATION_TEXT_FONT_SIZE))
            .line_height(chat_px(line_height_px::CONVERSATION_LINE_HEIGHT))
            .text_color(self.theme.text_primary())
            .debug_selector(|| "transcript-connection-request-card".to_owned())
    }

    fn heading(&self, title: &'static str) -> Div {
        div()
            .pt(px(14.0))
            .pb(px(6.0))
            .font_weight(FontWeight::SEMIBOLD)
            .child(title)
    }

    fn outer(&self) -> Div {
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .max_w(px(MAX_WIDTH_PX))
            .gap(px(4.0))
    }

    /// The apps the agent suggests. The full list, and connecting itself, live on the Connectors page.
    fn directory(&self, suggested: &[String]) -> Div {
        let tiles = suggested.iter().map(|slug| {
            let title = app_title(slug);
            let hover = self.theme.control_hover();
            div()
                .id(self.id("app", slug))
                .flex()
                .items_center()
                .gap(px(8.0))
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(radius::PORTAL_RADIUS_CARD))
                .bg(conversation_fill(self.theme))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .on_click(self.on(ConnectionVerb::Browse))
                .child(self.logo(slug, &title, LOGO_PX))
                .child(SharedString::from(title))
        });
        let card = self
            .shell()
            .pb(px(14.0))
            .gap(px(8.0))
            .child(self.heading(s::CONNECTORS_TITLE))
            .when(!suggested.is_empty(), |c| {
                c.child(self.small(
                    s::CONNECTORS_DIRECTORY_SUGGESTED,
                    self.theme.text_secondary(),
                ))
                .child(div().flex().flex_wrap().gap(px(8.0)).children(tiles))
            })
            .child(div().flex().child(self.quiet_button(
                "browse",
                "",
                s::CONNECTORS_DIRECTORY_ALL_APPS,
                ConnectionVerb::Browse,
            )));
        self.outer().child(card).child(
            div()
                .flex()
                .px(px(14.0))
                .child(self.rest_button(s::COMMON_CONTINUE, ConnectionVerb::Continue)),
        )
    }

    fn render(&self) -> Div {
        let card = self.card;
        if let Some(suggested) = card.display.as_ref().filter(|_| !card.settled) {
            return self.directory(suggested);
        }
        let catalog = card.is_catalog();
        if card.settled && !catalog {
            return self.outer().child(self.summary());
        }
        let rule = conversation_fill(self.theme);
        let rows = card.targets.iter().enumerate().map(|(i, t)| {
            let row = if t.is_catalog() {
                self.catalog_row(t)
            } else {
                self.connector_row(t)
            };
            row.when(i > 0, |r| r.border_t_1().border_color(rule))
        });
        let open = card.targets.iter().any(|t| !t.resolved()) && !card.settled;
        let some_done = card.targets.iter().any(ConnectionTargetItem::resolved);
        let rest = if some_done && !catalog {
            s::CONNECTORS_SKIP_REMAINING
        } else {
            s::CONNECTORS_SKIP
        };
        let profile = Some(card.target_profile.trim()).filter(|p| catalog && !p.is_empty());
        self.outer()
            .child(
                self.shell()
                    .when(!catalog, |c| {
                        c.gap(px(2.0)).child(self.heading(card.title()))
                    })
                    .children(rows),
            )
            .children(self.named_accounts())
            .when(card.send_failed, |c| {
                let words = s::ASSISTANT_CATALOG_INSTALL_SEND_FAILED;
                c.child(self.small(words, self.theme.text_danger()).px(px(14.0)))
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.0))
                    .px(px(14.0))
                    .mt(px(if catalog { 4.0 } else { 8.0 }))
                    .when(open, |line| {
                        line.child(self.rest_button(rest, ConnectionVerb::SkipRest))
                    })
                    .when_some(profile, |line, profile| {
                        let words = text(
                            "assistant.catalogInstall.targetProfile",
                            &[("profile", profile)],
                        );
                        line.child(self.small(words, self.theme.text_tertiary()))
                    }),
            )
    }
}

pub(crate) fn render(
    card: &ConnectionCard,
    ui: &ConnectionUi,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    View {
        card,
        ui,
        theme,
        handler,
    }
    .render()
}

#[cfg(test)]
#[path = "connection_card_tests.rs"]
mod tests;
