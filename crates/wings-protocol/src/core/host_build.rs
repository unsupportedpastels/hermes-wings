//! What a gateway says about its own build: whether it fits this app and whether an update waits
//! (`store/updates.ts`, `reportBackendContract` and `reportInstallMethodWarning`).

use serde_json::Value;

/// The numbered contract this client speaks.
const CONTRACT: i64 = 8;
/// The named protocol this client speaks. A gateway that names one sends no number.
const PROTOCOL: &str = "hermes-gateway-v1";

/// How old the gateway's side of the contract is, next to this app's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    GatewayOlder,
    Same,
    AppOlder,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostBuild {
    pub fit: Option<Fit>,
    /// How many changes behind the gateway is. Negative means "some".
    pub behind: Option<i64>,
    /// The command that updates it, as its own machine would run it.
    pub update_command: Option<String>,
    pub install_warning: Option<String>,
}

fn text(p: &Value, key: &str) -> Option<String> {
    let text = p[key].as_str().map(str::trim)?;
    (!text.is_empty()).then(|| text.to_owned())
}

fn fit(p: &Value) -> Option<Fit> {
    if let Some(name) = p["desktop_protocol"].as_str() {
        return Some(if name == PROTOCOL {
            Fit::Same
        } else {
            Fit::GatewayOlder
        });
    }
    let raw = &p["desktop_contract"];
    let number = raw.as_i64().or_else(|| raw.as_str()?.trim().parse().ok())?;
    Some(match number.cmp(&CONTRACT) {
        std::cmp::Ordering::Less => Fit::GatewayOlder,
        std::cmp::Ordering::Equal => Fit::Same,
        std::cmp::Ordering::Greater => Fit::AppOlder,
    })
}

impl HostBuild {
    /// Reads what an opened chat says. A gateway that names no contract is older than all of them.
    pub(in crate::core) fn opened(&mut self, info: &Value) {
        if !info.is_object() {
            return;
        }
        self.fit = Some(fit(info).unwrap_or(Fit::GatewayOlder));
        self.install_warning = text(info, "install_warning");
        self.changed(info);
    }

    /// Reads an update to an open chat, which may leave everything out.
    pub(in crate::core) fn changed(&mut self, p: &Value) {
        self.fit = fit(p).or(self.fit);
        // `null` means the gateway has not looked yet.
        self.behind = p["update_behind"].as_i64().or(self.behind);
        self.update_command = text(p, "update_command").or(self.update_command.take());
        self.install_warning = text(p, "install_warning").or(self.install_warning.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn opened(info: Value) -> HostBuild {
        let mut build = HostBuild::default();
        build.opened(&info);
        build
    }

    #[test]
    fn the_contract_decides_which_side_is_older() {
        let fit = |info| opened(info).fit;
        assert_eq!(fit(json!({ "desktop_contract": 8 })), Some(Fit::Same));
        assert_eq!(
            fit(json!({ "desktop_contract": 7 })),
            Some(Fit::GatewayOlder)
        );
        assert_eq!(fit(json!({ "desktop_contract": 9 })), Some(Fit::AppOlder));
        assert_eq!(fit(json!({ "model": "m" })), Some(Fit::GatewayOlder));
        assert_eq!(fit(Value::Null), None, "nothing was opened");
        let named = json!({ "desktop_protocol": PROTOCOL, "desktop_contract": 3 });
        assert_eq!(fit(named), Some(Fit::Same));
        let other = json!({ "desktop_protocol": "hermes-gateway-v0" });
        assert_eq!(fit(other), Some(Fit::GatewayOlder));
    }

    #[test]
    fn an_update_that_leaves_something_out_changes_nothing() {
        let mut build = opened(json!({
            "desktop_contract": 8, "update_behind": 3, "update_command": "hermes update"
        }));
        let before = build.clone();
        build.changed(&json!({ "running": true, "update_behind": null }));
        assert_eq!(build, before);
        build.changed(&json!({ "update_behind": 0 }));
        assert_eq!(build.behind, Some(0));
    }
}
