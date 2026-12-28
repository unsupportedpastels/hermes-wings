//! Bounded, collision-free, thread-local caches for parsed markdown blocks and
//! theme-independent syntax-highlight token spans.
//!
//! Follows the per-thread `RefCell` + `HashMap` + `VecDeque` FIFO convention used for
//! inline avatar decoding, adding an estimated retained-byte cap and single-entry oversize
//! bypass so one giant message or code block cannot evict the working set.

use std::borrow::Borrow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::mem::size_of;
use std::sync::Arc;

use crate::markdown::{Block, Inline, ListItem, parse_reply};
use crate::syntax::{Lang, TokenSpan};

/// Maximum cached parsed-markdown entries retained per thread.
pub(crate) const MAX_MARKDOWN_ENTRIES: usize = 256;
/// Maximum estimated retained bytes in the per-thread markdown parse cache (`4 MiB`).
pub(crate) const MAX_MARKDOWN_BYTES: usize = 4 * 1024 * 1024;
/// Maximum single markdown source length eligible for caching (`256 KiB`).
pub(crate) const MAX_MARKDOWN_ENTRY_BYTES: usize = 256 * 1024;
/// Maximum estimated retained bytes for one markdown cache entry (`1 MiB`).
pub(crate) const MAX_MARKDOWN_RETAINED_BYTES: usize = MAX_MARKDOWN_BYTES / 4;

/// Maximum cached syntax-token entries retained per thread.
pub(crate) const MAX_SYNTAX_ENTRIES: usize = 256;
/// Maximum estimated retained bytes in the per-thread syntax token cache (`2 MiB`).
pub(crate) const MAX_SYNTAX_BYTES: usize = 2 * 1024 * 1024;
/// Maximum single fenced code block source length eligible for caching (`256 KiB`).
pub(crate) const MAX_SYNTAX_ENTRY_BYTES: usize = 256 * 1024;
/// Maximum estimated retained bytes for one syntax cache entry (`512 KiB`).
pub(crate) const MAX_SYNTAX_RETAINED_BYTES: usize = MAX_SYNTAX_BYTES / 4;

/// Code beyond these is drawn without colors, like in Hermes Desktop.
const MAX_COLORED_CHARS: usize = 150_000;
const MAX_COLORED_LINES: usize = 3_000;
/// Messages too large for the cache that are kept beside it.
const MAX_HUGE: usize = 2;

/// Text and blocks of the messages that are too large for the cache, the last one first.
type HugeMessages = VecDeque<(Arc<str>, Arc<[Block]>)>;

/// Whether `code` is too much to color.
pub(crate) fn is_huge_code(code: &str) -> bool {
    code.len() > MAX_COLORED_CHARS && code.chars().count() > MAX_COLORED_CHARS
        || code.lines().nth(MAX_COLORED_LINES).is_some()
}

struct CacheEntry<V> {
    value: V,
    bytes: usize,
}

struct BoundedCache<K, V> {
    entries: HashMap<K, CacheEntry<V>>,
    order: VecDeque<K>,
    total_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    max_retained_bytes: usize,
}

impl<K: Eq + Hash + Clone, V: Clone> BoundedCache<K, V> {
    fn new(max_entries: usize, max_bytes: usize, max_retained_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            max_entries,
            max_bytes,
            max_retained_bytes,
        }
    }

    fn get<Q>(&self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.entries.get(key).map(|entry| entry.value.clone())
    }

    fn insert(&mut self, key: K, value: V, bytes: usize) {
        if self.max_entries == 0
            || bytes > self.max_retained_bytes
            || bytes > self.max_bytes
            || self.entries.contains_key(&key)
        {
            return;
        }
        while self.entries.len() >= self.max_entries
            || self.total_bytes.saturating_add(bytes) > self.max_bytes
        {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
        self.entries
            .insert(key.clone(), CacheEntry { value, bytes });
        self.order.push_back(key);
        self.total_bytes = self.total_bytes.saturating_add(bytes);
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
    }

    #[cfg(test)]
    fn contains<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.entries.contains_key(key)
    }
}

