//! Why an inline preview could not be shown.

use std::fmt;

use crate::host::WebViewError;

/// Error returned when mounting an inline preview widget or URL embed fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InlinePreviewError {
    /// The embed specification failed URL or sandbox attribute validation.
    InvalidEmbed(&'static str),
    /// The native webview slot could not be created or is unavailable.
    Backend(WebViewError),
}

impl fmt::Display for InlinePreviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEmbed(msg) => write!(f, "invalid inline embed specification: {msg}"),
            Self::Backend(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for InlinePreviewError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Backend(err) => Some(err),
            Self::InvalidEmbed(_) => None,
        }
    }
}
