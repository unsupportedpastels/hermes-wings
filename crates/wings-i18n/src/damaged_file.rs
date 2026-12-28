//! What the user reads when a file of this app could not be read and was kept aside. Hermes
//! Desktop has no such text: it writes this to its log.

pub const TITLE: &str = "A saved file could not be read";

pub fn message(path: &str) -> String {
    format!("Wings started a new one. The old file is still here: {path}")
}
