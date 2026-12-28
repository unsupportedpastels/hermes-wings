//! The most error text Wings reads. Nobody can read megabytes of it in a notice, and scanning it for
//! secrets would hold the window.

/// Bytes of error text above which one sentence replaces it.
pub const MAX_ERROR_TEXT_BYTES: usize = 100 * 1024;
/// The sentence shown instead.
pub const ERROR_TOO_LARGE: &str = "The error message was too large to show.";

/// `text`, or [`ERROR_TOO_LARGE`] when it is over the limit.
pub fn readable(text: &str) -> &str {
    if text.len() > MAX_ERROR_TEXT_BYTES {
        ERROR_TOO_LARGE
    } else {
        text
    }
}
