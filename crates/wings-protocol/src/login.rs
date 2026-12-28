//! A sign-in attempt belongs to exactly one window. No tokens on disk or argv.
use crate::{api::Connection, signin};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Default)]
pub struct Login {
    active: Option<Arc<AtomicBool>>,
    pub error: String,
}
pub struct Attempt {
    stop: Arc<AtomicBool>,
    origin: String,
}
impl Login {
    pub fn busy(&self) -> bool {
        self.active.is_some()
    }
    pub fn begin(&mut self, origin: &str) -> Option<Attempt> {
        if self.busy() {
            return None;
        }
        self.error.clear();
        let Some(normalized) = signin::normalize_gateway_url(origin) else {
            self.error =
                "The server address is missing or invalid. Extract the entire package.".into();
            return None;
        };
        let stop = Arc::new(AtomicBool::new(false));
        self.active = Some(stop.clone());
        Some(Attempt {
            origin: normalized,
            stop,
        })
    }
    pub fn cancel(&mut self) {
        if let Some(flag) = self.active.take() {
            flag.store(true, Ordering::Release);
        }
    }
    pub fn finish(
        &mut self,
        attempt: &Attempt,
        result: Result<Connection, String>,
    ) -> Option<Connection> {
        if !self
            .active
            .as_ref()
            .is_some_and(|flag| Arc::ptr_eq(flag, &attempt.stop))
        {
            return None;
        }
        self.active = None;
        match result {
            Ok(mut c)
                if c.oauth
                    && !c.token.is_empty()
                    && c.token.bytes().all(|b| b.is_ascii_graphic())
                    && c.url == attempt.origin =>
            {
                c.profile = "default".into();
                Some(c)
            }
            Ok(_) => {
                self.error = "Sign-in did not match this server.".into();
                None
            }
            Err(e) => {
                self.error = e;
                None
            }
        }
    }
}
impl Drop for Login {
    fn drop(&mut self) {
        self.cancel();
    }
}
impl Attempt {
    pub fn run(&self) -> Result<Connection, String> {
        let mut results = signin::sign_in(&self.origin, true, &self.stop)?;
        if results.len() != 1 {
            return Err("The server did not return one account.".into());
        }
        Ok(results.remove(0).1)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_return_cannot_replace_new_login() {
        let host = "https://qa.example.test";
        let mut login = Login::default();
        assert!(login.begin("").is_none());
        let a = login.begin(host).unwrap();
        assert!(login.begin(host).is_none());
        login.cancel();
        let b = login.begin(host).unwrap();
        assert!(a.stop.load(Ordering::Acquire));
        let account = Connection {
            url: host.into(),
            oauth: true,
            token: "fixture".into(),
            ..Default::default()
        };
        assert!(login.finish(&a, Ok(account.clone())).is_none());
        assert!(login.busy());
        let c = login.finish(&b, Ok(account.clone())).unwrap();
        assert_eq!(c.profile, "default");
        let c = login.begin("https://other.example.test").unwrap();
        assert!(login.finish(&c, Ok(account)).is_none());
        assert!(!login.error.is_empty());
    }

    #[test]
    fn begin_normalizes_trailing_slash_and_subpath_prefix() {
        let mut login = Login::default();
        let root = login.begin("https://gateway.example.test/").unwrap();
        assert_eq!(root.origin, "https://gateway.example.test");
        let ok = login
            .finish(
                &root,
                Ok(Connection {
                    url: "https://gateway.example.test".into(),
                    oauth: true,
                    token: "fixture".into(),
                    ..Default::default()
                }),
            )
            .unwrap();
        assert_eq!(ok.url, "https://gateway.example.test");

        let prefixed = login.begin("https://gateway.example.test/hermes/").unwrap();
        assert_eq!(prefixed.origin, "https://gateway.example.test/hermes");
        let ok_prefixed = login
            .finish(
                &prefixed,
                Ok(Connection {
                    url: "https://gateway.example.test/hermes".into(),
                    oauth: true,
                    token: "fixture".into(),
                    ..Default::default()
                }),
            )
            .unwrap();
        assert_eq!(ok_prefixed.url, "https://gateway.example.test/hermes");

        assert!(login.begin("http://gateway.example.test").is_none());
        assert!(login.begin("http://127.0.0.1:8642").is_none());
        assert!(login.begin("https://gateway.example.test/a/..").is_none());
        assert!(!login.error.is_empty());
    }

    #[test]
    fn finish_rejects_whitespace_control_and_non_ascii_tokens() {
        let host = "https://qa.example.test";
        let mut login = Login::default();
        for bad in [
            "",
            "   ",
            "tok en",
            "a\r\nb",
            "tok\0en",
            "tok\x7fen",
            "caf\u{00e9}",
        ] {
            let attempt = login.begin(host).unwrap();
            let conn = Connection {
                url: host.into(),
                oauth: true,
                token: bad.into(),
                ..Default::default()
            };
            assert!(
                login.finish(&attempt, Ok(conn)).is_none(),
                "accepted {bad:?}"
            );
            assert!(!login.busy() && !login.error.is_empty());
            assert!(!login.error.contains(bad) || bad.is_empty());
        }
    }
}