trait SyntaxKeyRef {
    fn parts(&self) -> (Lang, &str);
}

impl PartialEq for dyn SyntaxKeyRef + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn SyntaxKeyRef + '_ {}

impl Hash for dyn SyntaxKeyRef + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

#[derive(Clone)]
struct SyntaxKey(Lang, Arc<str>);

impl SyntaxKeyRef for SyntaxKey {
    fn parts(&self) -> (Lang, &str) {
        (self.0, &self.1)
    }
}

impl PartialEq for SyntaxKey {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for SyntaxKey {}

impl Hash for SyntaxKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl<'a> Borrow<dyn SyntaxKeyRef + 'a> for SyntaxKey {
    fn borrow(&self) -> &(dyn SyntaxKeyRef + 'a) {
        self
    }
}

struct SyntaxKeyLookup<'a>(Lang, &'a str);

impl SyntaxKeyRef for SyntaxKeyLookup<'_> {
    fn parts(&self) -> (Lang, &str) {
        (self.0, self.1)
    }
}

thread_local! {
    static EMPTY_BLOCKS: Arc<[Block]> = Arc::from([]);
    static EMPTY_TOKENS: Arc<[TokenSpan]> = Arc::from([]);
    static HUGE: RefCell<HugeMessages> = const { RefCell::new(VecDeque::new()) };
    static SYNTAX_CACHE_ENABLED: Cell<bool> = const { Cell::new(true) };
    /// The block being drawn will not change, although its reply is being written.
    static BLOCK_DONE: Cell<bool> = const { Cell::new(false) };
    static MARKDOWN_CACHE: RefCell<BoundedCache<Arc<str>, Arc<[Block]>>> =
        RefCell::new(BoundedCache::new(
            MAX_MARKDOWN_ENTRIES,
            MAX_MARKDOWN_BYTES,
            MAX_MARKDOWN_RETAINED_BYTES,
        ));
    static SYNTAX_CACHE: RefCell<BoundedCache<SyntaxKey, Arc<[TokenSpan]>>> =
        RefCell::new(BoundedCache::new(
            MAX_SYNTAX_ENTRIES,
            MAX_SYNTAX_BYTES,
            MAX_SYNTAX_RETAINED_BYTES,
        ));
}

struct SyntaxCacheGuard(bool);

impl Drop for SyntaxCacheGuard {
    fn drop(&mut self) {
        SYNTAX_CACHE_ENABLED.with(|flag| flag.set(self.0));
    }
}

/// Returns `true` when the per-thread syntax-token cache is active (i.e. not streaming).
pub(crate) fn is_syntax_cache_enabled() -> bool {
    SYNTAX_CACHE_ENABLED.with(Cell::get)
}

/// Runs `f` with the per-thread syntax-token cache enabled or bypassed, restoring the
/// prior state on return or unwind so streaming token deltas never evict settled entries.
pub(crate) fn with_syntax_cache<R>(enabled: bool, f: impl FnOnce() -> R) -> R {
    let prev = SYNTAX_CACHE_ENABLED.with(|flag| flag.replace(enabled));
    let _guard = SyntaxCacheGuard(prev);
    f()
}

/// Draws a block of a reply being written. A `done` one is followed by another, so its colors
/// are kept.
pub(crate) fn with_final_blocks<R>(done: bool, draw: impl FnOnce() -> R) -> R {
    let outer = BLOCK_DONE.get();
    let _guard = DoneGuard(outer);
    BLOCK_DONE.set(done || outer);
    draw()
}

struct DoneGuard(bool);

impl Drop for DoneGuard {
    fn drop(&mut self) {
        BLOCK_DONE.set(self.0);
    }
}

/// Returns a shared empty token-span slice without inserting into the cache.
pub(crate) fn empty_tokens() -> Arc<[TokenSpan]> {
    EMPTY_TOKENS.with(Arc::clone)
}

