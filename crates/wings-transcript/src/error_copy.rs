//! Title and body of an error card (Desktop `lib/error-surface-copy.ts`).

use wings_i18n::generated::strings;
use wings_protocol::core::error_surface::{AuthKind, ErrorCopyKey, ErrorSurface};

const THREAD: &str = "assistant.thread.";

fn say(key: &str, args: &[(&str, &str)]) -> String {
    wings_i18n::text(&format!("{THREAD}{key}"), args)
}

/// The failing provider's name in a sentence.
pub(crate) fn provider_name(surface: &ErrorSurface) -> &str {
    Some(surface.provider_name())
        .filter(|name| !name.is_empty())
        .unwrap_or(strings::ASSISTANT_THREAD_ERROR_GENERIC_PROVIDER)
}

/// Title and body for a failure. `reset_clock` is the local `HH:mm` of the descriptor's reset.
/// Never contains the raw error: that belongs to the details.
pub fn error_card_text(
    surface: Option<&ErrorSurface>,
    reset_clock: &str,
    now_ms: i64,
) -> (String, String) {
    let layer_text = |layer: &str, message: &str| {
        let body = if message.is_empty() {
            say(&format!("errorLayerBodies.{layer}"), &[])
        } else {
            message.to_owned()
        };
        (say(&format!("errorLayers.{layer}"), &[]), body)
    };
    let Some(s) = surface else {
        return layer_text("generic", "");
    };
    let (provider, model) = (provider_name(s), s.model_name());
    let possessive = if model.is_empty() {
        String::new()
    } else {
        format!("{model}'s")
    };
    let args = [
        ("provider", provider),
        ("model", model),
        ("time", reset_clock),
        ("possessive", possessive.as_str()),
    ];
    let pair = |title: &str, body: &str| (say(title, &args), say(body, &args));

    match (s.layer.as_str(), s.auth_kind) {
        ("auth", Some(AuthKind::OAuth)) => {
            if s.code == "claude_code_refresh_blocked" {
                let title = say(
                    "errorAuthKinds.oauth.title",
                    &[("provider", wings_i18n::claude_code_provider_name())],
                );
                let body = if s.message.is_empty() {
                    say("errorOauthExpired", &args)
                } else {
                    s.message.clone()
                };
                return (title, body);
            }
            return pair("errorAuthKinds.oauth.title", "errorOauthExpired");
        }
        ("auth", Some(AuthKind::ApiKey)) => {
            return pair(
                "errorAuthKinds.api_key.title",
                "errorAuthKinds.api_key.body",
            );
        }
        _ => {}
    }
    if let Some(at) = s.resets_at {
        if s.code == "rate_limit" {
            let passed = (at as i64).saturating_mul(1000) <= now_ms;
            let body = if passed {
                "errorRateLimitQuotaResetBody"
            } else {
                "errorRateLimitResetBody"
            };
            return pair("errorRateLimitQuotaTitle", body);
        }
        if s.code == "upstream_rate_limit" && s.retry_delay_ms(now_ms).is_some() {
            return pair(
                "errorCodes.upstream_rate_limit.title",
                "errorRateLimitResetBody",
            );
        }
    }
    if s.code == "data_policy_denied" && s.free_model {
        return pair(
            "errorDataPolicyFreeModel.title",
            "errorDataPolicyFreeModel.body",
        );
    }
    match s.copy_key() {
        ErrorCopyKey::Layer(layer) => layer_text(layer, &s.message),
        ErrorCopyKey::Code(code) => {
            let own_sentence = s.is_free_tier() || code == "usage_window";
            let body = if own_sentence && !s.message.is_empty() {
                s.message.clone()
            } else {
                let no_retry = (!s.retryable)
                    .then(|| say(&format!("errorCodes.{code}.bodyNoRetry"), &args))
                    .filter(|text| !text.is_empty());
                no_retry.unwrap_or_else(|| say(&format!("errorCodes.{code}.body"), &args))
            };
            (say(&format!("errorCodes.{code}.title"), &args), body)
        }
    }
}

