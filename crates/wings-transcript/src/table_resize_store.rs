//! Bounded percentage column-width store, Desktop-compatible JSON codec, and resize drag math.
//!
//! Parity target: Hermes Desktop `6ecdb1f` (`lib/markdown-table-widths.ts`,
//! `components/assistant-ui/markdown-table.tsx:47,110-121`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::WindowId;

use super::super::markdown_table::MAX_MEASURED_COLS;

/// Shared persistence key matching Desktop `markdown-table-widths.ts:17`.
pub const TABLE_WIDTHS_STORAGE_KEY: &str = "hermes.desktop.mdTableColumns.v1";
/// Minimum column width during drag (`markdown-table.tsx:47`).
pub const MIN_COLUMN_PX: f32 = 48.0;
pub(super) const MAX_AGE_MS: u64 = 7 * 24 * 60 * 60 * 1000;
pub(super) const MAX_ENTRIES: usize = 64;
const STORE_VERSION: u64 = 1;
const MAX_JSON_BYTES: usize = 64 * 1024;

/// Callback invoked whenever the persisted table-width store changes (`None` when emptied).
pub type TableWidthsSaver = Rc<dyn Fn(Option<String>)>;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct WidthEntry {
    pub(super) widths: Vec<f32>,
    pub(super) updated_ms: u64,
}

#[derive(Default)]
pub(super) struct TableWidthStore {
    pub(super) entries: HashMap<String, WidthEntry>,
}

thread_local! {
    static STORE: RefCell<TableWidthStore> = RefCell::new(TableWidthStore::default());
    static SAVER: RefCell<Option<TableWidthsSaver>> = const { RefCell::new(None) };
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn encode_base36(mut n: u32) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".to_owned();
    }
    let mut buf = [0u8; 7];
    let mut i = buf.len();
    while n > 0 {
        i -= 1;
        buf[i] = DIGITS[(n % 36) as usize];
        n /= 36;
    }
    String::from_utf8_lossy(&buf[i..]).into_owned()
}

/// Computes the stable header-derived table key matching Desktop `markdown-table-widths.ts:94-103`.
pub fn markdown_table_key(headers: &[&str]) -> String {
    let mut hash = 0u32;
    let feed = |h: &mut u32, s: &str| {
        for unit in s.encode_utf16() {
            *h = h.wrapping_mul(31).wrapping_add(u32::from(unit));
        }
    };
    let len_str = headers.len().to_string();
    feed(&mut hash, &len_str);
    feed(&mut hash, "\u{0001}");
    for (idx, cell) in headers.iter().enumerate() {
        if idx > 0 {
            feed(&mut hash, "\u{0001}");
        }
        feed(&mut hash, cell);
    }
    encode_base36(hash)
}

fn is_valid_widths(widths: &[f32]) -> bool {
    widths.len() > 1
        && widths.len() <= MAX_MEASURED_COLS
        && widths.iter().all(|w| w.is_finite() && *w > 0.0)
}

fn is_valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 16
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

impl TableWidthStore {
    pub(super) fn read(&self, key: &str, cols: usize, now: u64) -> Option<Vec<f32>> {
        let entry = self.entries.get(key)?;
        let cutoff = now.saturating_sub(MAX_AGE_MS);
        (entry.updated_ms > cutoff && entry.widths.len() == cols).then(|| entry.widths.clone())
    }

    pub(super) fn write(&mut self, key: String, widths: Vec<f32>, now: u64) -> bool {
        if !is_valid_key(&key) || !is_valid_widths(&widths) {
            return false;
        }
        self.entries.insert(
            key,
            WidthEntry {
                widths,
                updated_ms: now,
            },
        );
        self.prune(now);
        true
    }

    pub(super) fn clear(&mut self, key: &str) -> bool {
        self.entries.remove(key).is_some()
    }

    fn prune(&mut self, now: u64) {
        let cutoff = now.saturating_sub(MAX_AGE_MS);
        self.entries.retain(|_, e| e.updated_ms > cutoff);
        let excess = self.entries.len().saturating_sub(MAX_ENTRIES);
        if excess == 0 {
            return;
        }
        let mut keys: Vec<(String, u64)> = self
            .entries
            .iter()
            .map(|(k, v)| (k.clone(), v.updated_ms))
            .collect();
        keys.sort_by_key(|(_, t)| *t);
        for (k, _) in keys.into_iter().take(excess) {
            self.entries.remove(&k);
        }
    }

