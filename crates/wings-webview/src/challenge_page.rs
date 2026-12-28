//! Which addresses the free session's browser check may use, and what its page says about itself
//! (`electron/challenge-window.ts`).

use url::Url;

/// Whether `url` is an address of the portal at `portal`. Two unreadable ones are not.
pub fn on_portal(url: &str, portal: &str) -> bool {
    match (Url::parse(url), Url::parse(portal)) {
        (Ok(url), Ok(portal)) => url.origin().is_tuple() && url.origin() == portal.origin(),
        _ => false,
    }
}

/// Only the portal's `/challenge` pages are ever opened: the address came over the network.
pub fn may_load(url: &str, portal: &str) -> bool {
    on_portal(url, portal)
        && Url::parse(url).is_ok_and(|url| {
            matches!(url.scheme(), "https" | "http")
                && url.username().is_empty()
                && url.password().is_none()
                && (url.path() == "/challenge" || url.path().starts_with("/challenge/"))
        })
}

/// What the page put behind the `#` of its address.
pub fn phase(url: &str) -> &str {
    url.split_once('#').map_or("", |(_, phase)| phase)
}
