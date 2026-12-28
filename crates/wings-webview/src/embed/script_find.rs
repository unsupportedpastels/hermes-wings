//! Find in the embedded pages, on every platform.
//!
//! Matches are marked with the CSS highlight registry, so the page's own elements stay as they
//! are. The bar follows Hermes Desktop's `find-bar.tsx`.

use serde::Serialize;

pub(super) const FIND_JS: &str = include_str!("assets/find.js");

/// Words the find bar shows and reads out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct FindText {
    pub find: &'static str,
    pub previous: &'static str,
    pub next: &'static str,
    pub close: &'static str,
}