/// `12m 03s` or `1h 05m 03s` for the countdown of a scheduled retry.
pub(crate) fn countdown(remaining_ms: i64) -> String {
    let total = remaining_ms.max(0).saturating_add(999) / 1000;
    let (h, m, s) = (total / 3600, total % 3600 / 60, total % 60);
    if h > 0 {
        format!("{h}h {m:02}m {s:02}s")
    } else {
        format!("{m}m {s:02}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wings_protocol::core::error_surface::ERROR_CODES;

    const NOW: i64 = 1_800_000_000_000;

    fn surface(layer: &str, code: &str) -> ErrorSurface {
        ErrorSurface {
            layer: layer.into(),
            code: code.into(),
            retryable: true,
            provider: "openrouter".into(),
            provider_label: "OpenRouter".into(),
            model: "vendor/m1".into(),
            ..ErrorSurface::default()
        }
    }

    #[test]
    fn every_known_code_has_filled_in_words() {
        for code in ERROR_CODES {
            for retryable in [true, false] {
                let mut s = surface("provider", code);
                s.retryable = retryable;
                let (title, body) = error_card_text(Some(&s), "", NOW);
                for text in [&title, &body] {
                    assert!(!text.is_empty(), "{code}");
                    assert!(!text.contains(['{', '$', '}']), "{code}: {text}");
                }
                assert_ne!(
                    title,
                    strings::ASSISTANT_THREAD_ERROR_LAYERS_PROVIDER,
                    "{code} reads its own entry"
                );
            }
        }
    }

    #[test]
    fn copy_matches_desktop_in_the_special_cases() {
        let t = |s: &ErrorSurface, clock: &str| error_card_text(Some(s), clock, NOW);
        assert_eq!(
            t(&surface("provider", "context_overflow"), "").1,
            "The conversation no longer fits m1's context window. Compress it to keep going."
        );
        let mut auth = surface("auth", "auth");
        auth.auth_kind = Some(AuthKind::OAuth);
        assert_eq!(t(&auth, "").0, "Sign in to OpenRouter again");
        let mut limit = surface("provider", "rate_limit");
        limit.resets_at = Some(NOW as u64 / 1000 + 60);
        assert_eq!(
            t(&limit, "14:05"),
            (
                "OpenRouter usage limit reached".into(),
                "You've hit OpenRouter's rate limit. It resets at 14:05.".into()
            )
        );
        limit.resets_at = Some(1);
        assert_eq!(
            t(&limit, "14:05").1,
            "Your OpenRouter usage limit has reset. Retry to send it again."
        );
        assert_eq!(
            t(&surface("endpoint", "timeout"), "").0,
            "Can't reach your model server"
        );
        let mut window = surface("billing", "usage_window");
        window.message = "Weekly limit reached.".into();
        assert_eq!(t(&window, "").1, "Weekly limit reached.");
        // A sentence sent for a provider failure is not trusted as the card's words.
        let mut raw = surface("provider", "server_error");
        raw.message = "Traceback".into();
        assert!(!t(&raw, "").1.contains("Traceback"));
        assert_eq!(
            error_card_text(None, "", NOW).0,
            strings::ASSISTANT_THREAD_ERROR_LAYERS_GENERIC
        );
        assert_eq!(countdown(723_000), "12m 03s");
        assert_eq!(countdown(3_903_000), "1h 05m 03s");
    }

    #[test]
    fn claude_code_refresh_blocked_keeps_message_and_titles_claude_code() {
        let mut s = surface("auth", "claude_code_refresh_blocked");
        s.auth_kind = Some(AuthKind::OAuth);
        s.provider = "anthropic".into();
        s.provider_label = "Anthropic".into();
        s.message = "Renew your external CLI login on this device, then retry.".into();
        let expected_title = format!(
            "Sign in to {} again",
            wings_i18n::claude_code_provider_name()
        );
        let (title, body) = error_card_text(Some(&s), "", NOW);
        assert_eq!(title, expected_title);
        assert_ne!(title, "Sign in to Anthropic again");
        assert_eq!(body, s.message);

        s.message.clear();
        let (title, body) = error_card_text(Some(&s), "", NOW);
        assert_eq!(title, expected_title);
        assert!(body.contains("Anthropic"));
    }
}
