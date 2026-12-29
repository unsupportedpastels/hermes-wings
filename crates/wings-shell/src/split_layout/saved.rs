//! The text a layout is saved as, and reading it back. Saved text is not trusted: anything
//! that does not describe a whole layout gives none, and the app starts with one pane.
//!
//! ```text
//! wings-splits 1
//! main =chat-a          the main chat, or - for a new one
//! row 2 0.5 0.5         a split: number of children and their weights; children follow
//! tabs 0 *              a pane: index of the front tab, then the tabs; * is the main tab
//! tabs 1 =chat-b =chat-c
//! chat =chat-b * right  where each chat was docked, in order
//! chat =chat-c =chat-b end
//! share =chat-d 0.3 *   the size a closed chat had, and its neighbor or -
//! end
//! ```

use std::collections::HashSet;
use std::fmt::Write as _;
use std::str::{FromStr, Lines, SplitAsciiWhitespace};

use super::tree::{Axis, Edge, Ids, Node, Place, Tab};
use super::{MAX_SHARES, OpenChat, Share, SplitLayout};

const HEADER: &str = "wings-splits 1";
const MAX_BYTES: usize = 1 << 20;
const MAX_TABS: usize = 4096;
const MAX_DEPTH: usize = 64;
/// Weights outside this range are damage: sums and ratios of them would lose the sizes.
const WEIGHTS: std::ops::RangeInclusive<f64> = 1e-12..=1e12;

const EDGES: [(&str, Edge); 4] = [
    ("left", Edge::Left),
    ("right", Edge::Right),
    ("top", Edge::Top),
    ("bottom", Edge::Bottom),
];

fn id_text(id: &str) -> String {
    let mut out = String::from("=");
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02x}");
        }
    }
    out
}

fn tab_text(tab: &Tab) -> String {
    match tab {
        Tab::Main => "*".to_owned(),
        Tab::Chat(id) => id_text(id),
    }
}

fn place_text(place: &Place) -> String {
    match place {
        Place::Strip { before: None } => "end".to_owned(),
        Place::Strip { before: Some(tab) } => format!("before {}", tab_text(tab)),
        Place::Edge(edge) => {
            let name = EDGES.iter().find(|(_, e)| e == edge);
            name.map_or("right", |(name, _)| name).to_owned()
        }
    }
}

fn write_node(node: &Node, out: &mut String) {
    match node {
        Node::Pane(pane) => {
            let front = pane.tabs.iter().position(|t| *t == pane.active);
            let _ = write!(out, "tabs {}", front.unwrap_or(0));
            for tab in &pane.tabs {
                let _ = write!(out, " {}", tab_text(tab));
            }
            out.push('\n');
        }
        Node::Split(split) => {
            let name = match split.axis {
                Axis::Row => "row",
                Axis::Column => "column",
            };
            let _ = write!(out, "{name} {}", split.children.len());
            for weight in &split.weights {
                let _ = write!(out, " {weight}");
            }
            out.push('\n');
            for child in &split.children {
                write_node(child, out);
            }
        }
    }
}

/// The words of one line.
struct Words<'a>(SplitAsciiWhitespace<'a>);

impl<'a> Words<'a> {
    fn next(&mut self) -> Option<&'a str> {
        self.0.next()
    }

    fn number<T: FromStr>(&mut self) -> Option<T> {
        self.next()?.parse().ok()
    }

    fn id(&mut self) -> Option<String> {
        read_id(self.next()?)
    }

    fn tab(&mut self) -> Option<Tab> {
        read_tab(self.next()?)
    }

    fn place(&mut self) -> Option<Place> {
        match self.next()? {
            "end" => Some(Place::END),
            "before" => Some(Place::Strip {
                before: Some(self.tab()?),
            }),
            word => {
                let edge = EDGES.iter().find(|(name, _)| *name == word)?;
                Some(Place::Edge(edge.1))
            }
        }
    }

    fn done(mut self) -> Option<()> {
        self.next().is_none().then_some(())
    }
}