    pub(super) fn to_json(&self) -> Option<String> {
        if self.entries.is_empty() {
            return None;
        }
        let mut keys: Vec<&String> = self.entries.keys().collect();
        keys.sort();
        let mut out = String::from("{\"e\":{");
        for (i, key) in keys.iter().enumerate() {
            let entry = &self.entries[*key];
            if i > 0 {
                out.push(',');
            }
            out.push('"');
            out.push_str(key);
            out.push_str("\":{\"t\":");
            out.push_str(&entry.updated_ms.to_string());
            out.push_str(",\"w\":[");
            for (j, w) in entry.widths.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                let rounded = (*w as f64 * 10_000.0).round() / 10_000.0;
                out.push_str(&format!("{rounded}"));
            }
            out.push_str("]}");
        }
        out.push_str("},\"v\":1}");
        Some(out)
    }

    pub(super) fn load_json(&mut self, raw: &str, now: u64) -> bool {
        if raw.len() > MAX_JSON_BYTES {
            return false;
        }
        let Some(parsed) = parse_store_json(raw) else {
            return false;
        };
        let cutoff = now.saturating_sub(MAX_AGE_MS);
        self.entries = parsed
            .into_iter()
            .filter(|(k, e)| is_valid_key(k) && is_valid_widths(&e.widths) && e.updated_ms > cutoff)
            .collect();
        self.prune(now);
        true
    }
}

struct JsonCursor<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self
            .bytes
            .get(self.pos)
            .is_some_and(u8::is_ascii_whitespace)
        {
            self.pos += 1;
        }
    }

    fn eat(&mut self, ch: u8) -> bool {
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&ch) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn read_string(&mut self) -> Option<&'a str> {
        if !self.eat(b'"') {
            return None;
        }
        let start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if b == b'\\' || b < 0x20 {
                return None;
            }
            if b == b'"' {
                let s = &self.src[start..self.pos];
                self.pos += 1;
                return Some(s);
            }
            self.pos += 1;
        }
        None
    }

    fn read_number_token(&mut self) -> Option<&'a str> {
        self.skip_ws();
        let start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E') {
                self.pos += 1;
            } else {
                break;
            }
        }
        (self.pos > start).then(|| &self.src[start..self.pos])
    }

    fn read_f32_array(&mut self) -> Option<Vec<f32>> {
        if !self.eat(b'[') {
            return None;
        }
        let mut out = Vec::new();
        if self.eat(b']') {
            return Some(out);
        }
        loop {
            if out.len() > MAX_MEASURED_COLS {
                return None;
            }
            out.push(self.read_number_token()?.parse::<f32>().ok()?);
            if !self.eat(b',') {
                return self.eat(b']').then_some(out);
            }
        }
    }

    fn read_entry(&mut self) -> Option<WidthEntry> {
        if !self.eat(b'{') {
            return None;
        }
        let (mut widths, mut updated_ms) = (None, None);
        if !self.eat(b'}') {
            loop {
                let field = self.read_string()?;
                if !self.eat(b':') {
                    return None;
                }
                match field {
                    "w" => widths = Some(self.read_f32_array()?),
                    "t" => updated_ms = Some(self.read_number_token()?.parse::<u64>().ok()?),
                    _ => return None,
                }
                if !self.eat(b',') {
                    if !self.eat(b'}') {
                        return None;
                    }
                    break;
                }
            }
        }
        Some(WidthEntry {
            widths: widths?,
            updated_ms: updated_ms?,
        })
    }

    fn read_entries_map(&mut self) -> Option<HashMap<String, WidthEntry>> {
        if !self.eat(b'{') {
            return None;
        }
        let mut map = HashMap::new();
        if self.eat(b'}') {
            return Some(map);
        }
        loop {
            if map.len() > MAX_ENTRIES * 2 {
                return None;
            }
            let key = self.read_string()?.to_owned();
            if !self.eat(b':') {
                return None;
            }
            map.insert(key, self.read_entry()?);
            if !self.eat(b',') {
                return self.eat(b'}').then_some(map);
            }
        }
    }
}

