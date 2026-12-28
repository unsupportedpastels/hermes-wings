//! Words for files that the generated table lacks. Desktop drops edits without asking and reports
//! an unanswered save as a failed one, so it has no text for either.

/// Asks before leaving a file with edits that are not saved.
pub fn discard_edits(name: &str) -> String {
    format!("Your changes to {name} aren't saved and will be lost.")
}

/// The machine did not answer a save, so nobody knows whether it happened.
pub const SAVE_UNCONFIRMED: &str = "Couldn't confirm the save, so the file may or may not hold your changes. They are still here: save again to check.";

#[cfg(test)]
mod tests {
    #[test]
    fn the_details_are_named() {
        assert!(super::discard_edits("a.md").contains("a.md"));
    }
}
