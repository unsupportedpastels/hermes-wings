//! Copy of the left rail that Desktop writes in place or keeps outside its catalog.

use crate::generated::function_signature;

/// `simplified-global-nav.tsx`.
pub const EDGE_HINT_FOLDED: &str = "Drag to resize · click to expand";
pub const EDGE_HINT_UNFOLDED: &str = "Drag to resize · click to collapse";
pub const EDGE_NAME_FOLDED: &str = "Expand sidebar";
pub const EDGE_NAME_UNFOLDED: &str = "Resize or collapse sidebar";
pub const BADGE_NAME_UNFOLDED: &str = "Collapse sidebar";
pub const RELEASE_TO_COLLAPSE: &str = "Release to collapse";

/// "3 unread", or nothing at zero.
pub fn unread(count: usize) -> Option<String> {
    let (_, body) = function_signature("inbox.unreadCount")?.split_once("=> ")?;
    (count > 0).then(|| body.replace("{count}", &count.to_string()))
}

/// `routines-copy.ts`, `railAttention`.
pub fn routines_attention(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some("1 routine needs attention".to_owned()),
        n => Some(format!("{n} routines need attention")),
    }
}

/// Agents that stand still until the user answers.
pub fn agents_waiting(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some("1 agent needs your input".to_owned()),
        n => Some(format!("{n} agents need your input")),
    }
}

/// `machine-version-copy.ts`: names the one machine an update waits on, and counts several.
pub fn machines_waiting(names: &[String]) -> Option<String> {
    match names {
        [] => None,
        [name] => Some(format!("{name}: update available")),
        several => Some(format!("Updates for {} machines", several.len())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_read_like_desktop() {
        assert_eq!(unread(0), None);
        assert_eq!(unread(120).as_deref(), Some("120 unread"));
        assert_eq!(
            [0, 1, 4].map(routines_attention),
            [
                None,
                Some("1 routine needs attention".to_owned()),
                Some("4 routines need attention".to_owned())
            ]
        );
        let names = ["Mini".to_owned(), "Box".to_owned()];
        assert_eq!(machines_waiting(&[]), None);
        assert_eq!(
            machines_waiting(&names[..1]).as_deref(),
            Some("Mini: update available")
        );
        assert_eq!(
            machines_waiting(&names).as_deref(),
            Some("Updates for 2 machines")
        );
    }
}