fn parse_store_json(raw: &str) -> Option<HashMap<String, WidthEntry>> {
    let mut cur = JsonCursor::new(raw);
    if !cur.eat(b'{') {
        return None;
    }
    let (mut version, mut entries) = (None, None);
    if !cur.eat(b'}') {
        loop {
            let field = cur.read_string()?;
            if !cur.eat(b':') {
                return None;
            }
            match field {
                "v" => version = Some(cur.read_number_token()?.parse::<u64>().ok()?),
                "e" => entries = Some(cur.read_entries_map()?),
                _ => return None,
            }
            if !cur.eat(b',') {
                if !cur.eat(b'}') {
                    return None;
                }
                break;
            }
        }
    }
    cur.skip_ws();
    (cur.pos == cur.bytes.len() && version == Some(STORE_VERSION)).then_some(entries?)
}

fn notify_saver() {
    let saver = SAVER.with(|s| s.borrow().clone());
    if let Some(cb) = saver {
        let payload = STORE.with(|s| s.borrow().to_json());
        cb(payload);
    }
}

/// Hydrates stored table column widths from Desktop-format JSON (`hermes.desktop.mdTableColumns.v1`).
pub fn load_table_widths_json(raw: &str) -> bool {
    STORE.with(|s| s.borrow_mut().load_json(raw, now_ms()))
}

/// Serializes the active in-memory table column widths into Desktop-format JSON.
pub fn serialize_table_widths() -> Option<String> {
    STORE.with(|s| s.borrow().to_json())
}

/// Installs or removes a persistence callback notified when table column widths change.
pub fn set_table_widths_saver(saver: Option<TableWidthsSaver>) {
    SAVER.with(|s| *s.borrow_mut() = saver);
}

pub(super) fn read_stored_widths(key: &str, cols: usize) -> Option<Vec<f32>> {
    STORE.with(|s| s.borrow().read(key, cols, now_ms()))
}

pub(super) fn commit_widths(key: &str, widths: Vec<f32>) {
    if STORE.with(|s| s.borrow_mut().write(key.to_owned(), widths, now_ms())) {
        notify_saver();
    }
}

pub(super) fn clear_widths(key: &str) -> bool {
    let removed = STORE.with(|s| s.borrow_mut().clear(key));
    if removed {
        notify_saver();
    }
    removed
}

/// Converts measured pixel widths of header cells into initial `(percentages, total_px)`.
pub(super) fn seed_widths_from_measured(widths_px: &[f32], cols: usize) -> Option<(Vec<f32>, f32)> {
    if cols < 2 || widths_px.len() != cols || widths_px.iter().any(|w| !w.is_finite() || *w <= 0.0)
    {
        return None;
    }
    let total: f32 = widths_px.iter().sum();
    if !total.is_finite() || total <= 0.0 {
        return None;
    }
    Some((
        widths_px.iter().map(|w| (*w / total) * 100.0).collect(),
        total,
    ))
}

/// Trades percentage width strictly between adjacent columns `col` and `col + 1`, preserving
/// their sum and clamping each to `MIN_COLUMN_PX` (or `pair / 2` when narrower).
pub(super) fn drag_column_widths(
    start: &[f32],
    col: usize,
    delta_px: f32,
    table_width_px: f32,
) -> Option<Vec<f32>> {
    if start.len() < 2
        || col + 1 >= start.len()
        || !table_width_px.is_finite()
        || table_width_px <= 0.0
        || !delta_px.is_finite()
        || delta_px == 0.0
    {
        return None;
    }
    let pair = start[col] + start[col + 1];
    if !pair.is_finite() || pair <= 0.0 {
        return None;
    }
    let min_pct = ((MIN_COLUMN_PX / table_width_px) * 100.0).min(pair * 0.5);
    let delta_pct = (delta_px / table_width_px) * 100.0;
    let leading = (start[col] + delta_pct).clamp(min_pct, pair - min_pct);
    let mut next = start.to_vec();
    next[col] = leading;
    next[col + 1] = pair - leading;
    Some(next)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DragOwner {
    pub(super) window_id: WindowId,
    pub(super) table_id: String,
    pub(super) key: String,
    pub(super) cols: usize,
}

impl DragOwner {
    pub(super) fn new(window_id: WindowId, table_id: &str, key: &str, cols: usize) -> Self {
        Self {
            window_id,
            table_id: table_id.to_owned(),
            key: key.to_owned(),
            cols,
        }
    }
}

/// Frame-scoped lease tied to the owning table's painted mouse listeners; dropping the last
/// handle (unmount, shrink to 1 column, key/column change, or window close) cancels the drag.
pub(super) struct DragLease {
    drag_id: u64,
}

impl Drop for DragLease {
    fn drop(&mut self) {
        let _ = ACTIVE_DRAG.try_with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut()
                && guard.as_ref().is_some_and(|d| d.id == self.drag_id)
            {
                *guard = None;
            }
        });
    }
}

