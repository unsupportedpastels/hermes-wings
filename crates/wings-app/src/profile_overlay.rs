//! The one extra file in a profile archive. Neither a preferences dump nor a chat snapshot.
use crate::{prefs, theme_glue as themes, workspace::WingsWorkspace};
use serde_json::{Value, json};
use themes::agents::{AGENT_MODES_KEY, AGENT_SKINS_KEY};

pub(super) struct Appearance {
    base: String,
    mode: &'static str,
    simple: bool,
    edits: prefs::prefs_aux::prefs_shared::SharedPrefsHostState,
}

impl Appearance {
    pub(super) fn capture(ws: &WingsWorkspace) -> Self {
        let (skin, dark, system, _) = ws.look.general(&ws.skin, &ws.theme);
        Self {
            base: skin.to_owned(),
            mode: if system {
                "system"
            } else if dark {
                "dark"
            } else {
                "light"
            },
            simple: ws.workspace.sidebar.fleet.simple,
            edits: ws.secondary.shared_prefs.clone(),
        }
    }

    /// Read saved choices off the UI thread, with unsaved changes from the originating window.
    pub(super) fn desktop(self, profile: &str) -> Result<String, String> {
        let mut prefs = prefs::load_shared_ui_prefs();
        self.edits.apply_to_prefs(&mut prefs);
        let entry = |key: &str| -> Option<String> {
            let map: Value = serde_json::from_str(prefs.get(key)?).ok()?;
            Some(map[profile].as_str()?.to_owned())
        };
        let own = |key| (profile != "default").then(|| entry(key)).flatten();
        let mode =
            own(AGENT_MODES_KEY).filter(|m| matches!(m.as_str(), "dark" | "light" | "system"));
        let skin = own(AGENT_SKINS_KEY).unwrap_or(self.base);
        let mut overlay = json!({"version":1, "skin":skin,"mode":mode.as_deref().unwrap_or(self.mode),
            "profileColor":entry("hermes.desktop.profileColors"), "layoutTree":layout(self.simple)});
        if themes::builtin_name(&skin).is_none() {
            let record = prefs
                .remove(themes::USER_THEMES_PREF_KEY)
                .or_else(|| prefs::theme::load_user_themes(None));
            if let Some(mut record) =
                record.and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                && let Some(theme) = record.get_mut(&skin)
                && theme["name"] == skin
                && themes::desktop_theme(theme).is_some()
            {
                overlay["themes"][&skin] = theme.take();
            } else {
                overlay["skin"] = crate::DEFAULT_SKIN.into();
            }
        }
        serde_json::to_string_pretty(&overlay).map_err(|e| e.to_string())
    }
}

// The standard pane arrangements, including the tools at rest. Never include session tabs.
fn layout(simple: bool) -> Value {
    let group = |id: &str, pane: &str| json!({"id":id,"type":"group","active":pane,"panes":[pane]});
    let sessions = group("grp-sessions", "sessions");
    let main = group("grp-main", "workspace");
    let terminal = group("grp-terminal", "terminal");
    let rail = json!({"id":"spl-rail","type":"split","orientation":"row","weights":[1,1.2],
        "children":[group("grp-review","review"),group("grp-files","files")]});
    let children = if simple {
        json!([sessions,{"id":"spl-main","type":"split","orientation":"column","weights":[3,1],"children":[main,terminal]},rail])
    } else {
        json!([sessions,main,{"id":"spl-right","type":"split","orientation":"column","weights":[1.6,1],"children":[rail,terminal]}])
    };
    json!({"id":"spl-root","type":"split","orientation":"row","weights":[1,3.4,1.25],"children":children})
}
