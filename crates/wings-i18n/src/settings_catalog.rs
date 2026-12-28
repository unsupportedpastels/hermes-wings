//! The Settings rows of the command palette. `settings_catalog.txt` comes from Hermes Desktop's
//! own catalog code; `tools/gen_settings_catalog.mjs` describes its columns.

/// What kind of place a [`SettingsRow`] opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsKind {
    /// A page of Settings.
    Page,
    /// A page inside a page.
    Subpage,
    /// One control.
    Setting,
    /// One field of the agent's configuration file.
    Config,
    /// A page about one agent.
    Agent,
}

/// One row of the catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingsRow {
    pub kind: SettingsKind,
    pub id: &'static str,
    /// Desktop's icon name.
    pub icon: &'static str,
    /// Query of the route that opens it; for an agent's page, its `tab`.
    pub query: &'static str,
    pub label: &'static str,
    pub context: &'static str,
    pub description: &'static str,
    keywords: &'static str,
    /// The feature a machine must have for the row to work, if any.
    pub needs: &'static str,
}

impl SettingsRow {
    /// Extra words that find the row.
    pub fn keywords(&self) -> impl Iterator<Item = &'static str> {
        self.keywords.split('|').filter(|word| !word.is_empty())
    }
}

fn parse(line: &'static str) -> Option<SettingsRow> {
    let mut cells = line.split('\t');
    let kind = match cells.next()? {
        "page" => SettingsKind::Page,
        "subpage" => SettingsKind::Subpage,
        "setting" => SettingsKind::Setting,
        "config" => SettingsKind::Config,
        "agent" => SettingsKind::Agent,
        _ => return None,
    };
    Some(SettingsRow {
        kind,
        id: cells.next()?,
        icon: cells.next()?,
        query: cells.next()?,
        label: cells.next()?,
        context: cells.next()?,
        description: cells.next()?,
        keywords: cells.next()?,
        needs: cells.next()?,
    })
}

/// Every row, in Desktop's order.
pub fn settings_catalog() -> impl Iterator<Item = SettingsRow> {
    include_str!("settings_catalog.txt")
        .lines()
        .filter_map(parse)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_line_is_a_row() {
        let lines = include_str!("settings_catalog.txt").lines().count();
        let rows: Vec<_> = settings_catalog().collect();
        assert!(
            rows.len() == lines && lines > 200,
            "{} of {lines}",
            rows.len()
        );
        let theme = rows.iter().find(|r| r.id == "setting:appearance.theme");
        let theme = theme.expect("theme row");
        assert_eq!((theme.kind, theme.label), (SettingsKind::Setting, "Theme"));
        assert!(theme.query.contains("setting=appearance.theme"));
        let tray: Vec<_> = rows.iter().filter(|r| !r.needs.is_empty()).collect();
        assert!(tray.iter().all(|r| r.needs == "tray") && tray.len() == 1);
    }
}