/// Parses `input` using the per-thread cache when settled (`!streaming`), bypassing the
/// cache while streaming so incremental deltas never thrash settled entries.
pub(crate) fn parse_markdown_for_message(input: &str, streaming: bool) -> Arc<[Block]> {
    if streaming {
        return Arc::from(parse_reply(input));
    }
    parse_markdown_cached(input)
}

/// Parses `input` with a bounded per-thread cache keyed by exact string equality.
///
/// Empty inputs share a static empty slice without consuming a slot, and entries exceeding
/// [`MAX_MARKDOWN_ENTRY_BYTES`] or [`MAX_MARKDOWN_RETAINED_BYTES`] are kept beside the cache, the
/// last [`MAX_HUGE`] of them.
pub(crate) fn parse_markdown_cached(input: &str) -> Arc<[Block]> {
    if input.is_empty() {
        return EMPTY_BLOCKS.with(Arc::clone);
    }
    let small = input.len() <= MAX_MARKDOWN_ENTRY_BYTES;
    if small && let Some(hit) = MARKDOWN_CACHE.with(|cache| cache.borrow().get(input)) {
        return hit;
    }
    let huge = |huge: &HugeMessages| {
        let known = huge.iter().find(|(text, _)| **text == *input);
        known.map(|(_, blocks)| Arc::clone(blocks))
    };
    if let Some(hit) = HUGE.with_borrow(huge) {
        return hit;
    }
    let blocks: Arc<[Block]> = Arc::from(parse_reply(input));
    let retained = input.len().saturating_add(estimate_blocks_bytes(&blocks));
    let key: Arc<str> = Arc::from(input);
    if !small || retained > MAX_MARKDOWN_RETAINED_BYTES {
        HUGE.with_borrow_mut(|huge| {
            huge.truncate(MAX_HUGE - 1);
            huge.push_front((key, Arc::clone(&blocks)));
        });
    } else {
        MARKDOWN_CACHE.with(|cache| {
            cache
                .borrow_mut()
                .insert(key, Arc::clone(&blocks), retained);
        });
    }
    blocks
}

/// Looks up or computes cached theme-independent token spans for `(lang, code)`.
///
/// Bypasses the cache while disabled via [`with_syntax_cache`] or when `code` exceeds
/// [`MAX_SYNTAX_ENTRY_BYTES`] / [`MAX_SYNTAX_RETAINED_BYTES`].
pub(crate) fn get_or_insert_syntax_tokens(
    lang: Lang,
    code: &str,
    scan: impl FnOnce() -> Vec<TokenSpan>,
) -> Arc<[TokenSpan]> {
    if code.is_empty() {
        return empty_tokens();
    }
    let keep = SYNTAX_CACHE_ENABLED.get() || BLOCK_DONE.get();
    if !keep || code.len() > MAX_SYNTAX_ENTRY_BYTES {
        return Arc::from(scan());
    }
    let lookup = SyntaxKeyLookup(lang, code);
    if let Some(hit) = SYNTAX_CACHE.with(|cache| cache.borrow().get(&lookup as &dyn SyntaxKeyRef)) {
        return hit;
    }
    let tokens: Arc<[TokenSpan]> = Arc::from(scan());
    let retained = code
        .len()
        .saturating_add(tokens.len().saturating_mul(size_of::<TokenSpan>()));
    if retained <= MAX_SYNTAX_RETAINED_BYTES {
        let key = SyntaxKey(lang, Arc::from(code));
        SYNTAX_CACHE.with(|cache| {
            cache
                .borrow_mut()
                .insert(key, Arc::clone(&tokens), retained);
        });
    }
    tokens
}

fn estimate_inlines_bytes(inlines: &[Inline]) -> usize {
    let mut total = std::mem::size_of_val(inlines);
    for inline in inlines {
        let extra = match inline {
            Inline::Text(s)
            | Inline::Code(s)
            | Inline::Math(s)
            | Inline::FootnoteRef(s)
            | Inline::Mention { text: s, .. } => s.len(),
            Inline::Bold(inner) | Inline::Italic(inner) | Inline::Strikethrough(inner) => {
                estimate_inlines_bytes(inner)
            }
            Inline::Link { label, url } | Inline::Image { alt: label, url } => {
                label.len().saturating_add(url.len())
            }
            Inline::GitHubPr {
                owner, repo, url, ..
            } => owner
                .len()
                .saturating_add(repo.len())
                .saturating_add(url.len()),
            Inline::LinearIssue {
                workspace,
                identifier,
                url,
            } => workspace
                .len()
                .saturating_add(identifier.len())
                .saturating_add(url.len()),
        };
        total = total.saturating_add(extra);
    }
    total
}

