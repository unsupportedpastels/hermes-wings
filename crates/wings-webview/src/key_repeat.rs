//! Whether the key event under way repeats a key that is held down.

/// What the system says of the key event it is delivering now. Only macOS needs to be asked: the
/// other systems' key events say it themselves.
pub fn is_repeating() -> bool {
    #[cfg(target_os = "macos")]
    return crate::macos::is_key_repeating();
    #[cfg(not(target_os = "macos"))]
    false
}
