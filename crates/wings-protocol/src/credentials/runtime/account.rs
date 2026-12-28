//! Which account a sign-in belongs to, whatever token it has right now.

use super::*;
use crate::api::Connection;

/// Who `conn` is signed in as, or `None` when that is not certain: the token has to be the current
/// one of the grant kept for this gateway, or one that was exchanged for it, and the gateway has
/// to have named the user.
pub(crate) fn oauth_account(conn: &Connection) -> Option<String> {
    let base = normalize_base_url(&conn.url);
    let guard = runtime().lock().ok().filter(|_| conn.oauth)?;
    let grant = guard.records.get(&base)?.oauth.as_ref()?;
    let ours = is_valid_token(&conn.token)
        && (grant.access_token == conn.token || has_alias(&guard.superseded, &base, &conn.token));
    let (provider, user) = (grant.provider.trim(), grant.user_id.trim());
    (ours && !user.is_empty()).then(|| format!("{}:{provider}{user}", provider.len()))
}

/// Whether two connections are one account on one gateway. A renewed token does not change that.
pub(crate) fn same_account(a: &Connection, b: &Connection) -> bool {
    a.url == b.url
        && a.oauth == b.oauth
        && (a.token == b.token || oauth_account(a).is_some_and(|who| oauth_account(b) == Some(who)))
}

/// Whether `new` is `old` with nothing but a renewed token.
pub(super) fn only_renewed(old: Option<&StoredRecord>, new: &StoredRecord) -> bool {
    let (Some(old), Some(grant)) = (old, &new.oauth) else {
        return false;
    };
    let mut renewed = old.clone();
    let named = !grant.user_id.trim().is_empty();
    let same_user = old
        .oauth
        .as_ref()
        .is_some_and(|o| (&o.provider, &o.user_id) == (&grant.provider, &grant.user_id));
    renewed.oauth.clone_from(&new.oauth);
    named && same_user && renewed == *new
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(token: &str, user: &str) -> StoredRecord {
        StoredRecord {
            oauth: Some(NativeTokenSet {
                access_token: token.into(),
                refresh_token: format!("{token}-refresh"),
                provider: "portal".into(),
                user_id: user.into(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn conn(url: &str, token: &str) -> Connection {
        Connection {
            url: url.into(),
            token: token.into(),
            oauth: true,
            ..Default::default()
        }
    }

    fn renew(url: &str, from: &str, to: StoredRecord) {
        let base = normalize_base_url(url);
        let mut g = runtime().lock().unwrap();
        push_alias(&mut g.superseded, &base, from);
        g.records.insert(base, to);
    }

    #[test]
    fn a_renewed_token_is_the_same_account_and_nothing_else_is() {
        let url = "https://renewed.example.test";
        sync_runtime_record(url, &grant("first", "u1"));
        let old = conn(url, "first");
        renew(url, "first", grant("second", "u1"));
        assert!(same_account(&old, &conn(url, "second")));
        // Stored replies are filed under the same name.
        let filed = |token| crate::gateway_auth::cache_identity(&conn(url, token));
        assert!(filed("first").is_some() && filed("first") == filed("second"));
        assert_eq!(filed("unknown"), None);
        assert!(!same_account(&old, &conn(url, "unknown")));
        assert!(!same_account(
            &old,
            &conn("https://other.example.test", "second")
        ));

        // Someone else signs in, or the gateway stops naming the user.
        sync_runtime_record(url, &grant("third", "u2"));
        assert!(!same_account(&old, &conn(url, "third")));
        sync_runtime_record(url, &grant("fourth", ""));
        renew(url, "fourth", grant("fifth", ""));
        assert!(!same_account(&conn(url, "fourth"), &conn(url, "fifth")));

        // Signed out: the same token again proves nothing.
        clear_runtime_record(url);
        assert_eq!(oauth_account(&old), None);
    }

    #[test]
    fn a_record_with_another_user_or_header_is_not_a_renewal() {
        let old = grant("first", "u1");
        assert!(only_renewed(Some(&old), &grant("second", "u1")));
        assert!(!only_renewed(Some(&old), &grant("second", "u2")));
        assert!(!only_renewed(
            Some(&grant("first", "")),
            &grant("second", "")
        ));
        assert!(!only_renewed(None, &old));
        let mut moved = grant("second", "u1");
        moved.headers.push(("x-team".into(), "b".into()));
        assert!(!only_renewed(Some(&old), &moved));
    }
}
