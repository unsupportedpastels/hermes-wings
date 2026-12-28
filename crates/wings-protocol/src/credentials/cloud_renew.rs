//! Renewal of Hermes Cloud machine bearers. They carry no refresh token: the
//! desktop's portal session mints a new one for the same machine instead.

use super::{NativeTokenSet, RefreshError};
use std::sync::{Arc, OnceLock};

/// Mints a new bearer for a saved gateway URL. `None`: not a Cloud machine.
/// Runs on a blocking worker and stores the bearer itself before returning it.
pub type CloudRenewer =
    Arc<dyn Fn(&str) -> Option<Result<NativeTokenSet, RefreshError>> + Send + Sync>;

static RENEWER: OnceLock<CloudRenewer> = OnceLock::new();

/// Registers the process-wide renewer. Only the first call has effect.
pub fn set_cloud_renewer(renewer: CloudRenewer) {
    let _ = RENEWER.set(renewer);
}

/// A new bearer for `base` when `held` was minted for a Cloud machine.
pub(super) async fn renew(
    base: &str,
    held: &NativeTokenSet,
) -> Option<Result<String, RefreshError>> {
    if held.provider != crate::signin::cloud::AGENT_PROVIDER || !held.refresh_token.is_empty() {
        return None;
    }
    let (renewer, base) = (RENEWER.get()?.clone(), base.to_owned());
    let done = tokio::task::spawn_blocking(move || renewer(&base)).await;
    let failed = |_| RefreshError::Transport("Hermes Cloud renewal failed".into());
    match done.map_err(failed) {
        Ok(out) => out.map(|r| r.map(|t| t.access_token)),
        Err(e) => Some(Err(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::{
        StoredRecord, clear_runtime_record, ensure_fresh_bearer, sync_runtime_record,
    };
    use crate::signin::cloud::AGENT_PROVIDER;

    fn expired(provider: &str) -> StoredRecord {
        StoredRecord {
            oauth: Some(NativeTokenSet {
                access_token: "old".into(),
                expires_at: 1,
                provider: provider.into(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn expired_cloud_bearer_is_reminted_and_others_are_not() {
        set_cloud_renewer(Arc::new(|base| match base {
            "https://renew-ok.example.test" => Some(Ok(NativeTokenSet {
                access_token: "new".into(),
                ..Default::default()
            })),
            "https://renew-lost.example.test" => Some(Err(RefreshError::AuthRejected)),
            _ => None,
        }));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let cases = [
            (
                "https://renew-ok.example.test",
                AGENT_PROVIDER,
                Ok(Some("new")),
            ),
            ("https://renew-lost.example.test", AGENT_PROVIDER, Err(())),
            // A gateway's own expired bearer never reaches the Cloud session.
            ("https://renew-ok.example.test", "nous", Err(())),
        ];
        for (url, provider, want) in cases {
            sync_runtime_record(url, &expired(provider));
            let got = rt.block_on(ensure_fresh_bearer(url, "old", true));
            assert_eq!(got.as_ref().map(|t| t.as_deref()).map_err(|_| ()), want);
            clear_runtime_record(url);
        }
    }
}