struct ActiveDrag {
    id: u64,
    owner: DragOwner,
    col: usize,
    start_x: f32,
    table_width: f32,
    start_pcts: Vec<f32>,
    current_pcts: Vec<f32>,
    moved: bool,
    paint_epoch: u64,
    lease: Weak<DragLease>,
}

pub(super) struct LiveDrag {
    pub(super) id: u64,
    pub(super) paint_epoch: u64,
    pub(super) owner: DragOwner,
    pub(super) pcts: Vec<f32>,
}

thread_local! {
    static ACTIVE_DRAG: RefCell<Option<ActiveDrag>> = const { RefCell::new(None) };
    pub(super) static HOVERED_SEAM: RefCell<Option<(WindowId, String, usize)>> =
        const { RefCell::new(None) };
    static NEXT_DRAG_ID: Cell<u64> = const { Cell::new(0) };
    static PAINT_EPOCH: Cell<u64> = const { Cell::new(0) };
}

fn next_seq(cell: &'static std::thread::LocalKey<Cell<u64>>) -> u64 {
    cell.with(|c| {
        let next = c.get().wrapping_add(1).max(1);
        c.set(next);
        next
    })
}

fn prune_dead_drag(slot: &mut Option<ActiveDrag>) {
    if slot.as_ref().is_some_and(|d| d.lease.strong_count() == 0) {
        *slot = None;
    }
}

pub(super) fn start_drag(
    owner: DragOwner,
    col: usize,
    start_x: f32,
    table_width: f32,
    start_pcts: Vec<f32>,
) -> Rc<DragLease> {
    let id = next_seq(&NEXT_DRAG_ID);
    let lease = Rc::new(DragLease { drag_id: id });
    let drag = ActiveDrag {
        id,
        owner,
        col,
        start_x,
        table_width,
        current_pcts: start_pcts.clone(),
        start_pcts,
        moved: false,
        paint_epoch: next_seq(&PAINT_EPOCH),
        lease: Rc::downgrade(&lease),
    };
    ACTIVE_DRAG.with(|c| *c.borrow_mut() = Some(drag));
    lease
}

pub(super) fn refresh_drag_for_paint(
    owner: &DragOwner,
    has_hitboxes: bool,
) -> (Option<usize>, Option<Rc<DragLease>>) {
    ACTIVE_DRAG.with(|cell| {
        let mut guard = cell.borrow_mut();
        prune_dead_drag(&mut guard);
        let Some(drag) = guard.as_mut() else {
            return (None, None);
        };
        if &drag.owner == owner {
            if !has_hitboxes {
                *guard = None;
                return (None, None);
            }
            drag.paint_epoch = next_seq(&PAINT_EPOCH);
            return (Some(drag.col), drag.lease.upgrade());
        }
        if drag.owner.window_id == owner.window_id && drag.owner.table_id == owner.table_id {
            *guard = None;
        }
        (None, None)
    })
}

pub(super) fn cancel_drag_for_table(window_id: WindowId, table_id: &str) -> bool {
    ACTIVE_DRAG.with(|cell| {
        let mut guard = cell.borrow_mut();
        let hit = guard
            .as_ref()
            .is_some_and(|d| d.owner.window_id == window_id && d.owner.table_id == table_id);
        if hit {
            *guard = None;
        }
        hit
    })
}

