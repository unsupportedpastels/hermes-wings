//! Pure billing-block payload parsed from gateway completion and error events.
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BillingBlock {
    pub provider: String,
    pub provider_label: String,
    pub is_nous: bool,
    pub message: String,
    pub billing_url: Option<String>,
}

impl BillingBlock {
    pub fn parse(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let provider = obj.get("provider")?.as_str()?.trim();
        let explicit_label = obj
            .get("provider_label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let is_nous = obj
            .get("is_nous")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| provider.eq_ignore_ascii_case("nous"));
        if provider.is_empty() && explicit_label.is_none() && !is_nous {
            return None;
        }
        let provider_label = explicit_label
            .unwrap_or(if is_nous && provider.is_empty() {
                "Nous Portal"
            } else {
                provider
            })
            .to_owned();
        let message = obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_owned();
        let billing_url = obj
            .get("billing_url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Some(Self {
            provider: provider.to_owned(),
            provider_label,
            is_nous,
            message,
            billing_url,
        })
    }

    pub fn title(&self) -> String {
        if self.is_nous {
            "Out of Nous credits".into()
        } else {
            format!("Out of credits — {}", self.provider_label)
        }
    }

    pub fn body(&self) -> &str {
        if self.message.is_empty() {
            "Your account is out of credits. Add credits to keep going."
        } else {
            &self.message
        }
    }

    pub fn cta_label(&self) -> &'static str {
        if self.is_nous {
            "Open billing"
        } else {
            "Add credits"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn billing_block_accepts_canonical_c78524ca_shape_and_null_optionals() {
        let canonical = BillingBlock::parse(&json!({
            "provider": "openrouter",
            "provider_label": "OpenRouter",
            "model": "nous/hermes-4-70b",
            "billing_url": null,
            "is_nous": false,
            "message": "Credits exhausted\nSecond line",
            "unverified": true
        }))
        .expect("canonical block");
        assert_eq!(canonical.provider, "openrouter");
        assert_eq!(canonical.provider_label, "OpenRouter");
        assert!(!canonical.is_nous);
        assert_eq!(canonical.message, "Credits exhausted");
        assert_eq!(canonical.billing_url, None);

        let nulls = BillingBlock::parse(&json!({
            "provider": "nous",
            "provider_label": null,
            "is_nous": null,
            "message": null,
            "billing_url": "   "
        }))
        .expect("null optionals");
        assert!(nulls.is_nous);
        assert_eq!(nulls.provider_label, "nous");
        assert_eq!(nulls.message, "");
        assert_eq!(nulls.billing_url, None);
    }

    #[test]
    fn billing_block_accepts_host_resolved_empty_provider_with_label() {
        assert_eq!(BillingBlock::parse(&json!({"provider": ""})), None);
        assert_eq!(
            BillingBlock::parse(&json!({"provider": "   ", "provider_label": "  "})),
            None
        );
        let host_resolved = BillingBlock::parse(&json!({
            "provider": "",
            "provider_label": "OpenAI",
            "billing_url": "https://platform.example.test/billing",
            "is_nous": false,
            "message": "Quota exceeded"
        }))
        .expect("host-resolved block");
        assert_eq!(host_resolved.provider, "");
        assert_eq!(host_resolved.provider_label, "OpenAI");
        assert_eq!(host_resolved.title(), "Out of credits — OpenAI");

        let nous_empty = BillingBlock::parse(&json!({
            "provider": "",
            "is_nous": true
        }))
        .expect("nous block without slug");
        assert_eq!(nous_empty.provider_label, "Nous Portal");
        assert_eq!(nous_empty.title(), "Out of Nous credits");
    }
}
