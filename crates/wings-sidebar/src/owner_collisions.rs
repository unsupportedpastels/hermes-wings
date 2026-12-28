//! The ordinary sidebar's owner pool, before pagination, folding and virtualization.
use std::collections::HashSet;

use crate::model::{
    BranchClusterModel, ChatRowModel, PreparedQuery, ProjectRowModel, SessionMenuOwner,
};
use crate::state::SidebarState;
use wings_protocol::fleet_roster::FleetRoster;
use wings_protocol::sidebar_model::{is_messaging_source, session_owner_connection};

fn nonempty(s: &str) -> Option<&str> {
    let s = s.trim();
    (!s.is_empty()).then_some(s)
}

/// The reducer already looked up the unique row while opening the menu. Don't
/// let a retained More callback attach its old owner to a different live row.
pub fn menu_owner_changed(sb: &SidebarState, painted: Option<&SessionMenuOwner>) -> bool {
    let (Some(painted), Some(target)) = (painted, &sb.row_actions.menu_target) else {
        return false;
    };
    let current = &target.owner;
    if let Some(profile) = painted.profile.as_deref().and_then(nonempty)
        && current.profile.as_deref() != Some(profile)
    {
        return true;
    }
    let Some(conn) = painted.connection_id.as_deref().and_then(nonempty) else {
        return false;
    };
    let live = session_owner_connection(
        current.connection_id.as_deref(),
        sb.connection_id.as_deref(),
    );
    let installs = &sb.row_actions.connection_install_ids;
    live != conn
        && installs
            .get(conn)
            .is_none_or(|install| installs.get(live) != Some(install))
}

/// Loaded rows only. Export and Reload must not acquire owners from a search hit.
pub fn visit_loaded<'a>(
    sb: &'a SidebarState,
    active: &'a str,
    mut visit: impl FnMut(&'a ChatRowModel, &'a str),
) {
    let clusters = |cs: &'a [BranchClusterModel]| {
        cs.iter()
            .flat_map(|c| [&c.parent].into_iter().chain(&c.children))
    };
    let projects = |ps: &'a [ProjectRowModel]| {
        ps.iter()
            .flat_map(move |p| clusters(&p.clusters).chain(&p.sessions))
    };
    for r in &sb.pinned {
        visit(r, active);
    }
    for r in projects(&sb.projects).chain(clusters(&sb.clusters)) {
        visit(r, active);
    }
    for (k, ps) in &sb.agent_projects {
        let fb = nonempty(k).unwrap_or(active);
        for r in projects(ps) {
            visit(r, fb);
        }
    }
    for (k, cs) in &sb.agent_clusters {
        let fb = nonempty(k).unwrap_or(active);
        for r in clusters(cs) {
            visit(r, fb);
        }
    }
}

/// Borrow just the identity fields. An alias of the ambient installation counts
/// as ambient for collision checks, without changing the row's routing metadata.
pub struct ListedOwner<'a> {
    pub id: &'a str,
    pub profile: &'a Option<String>,
    pub connection_id: &'a Option<String>,
}

fn aliases<'a>(roster: Option<&'a FleetRoster>, home: &str) -> HashSet<&'a str> {
    let sources = roster.map_or(&[][..], |r| &r.sources);
    let Some(install) = sources
        .iter()
        .find(|s| s.connection_id.trim() == home)
        .and_then(|s| nonempty(s.install_id.as_deref()?))
    else {
        return HashSet::new();
    };
    sources
        .iter()
        .filter(|s| s.install_id.as_deref().map(str::trim) == Some(install))
        .filter_map(|s| nonempty(&s.connection_id))
        .filter(|id| *id != home)
        .collect()
}

/// Visit all nonarchived loaded owners plus rows eligible in the current view.
/// The caller can check one action or build a single twin set for a whole list.
pub fn visit_candidates<'a>(
    sb: &'a SidebarState,
    active: &'a str,
    home: &str,
    roster: Option<&FleetRoster>,
    mut visit: impl FnMut(ListedOwner<'a>, &'a str),
) {
    let query = PreparedQuery::new(&sb.search_query);
    let searching = !query.is_empty();
    let aliases = aliases(roster, home);
    let mut note = |row: &'a ChatRowModel, fallback: &'a str| {
        if row.source.trim().eq_ignore_ascii_case("subagent") {
            return;
        }
        let connection_id = if !aliases.is_empty()
            && aliases.contains(session_owner_connection(
                row.connection_id.as_deref(),
                Some(home),
            )) {
            &None
        } else {
            &row.connection_id
        };
        visit(
            ListedOwner {
                id: &row.id,
                profile: &row.profile,
                connection_id,
            },
            fallback,
        );
    };
    // Like the render pass, determine messaging eligibility from loaded rows,
    // not from search hits. Never rescan the lists per candidate.
    let mut messaging = false;
    visit_loaded(sb, active, |row, fallback| {
        if sb.filter.hide_messaging && !messaging {
            messaging = is_messaging_source(&row.source);
        }
        if !row.archived
            || (sb.filter.matches_row(row, searching, messaging)
                && (row.matches_prepared(&query)
                    || query.matches(row.profile.as_deref().unwrap_or(fallback))))
        {
            note(row, fallback);
        }
    });
    if searching {
        for row in &sb.chat_list.search.rows {
            if sb.filter.matches_row(row, true, messaging) {
                note(row, "default");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wings_protocol::fleet_roster::FleetRosterSource;

    #[test]
    fn collision_pool_respects_filters_nested_owners_and_known_aliases() {
        let source = |id: &str| FleetRosterSource {
            connection_id: id.into(),
            install_id: Some("same-host".into()),
            ..Default::default()
        };
        let roster = FleetRoster {
            sources: vec![source("home"), source("alias")],
            ..Default::default()
        };
        let row = |id: &str, tag: &str, source: &str| ChatRowModel {
            id: id.into(),
            connection_id: Some(tag.into()),
            source: source.into(),
            ..Default::default()
        };
        let mut sb = SidebarState {
            search_query: "needle".into(),
            ..Default::default()
        };
        let mut cluster = BranchClusterModel::leaf(row("other", "", "telegram"));
        cluster.children.push(row("shared", "alias", "desktop"));
        sb.agent_clusters.insert(" ops ".into(), vec![cluster]);
        sb.filter.hide_messaging = true;
        sb.pinned.push(ChatRowModel {
            archived: true,
            ..row("hidden", "", "desktop")
        });
        sb.chat_list.search.rows = vec![
            row("shared", "local", "desktop"),
            row("shared", "", "subagent"),
            row("shared", "", "telegram"),
        ];
        let mut seen = Vec::new();
        visit_candidates(&sb, "home-agent", "home", Some(&roster), |r, fallback| {
            let conn = session_owner_connection(r.connection_id.as_deref(), Some("home"));
            seen.push((r.id, fallback, conn));
        });
        assert_eq!(
            seen,
            [
                ("other", "ops", "home"),
                ("shared", "ops", "home"),
                ("shared", "default", "local")
            ]
        );
    }
}