pub(super) fn cancel_drag_in_window(window_id: WindowId) -> bool {
    ACTIVE_DRAG.with(|cell| {
        let mut guard = cell.borrow_mut();
        let hit = guard
            .as_ref()
            .is_some_and(|d| d.owner.window_id == window_id);
        if hit {
            *guard = None;
        }
        hit
    })
}

pub(super) fn cancel_any_drag() -> bool {
    ACTIVE_DRAG.with(|cell| cell.borrow_mut().take().is_some())
}

pub(super) fn is_active_drag_owner(owner: &DragOwner) -> bool {
    ACTIVE_DRAG.with(|cell| {
        let mut guard = cell.borrow_mut();
        prune_dead_drag(&mut guard);
        guard.as_ref().is_some_and(|d| &d.owner == owner)
    })
}

pub(super) fn is_active_drag_epoch(owner: &DragOwner, id: u64, min_epoch: u64) -> bool {
    ACTIVE_DRAG.with(|cell| {
        let mut guard = cell.borrow_mut();
        prune_dead_drag(&mut guard);
        guard
            .as_ref()
            .is_some_and(|d| &d.owner == owner && d.id == id && d.paint_epoch >= min_epoch)
    })
}

pub(super) fn has_active_drag_in_window(window_id: WindowId) -> bool {
    ACTIVE_DRAG.with(|cell| {
        let mut guard = cell.borrow_mut();
        prune_dead_drag(&mut guard);
        guard
            .as_ref()
            .is_some_and(|d| d.owner.window_id == window_id)
    })
}

pub(super) fn has_active_drag_for_id(table_id: &str) -> bool {
    ACTIVE_DRAG.with(|cell| {
        let mut guard = cell.borrow_mut();
        prune_dead_drag(&mut guard);
        guard.as_ref().is_some_and(|d| d.owner.table_id == table_id)
    })
}

pub(super) fn live_drag_for(table_id: &str, key: &str, cols: usize) -> Option<LiveDrag> {
    ACTIVE_DRAG.with(|cell| {
        let mut guard = cell.borrow_mut();
        prune_dead_drag(&mut guard);
        let drag = guard.as_ref()?;
        (drag.owner.table_id == table_id
            && drag.owner.key == key
            && drag.owner.cols == cols
            && drag.current_pcts.len() == cols)
            .then(|| LiveDrag {
                id: drag.id,
                paint_epoch: drag.paint_epoch,
                owner: drag.owner.clone(),
                pcts: drag.current_pcts.clone(),
            })
    })
}

pub(super) fn update_drag(owner: &DragOwner, pointer_x: f32) -> bool {
    ACTIVE_DRAG.with(|cell| {
        let mut guard = cell.borrow_mut();
        prune_dead_drag(&mut guard);
        let Some(drag) = guard.as_mut().filter(|d| &d.owner == owner) else {
            return false;
        };
        let dx = pointer_x - drag.start_x;
        if !dx.is_finite() {
            return false;
        }
        if dx == 0.0 {
            if !drag.moved && drag.current_pcts == drag.start_pcts {
                return false;
            }
            drag.current_pcts.clone_from(&drag.start_pcts);
            drag.moved = false;
            return true;
        }
        let Some(next) = drag_column_widths(&drag.start_pcts, drag.col, dx, drag.table_width)
        else {
            return false;
        };
        if next == drag.current_pcts {
            return false;
        }
        drag.moved = next != drag.start_pcts;
        drag.current_pcts = next;
        true
    })
}

pub(super) fn finish_active_drag(owner: &DragOwner) -> bool {
    let finished = ACTIVE_DRAG.with(|cell| {
        let mut guard = cell.borrow_mut();
        prune_dead_drag(&mut guard);
        if guard.as_ref().is_some_and(|d| &d.owner == owner) {
            guard.take()
        } else {
            None
        }
    });
    let Some(drag) = finished else {
        return false;
    };
    if drag.moved {
        commit_widths(&drag.owner.key, drag.current_pcts);
    }
    true
}

#[cfg(test)]
pub(super) fn active_drag_paint_epoch() -> Option<u64> {
    ACTIVE_DRAG.with(|c| c.borrow().as_ref().map(|d| d.paint_epoch))
}