fn read_id(word: &str) -> Option<String> {
    let mut bytes = word.strip_prefix('=')?.bytes();
    let mut out = Vec::new();
    while let Some(byte) = bytes.next() {
        out.push(if byte == b'%' {
            let digits = [bytes.next()?, bytes.next()?];
            u8::from_str_radix(std::str::from_utf8(&digits).ok()?, 16).ok()?
        } else {
            byte
        });
    }
    String::from_utf8(out).ok().filter(|id| !id.is_empty())
}

fn read_tab(word: &str) -> Option<Tab> {
    match word {
        "*" => Some(Tab::Main),
        _ => read_id(word).map(Tab::Chat),
    }
}

struct Reader<'a> {
    lines: Lines<'a>,
    ids: Ids,
    seen: HashSet<Tab>,
}

impl<'a> Reader<'a> {
    fn line(&mut self) -> Option<(&'a str, Words<'a>)> {
        let mut words = Words(self.lines.next()?.split_ascii_whitespace());
        Some((words.next()?, words))
    }

    fn node(&mut self, depth: usize) -> Option<Node> {
        if depth > MAX_DEPTH {
            return None;
        }
        let (kind, mut words) = self.line()?;
        let axis = match kind {
            "row" => Axis::Row,
            "column" => Axis::Column,
            "tabs" => return self.pane(words),
            _ => return None,
        };
        let count: usize = words.number().filter(|n| (1..=MAX_TABS).contains(n))?;
        let mut weights = Vec::new();
        for _ in 0..count {
            weights.push(words.number().filter(|w| WEIGHTS.contains(w))?);
        }
        words.done()?;
        let mut children = Vec::new();
        for _ in 0..count {
            children.push(self.node(depth + 1)?);
        }
        Some(Node::Split(self.ids.split(axis, children, weights)))
    }

    fn pane(&mut self, mut words: Words<'a>) -> Option<Node> {
        let front: usize = words.number()?;
        let mut tabs = Vec::new();
        while let Some(word) = words.next() {
            let tab = read_tab(word)?;
            if !self.seen.insert(tab.clone()) || self.seen.len() > MAX_TABS {
                return None;
            }
            tabs.push(tab);
        }
        let active = tabs.get(front)?.clone();
        Some(Node::Pane(self.ids.pane(tabs, active)))
    }
}

impl SplitLayout {
    /// Rebinds the open tabs to a new identity namespace (saved names or live
    /// views). Closed-tab hints belong to the old owner. Never merge two tabs
    /// when the new owner cannot distinguish them.
    pub fn map_open(mut self, mut map: impl FnMut(&str) -> Option<String>) -> Option<Self> {
        let mut ids = std::collections::HashMap::new();
        let mut used = HashSet::new();
        let mut gone = Vec::new();
        for id in self
            .main_chat()
            .into_iter()
            .chain(self.open.iter().map(|o| o.id.as_str()))
        {
            if let Some(next) = map(id) {
                if next.is_empty() || !used.insert(next.clone()) {
                    return None;
                }
                ids.insert(id.to_owned(), next);
            } else {
                gone.push(id.to_owned());
            }
        }
        for id in gone {
            self.forget(&id);
        }
        if self.main_chat.is_none() {
            self.close(&Tab::Main);
        }
        let main = self.main_chat.take()?;
        self.main_chat = Some(ids.get(&main)?.clone());
        let remap = |tab: &mut Tab| {
            if let Tab::Chat(id) = tab {
                if *id == main {
                    *tab = Tab::Main;
                } else {
                    *id = ids.get(id)?.clone();
                }
            }
            Some(())
        };
        fn visit(node: &mut Node, remap: &impl Fn(&mut Tab) -> Option<()>) -> Option<()> {
            match node {
                Node::Pane(pane) => {
                    remap(&mut pane.active)?;
                    pane.tabs.iter_mut().try_for_each(remap)
                }
                Node::Split(split) => split.children.iter_mut().try_for_each(|n| visit(n, remap)),
            }
        }
        visit(&mut self.root, &remap)?;
        for open in &mut self.open {
            open.id = ids.get(&open.id)?.clone();
            if remap(&mut open.anchor).is_none() {
                open.anchor = Tab::Main;
            }
            if let Place::Strip { before: Some(tab) } = &mut open.place
                && remap(tab).is_none()
            {
                open.place = Place::END;
            }
        }
        self.closed.clear();
        self.shares.clear();
        self.openers.clear();
        self.pending.clear();
        self.remember_focus();
        self.rebind();
        Some(self)
    }