fn estimate_inline_rows_bytes(rows: &[Vec<Inline>]) -> usize {
    let mut total = std::mem::size_of_val(rows);
    for row in rows {
        total = total.saturating_add(estimate_inlines_bytes(row));
    }
    total
}

fn estimate_list_items_bytes(items: &[ListItem]) -> usize {
    let mut total = std::mem::size_of_val(items);
    for item in items {
        total = total
            .saturating_add(estimate_inlines_bytes(&item.inlines))
            .saturating_add(estimate_blocks_bytes(&item.children));
    }
    total
}

fn estimate_blocks_bytes(blocks: &[Block]) -> usize {
    let mut total = std::mem::size_of_val(blocks);
    for block in blocks {
        let extra = match block {
            Block::Heading { inlines, .. } | Block::Paragraph(inlines) => {
                estimate_inlines_bytes(inlines)
            }
            Block::BulletList(items) | Block::OrderedList { items, .. } => {
                estimate_list_items_bytes(items)
            }
            Block::Blockquote(inner) | Block::Callout { blocks: inner, .. } => {
                estimate_blocks_bytes(inner)
            }
            Block::CodeBlock { lang, code } => lang
                .as_ref()
                .map_or(0, String::len)
                .saturating_add(code.len()),
            Block::MathBlock(expr) => expr.len(),
            Block::Table { headers, rows } => {
                let mut table = estimate_inline_rows_bytes(headers)
                    .saturating_add(std::mem::size_of_val(rows.as_slice()));
                for row in rows {
                    table = table.saturating_add(estimate_inline_rows_bytes(row));
                }
                table
            }
            Block::Footnote { id, inlines } => {
                id.len().saturating_add(estimate_inlines_bytes(inlines))
            }
            Block::Rule => 0,
        };
        total = total.saturating_add(extra);
    }
    total
}

#[cfg(test)]
pub(crate) fn clear_caches() {
    SYNTAX_CACHE_ENABLED.with(|flag| flag.set(true));
    MARKDOWN_CACHE.with(|cache| cache.borrow_mut().clear());
    HUGE.with_borrow_mut(VecDeque::clear);
    SYNTAX_CACHE.with(|cache| cache.borrow_mut().clear());
}

#[cfg(test)]
pub(crate) fn markdown_cache_stats() -> (usize, usize) {
    MARKDOWN_CACHE.with(|cache| {
        let c = cache.borrow();
        (c.entries.len(), c.total_bytes)
    })
}

#[cfg(test)]
pub(crate) fn markdown_cache_contains(input: &str) -> bool {
    MARKDOWN_CACHE.with(|cache| cache.borrow().contains(input))
}

#[cfg(test)]
pub(crate) fn syntax_cache_stats() -> (usize, usize) {
    SYNTAX_CACHE.with(|cache| {
        let c = cache.borrow();
        (c.entries.len(), c.total_bytes)
    })
}

#[cfg(test)]
pub(crate) fn syntax_cache_contains(lang: Lang, code: &str) -> bool {
    let lookup = SyntaxKeyLookup(lang, code);
    SYNTAX_CACHE.with(|cache| cache.borrow().contains(&lookup as &dyn SyntaxKeyRef))
}

