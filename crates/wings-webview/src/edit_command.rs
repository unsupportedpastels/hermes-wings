//! Editing verbs the embedded page asks its host to run on the focused field
//! (`window.hermesDesktop.contextMenuEdit`).
//!
//! The platform engine performs each verb itself, so its own rules stay in
//! force: a password field still refuses Cut and Copy.

/// One editing verb, run by the platform webview on whatever has focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditCommand {
    Undo,
    Cut,
    Copy,
    Paste,
    SelectAll,
}

impl EditCommand {
    /// Parses the page's verb name. Unknown names are refused.
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "undo" => Self::Undo,
            "cut" => Self::Cut,
            "copy" => Self::Copy,
            "paste" => Self::Paste,
            "selectAll" => Self::SelectAll,
            _ => return None,
        })
    }

    /// `WEBKIT_EDITING_COMMAND_*` name for `webkit_web_view_execute_editing_command`.
    pub const fn webkit_name(self) -> &'static str {
        match self {
            Self::Undo => "Undo",
            Self::Cut => "Cut",
            Self::Copy => "Copy",
            Self::Paste => "Paste",
            Self::SelectAll => "SelectAll",
        }
    }

    /// Blink editor command name carried by `Input.dispatchKeyEvent`.
    pub const fn blink_name(self) -> &'static str {
        match self {
            Self::Undo => "undo",
            Self::Cut => "cut",
            Self::Copy => "copy",
            Self::Paste => "paste",
            Self::SelectAll => "selectAll",
        }
    }

    /// Parameters for `WebView2`'s `Input.dispatchKeyEvent`. The key itself is
    /// unidentified, so page shortcuts never see a chord.
    pub fn devtools_params(self) -> String {
        let name = self.blink_name();
        format!(r#"{{"type":"rawKeyDown","key":"Unidentified","commands":["{name}"]}}"#)
    }
}

#[cfg(test)]
mod tests {
    use super::EditCommand;

    #[test]
    fn parses_only_known_verbs_and_names_each_engine_command() {
        for (name, webkit) in [
            ("undo", "Undo"),
            ("cut", "Cut"),
            ("copy", "Copy"),
            ("paste", "Paste"),
            ("selectAll", "SelectAll"),
        ] {
            let cmd = EditCommand::parse(name).expect(name);
            assert_eq!(cmd.webkit_name(), webkit);
            let params: serde_json::Value = serde_json::from_str(&cmd.devtools_params()).unwrap();
            assert_eq!(params["commands"], serde_json::json!([name]));
        }
        for bad in ["", "Cut", "delete", "insertText", "cut "] {
            assert_eq!(EditCommand::parse(bad), None, "{bad}");
        }
    }
}