    /// The layout as text, to save per gateway and profile. It holds the panes, their tabs and
    /// sizes, and the main chat. Focus and tabs that can be reopened are not saved.
    pub fn save(&self) -> String {
        let main = self.main_chat().map_or("-".to_owned(), id_text);
        let mut out = format!("{HEADER}\nmain {main}\n");
        write_node(&self.root, &mut out);
        for open in &self.open {
            let (id, anchor) = (id_text(&open.id), tab_text(&open.anchor));
            let _ = writeln!(out, "chat {id} {anchor} {}", place_text(&open.place));
        }
        for (chat, share) in &self.shares {
            let partner = share.partner.as_ref().map_or("-".to_owned(), tab_text);
            let _ = writeln!(out, "share {} {} {partner}", id_text(chat), share.part);
        }
        out.push_str("end\n");
        out
    }

    /// Reads saved text. Chats for which `exists` is `false` are left out, and their panes
    /// close. `None` for text that is damaged or was written in another format.
    pub fn restore(text: &str, mut exists: impl FnMut(&str) -> bool) -> Option<Self> {
        if text.len() > MAX_BYTES {
            return None;
        }
        let mut lines = text.lines();
        if lines.next()? != HEADER {
            return None;
        }
        let mut reader = Reader {
            lines,
            ids: Ids::default(),
            seen: HashSet::new(),
        };
        let ("main", mut words) = reader.line()? else {
            return None;
        };
        let main = match words.next()? {
            "-" => None,
            word => Some(read_id(word)?),
        };
        words.done()?;
        let root = reader.node(0)?.normalize()?;
        let focused = root.pane_of(&Tab::Main)?.id;
        let ids = std::mem::take(&mut reader.ids);
        let mut layout = Self::from_parts(focused, root, ids, main);
        loop {
            let (kind, mut words) = reader.line()?;
            match kind {
                "chat" => {
                    let (id, anchor) = (words.id()?, words.tab()?);
                    let place = words.place()?;
                    let open = OpenChat { id, anchor, place };
                    if !reader.seen.contains(&Tab::chat(open.id.as_str()))
                        || layout.at(&open.id).is_some()
                    {
                        return None;
                    }
                    layout.open.push(open);
                }
                "share" => {
                    let id = words.id()?;
                    let part = words.number().filter(|part| *part > 0.0 && *part < 1.0)?;
                    let partner = match words.next()? {
                        "-" => None,
                        word => Some(read_tab(word)?),
                    };
                    if layout.shares.len() >= MAX_SHARES {
                        return None;
                    }
                    layout.shares.push((id, Share { part, partner }));
                }
                "end" => break,
                _ => return None,
            }
            words.done()?;
        }
        // Every chat in the tree needs its own line, and the main chat has no second tab.
        if layout.open.len() + 1 != reader.seen.len() {
            return None;
        }
        let chats: Vec<String> = layout.open.iter().map(|open| open.id.clone()).collect();
        if layout.main_chat().is_some_and(|chat| !exists(chat)) {
            layout.main_chat = None;
        }
        for chat in chats {
            if layout.main_chat() == Some(chat.as_str()) {
                layout.main_chat = None;
                layout.forget(&chat);
                layout.main_chat = Some(chat);
            } else if !exists(&chat) {
                layout.forget(&chat);
            }
        }
        layout.focus(layout.main_pane().id);
        Some(layout)
    }
}