/// Sorted Rust keyword table for `binary_search` lookup.
pub(crate) const RUST_KW: &[&str] = &[
    "Self", "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
    "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
    "mut", "pub", "ref", "return", "self", "static", "struct", "super", "trait", "true", "type",
    "use", "where", "while",
];
/// Sorted Rust primitive type table for `binary_search` lookup.
pub(crate) const RUST_TY: &[&str] = &[
    "bool", "char", "f128", "f16", "f32", "f64", "i128", "i16", "i32", "i64", "i8", "isize", "str",
    "u128", "u16", "u32", "u64", "u8", "usize",
];
/// Sorted JavaScript/TypeScript keyword table for `binary_search` lookup.
pub(crate) const JS_KW: &[&str] = &[
    "as",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "from",
    "function",
    "get",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "keyof",
    "let",
    "new",
    "null",
    "of",
    "private",
    "protected",
    "public",
    "readonly",
    "return",
    "set",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "type",
    "typeof",
    "undefined",
    "var",
    "void",
    "while",
    "yield",
];
/// Sorted JavaScript/TypeScript primitive type table for `binary_search` lookup.
pub(crate) const JS_TY: &[&str] = &[
    "any", "bigint", "boolean", "never", "number", "object", "string", "symbol", "unknown",
];
/// Sorted Python keyword table for `binary_search` lookup.
pub(crate) const PY_KW: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "case", "class",
    "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if",
    "import", "in", "is", "lambda", "match", "nonlocal", "not", "or", "pass", "raise", "return",
    "try", "while", "with", "yield",
];
/// Sorted Python built-in type table for `binary_search` lookup.
pub(crate) const PY_TY: &[&str] = &[
    "bool",
    "bytearray",
    "bytes",
    "dict",
    "float",
    "frozenset",
    "int",
    "list",
    "object",
    "set",
    "str",
    "tuple",
    "type",
];
/// Sorted POSIX/Bash shell keyword table for `binary_search` lookup.
pub(crate) const SH_KW: &[&str] = &[
    "case", "do", "done", "elif", "else", "esac", "export", "fi", "for", "function", "if", "in",
    "local", "readonly", "return", "select", "then", "until", "while",
];
/// Sorted lowercase SQL keyword table for case-insensitive `binary_search_by` lookup.
pub(crate) const SQL_KW: &[&str] = &[
    "all",
    "alter",
    "and",
    "as",
    "asc",
    "avg",
    "begin",
    "between",
    "by",
    "case",
    "cast",
    "coalesce",
    "commit",
    "count",
    "create",
    "default",
    "delete",
    "desc",
    "distinct",
    "drop",
    "else",
    "end",
    "exists",
    "false",
    "foreign",
    "from",
    "full",
    "group",
    "having",
    "if",
    "in",
    "index",
    "inner",
    "insert",
    "into",
    "is",
    "join",
    "key",
    "left",
    "like",
    "limit",
    "max",
    "min",
    "not",
    "null",
    "offset",
    "on",
    "or",
    "order",
    "outer",
    "primary",
    "recursive",
    "references",
    "returning",
    "right",
    "rollback",
    "select",
    "set",
    "sum",
    "table",
    "then",
    "true",
    "union",
    "unique",
    "update",
    "values",
    "view",
    "when",
    "where",
    "with",
];
/// Sorted lowercase SQL primitive type table for case-insensitive `binary_search_by` lookup.
pub(crate) const SQL_TY: &[&str] = &[
    "bigint",
    "blob",
    "bool",
    "boolean",
    "bytea",
    "char",
    "date",
    "decimal",
    "double",
    "float",
    "int",
    "integer",
    "json",
    "jsonb",
    "numeric",
    "real",
    "smallint",
    "text",
    "time",
    "timestamp",
    "uuid",
    "varchar",
];

#[cfg(test)]
pub(crate) const KEYWORD_TABLES: &[(&str, &[&str], bool)] = &[
    ("RUST_KW", RUST_KW, false),
    ("RUST_TY", RUST_TY, false),
    ("JS_KW", JS_KW, false),
    ("JS_TY", JS_TY, false),
    ("PY_KW", PY_KW, false),
    ("PY_TY", PY_TY, false),
    ("SH_KW", SH_KW, false),
    ("SQL_KW", SQL_KW, true),
    ("SQL_TY", SQL_TY, true),
];

#[cfg(test)]
#[path = "parse_cache_tests.rs"]
mod tests;
