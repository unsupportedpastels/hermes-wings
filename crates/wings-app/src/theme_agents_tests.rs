//! Each agent's own look: switching, two windows, launch, and what the page is told.

use super::*;
use crate::theme_glue::agents::{AGENT_MODES_KEY, AGENT_SKINS_KEY};

impl Rig {
    fn switch(&self, win: WindowHandle<Ws>, cx: &mut TestAppContext, agent: &str) {
        win.update(cx, |ws, _, cx| {
            ws.workspace.active_profile = agent.to_owned();
            follow_agent_at(ws, Some(&self.path), cx);
        })
        .expect("switch");
        cx.run_until_parked();
    }

    /// What a native control does: change this window's theme, then commit it.
    fn pick(&self, win: WindowHandle<Ws>, cx: &mut TestAppContext, skin: &str, mode: ThemeMode) {
        win.update(cx, |ws, _, cx| {
            ws.theme = ws.theme.with_mode(mode);
            ws.apply_skin(skin, cx);
            commit_at(ws, Some(&self.path), cx);
        })
        .expect("pick");
        cx.run_until_parked();
    }

    fn relaunch(&self, win: WindowHandle<Ws>, cx: &mut TestAppContext) -> (String, bool) {
        let (theme, skin) = self.restart(win, cx);
        (skin, theme.is_dark())
    }
}

fn worn(win: WindowHandle<Ws>, cx: &TestAppContext) -> (String, bool) {
    let (theme, skin) = state(win, cx);
    (skin, theme.is_dark())
}

fn is(skin: &str, dark: bool) -> (String, bool) {
    (skin.to_owned(), dark)
}

#[gpui::test]
fn each_agent_wears_its_own_look_in_every_window(cx: &mut TestAppContext) {
    let rig = Rig::new("agents", cx);
    let (one, two) = (open(cx), open(cx));
    rig.switch(one, cx, "default");
    rig.switch(two, cx, "default");
    rig.pick(one, cx, "github", ThemeMode::Light);
    assert_eq!(worn(two, cx), is("github", false));

    // A pick on another agent is that agent's own, and the new general one.
    rig.switch(one, cx, "writer");
    assert_eq!(worn(one, cx), is("github", false), "no pick yet");
    rig.pick(one, cx, "ember", ThemeMode::Dark);
    assert_eq!(
        worn(two, cx),
        is("ember", true),
        "the default agent follows"
    );
    rig.pick(two, cx, "slate", ThemeMode::Light);
    assert_eq!(worn(one, cx), is("ember", true), "writer keeps its own");
    assert_eq!(worn(two, cx), is("slate", false));

    // Switching switches, also back, and an agent without a pick wears the general one.
    rig.switch(two, cx, "writer");
    assert_eq!(worn(two, cx), is("ember", true));
    rig.switch(one, cx, "new-agent");
    assert_eq!(worn(one, cx), is("slate", false));
    rig.switch(one, cx, " ");
    assert_eq!(worn(one, cx), is("slate", false));

    // Accent, spacing and bubbles are the same for every agent.
    rig.write(one, cx, json!({DENSITY_PREF_KEY: "compact"}));
    assert_eq!(worn(two, cx), is("ember", true));
    assert!(state(two, cx).0.is_compact());
}

/// The sync that shows another agent also changes the look, while that agent still connects.
#[gpui::test]
fn a_live_agent_switch_changes_the_look_at_once(cx: &mut TestAppContext) {
    use wings_protocol::api::Connection;
    use wings_protocol::core::Client;
    let _rig = Rig::new("agents-live", cx);
    let picks = json!({
        AGENT_SKINS_KEY: "{\"writer\":\"ember\"}",
        THEME_PREF_KEY: "github",
    });
    let mut looks = Looks::default();
    assert!(looks.take_in(picks.as_object().expect("values")));
    cx.update(|cx| cx.set_global(looks));
    let win = cx.add_window(|window, cx| {
        let mut ws = Ws::new_for_options(RuntimeOptions::default(), window, cx);
        attach(&mut ws, window, cx);
        ws
    });
    for (agent, skin) in [
        ("default", "github"),
        ("writer", "ember"),
        ("default", "github"),
    ] {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "http://127.0.0.1:9".into(),
            profile: agent.into(),
            ..Default::default()
        });
        win.update(cx, |ws, window, cx| {
            cx.set_global(crate::globals::ProtocolClientGlobal(client));
            ws.sync_from_client(window, cx);
            assert_eq!(ws.workspace.active_profile, agent);
            assert_eq!(ws.skin, skin, "{agent}");
        })
        .expect("sync");
    }
}

#[gpui::test]
fn launch_starts_with_the_look_of_the_agent_shown_last(cx: &mut TestAppContext) {
    let rig = Rig::new("agents-launch", cx);
    let win = open(cx);
    rig.switch(win, cx, "default");
    rig.pick(win, cx, "github", ThemeMode::Light);
    rig.switch(win, cx, "writer");
    rig.pick(win, cx, "ember", ThemeMode::Dark);
    rig.switch(win, cx, "default");
    rig.pick(win, cx, "slate", ThemeMode::Light);
    assert_eq!(rig.relaunch(win, cx), is("slate", false));
    rig.switch(win, cx, "writer");
    assert_eq!(rig.relaunch(win, cx), is("ember", true));

    // Wings opens the default agent at launch, so its look comes first.
    let route = crate::prefs::default_agent::AgentRoute {
        connection_id: None,
        profile: "default".into(),
    };
    assert!(crate::prefs::default_agent::save(Some(&rig.path), &route));
    assert_eq!(rig.relaunch(win, cx), is("slate", false));
}

#[gpui::test]
fn page_picks_are_per_agent_and_broken_records_are_ignored(cx: &mut TestAppContext) {
    let rig = Rig::new("agents-page", cx);
    let (one, two) = (open(cx), open(cx));
    rig.switch(one, cx, "default");
    rig.switch(two, cx, "writer");
    let rec = record(
        "mine",
        json!({"colors": colors("#101820"), "darkColors": colors("#101820")}),
    );
    rig.write(
        two,
        cx,
        json!({
            USER_THEMES_PREF_KEY: rec,
            AGENT_SKINS_KEY: "{\"writer\":\"mine\",\"other\":7}",
            AGENT_MODES_KEY: "{\"writer\":\"dark\"}",
            THEME_PREF_KEY: "github",
            MODE_PREF_KEY: "light",
        }),
    );
    assert_eq!(worn(one, cx), is("github", false));
    assert_eq!(worn(two, cx), is("mine", true));
    assert_eq!(rig.relaunch(two, cx), is("mine", true));
    for bad in [json!("nope"), json!("[1]"), json!(null)] {
        rig.write(two, cx, json!({AGENT_SKINS_KEY: bad, AGENT_MODES_KEY: bad}));
        assert_eq!(worn(two, cx), is("github", false), "{bad}");
    }
}

/// A chat of another machine, whose agent may have the name of one here, leaves this window's look
/// alone, and so does a switch made on that machine.
#[gpui::test]
fn a_chat_of_another_machine_keeps_the_look_of_this_one(cx: &mut TestAppContext) {
    use crate::globals::ProtocolClientGlobal as Pcg;
    use crate::live_project::live_project_glue::drain_dirty_changes;
    use wings_protocol::api::{Connection, Event};
    use wings_protocol::core::{Client, Phase};
    use wings_protocol::remote_owner;
    let rig = Rig::new("agents-far", cx);
    let win = open(cx);
    rig.switch(win, cx, "writer");
    rig.pick(win, cx, "ember", ThemeMode::Dark);
    rig.switch(win, cx, "default");
    rig.pick(win, cx, "slate", ThemeMode::Dark);
    rig.switch(win, cx, "writer");
    let key = remote_owner::encode("theme-far", "default");
    win.update(cx, |ws, _, cx| {
        crate::remote_tabs::enter(&mut ws.workspace, &mut ws.live, &key, "Far".into());
        follow_agent_at(ws, Some(&rig.path), cx);
        assert_eq!(ws.look.agent, "writer");
    })
    .expect("far chat");
    assert_eq!(worn(win, cx), is("ember", true));

    for (profile, want) in [(key.as_str(), "ember"), ("writer", "noir")] {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "http://127.0.0.1:9".into(),
            profile: profile.into(),
            ..Default::default()
        });
        client.event(Event::Connecting("dial".into()));
        client.event(Event::Connected);
        client.event(Event::Notification {
            method: "event".into(),
            params: json!({"type": "skin.changed", "payload": {"name": "noir"}}),
        });
        assert_eq!((client.phase, client.profile()), (Phase::Online, profile));
        win.update(cx, |ws, window, cx| {
            cx.set_global(Pcg(client));
            ws.live.last_phase = Some(Phase::Online);
            ws.connection_mode = crate::workspace::ConnectionMode::Connected;
            drain_dirty_changes(ws, false, window, cx);
            assert_eq!(ws.skin, want, "{profile}");
        })
        .expect("drain");
    }
}

/// A theme the page finished installing for another agent leaves the general pick empty, which
/// means the default theme and not a theme without a name.
#[gpui::test]
fn an_empty_general_pick_is_the_default_theme(cx: &mut TestAppContext) {
    let rig = Rig::new("agents-empty", cx);
    let (one, two) = (open(cx), open(cx));
    rig.switch(one, cx, "default");
    rig.switch(two, cx, "writer");
    let skins = "{\"writer\":\"ember\"}";
    rig.write(one, cx, json!({THEME_PREF_KEY: "", AGENT_SKINS_KEY: skins}));
    assert_eq!(worn(one, cx).0, crate::DEFAULT_SKIN);
    assert_eq!(worn(two, cx).0, "ember");
}

/// The page resolves its agent's pick from the records, so a native pick has to be in them.
#[gpui::test]
fn native_pick_reaches_the_records_of_every_page(cx: &mut TestAppContext) {
    let rig = Rig::new("agents-records", cx);
    let (one, two) = (open(cx), open(cx));
    rig.switch(one, cx, "writer");
    rig.pick(one, cx, "ember", ThemeMode::Light);
    let saved = crate::prefs::load_shared_ui_prefs_from(&rig.path);
    assert_eq!(saved[AGENT_SKINS_KEY], "{\"writer\":\"ember\"}");
    for win in [one, two] {
        win.read_with(cx, |ws, _| {
            let mut snap = json!({"values": {}});
            ws.secondary.shared_prefs.apply_to_snapshot(&mut snap);
            let values = &snap["values"];
            assert_eq!(values[AGENT_SKINS_KEY], json!("{\"writer\":\"ember\"}"));
            assert_eq!(values[AGENT_MODES_KEY], json!("{\"writer\":\"light\"}"));
        })
        .expect("window");
    }
}

/// A dark agent in front forces the app dark; a window that follows the system stays as it was.
#[gpui::test]
fn forced_side_of_the_front_window_is_not_the_system(cx: &mut TestAppContext) {
    let rig = Rig::new("agents-front", cx);
    let (one, two) = (open(cx), open(cx));
    rig.switch(two, cx, "default");
    rig.pick(two, cx, "github", ThemeMode::Light);
    rig.write(two, cx, json!({MODE_PREF_KEY: "system"}));
    rig.switch(one, cx, "writer");
    rig.write(one, cx, json!({AGENT_MODES_KEY: "{\"writer\":\"dark\"}"}));
    let front = |win: WindowHandle<Ws>, cx: &mut TestAppContext| {
        win.update(cx, |ws, _, cx| came_to_front(ws, Some(&rig.path), cx))
            .expect("front");
        two.update(cx, |ws, _, cx| os_changed(ws, ThemeMode::Dark, cx))
            .expect("report");
        cx.run_until_parked();
    };
    front(one, cx);
    assert_eq!((worn(one, cx).1, worn(two, cx).1), (true, false));
    front(two, cx);
    assert!(worn(two, cx).1, "a report of the system itself counts");
}

/// Two windows on different agents: each paints with its own theme set.
#[gpui::test]
fn painting_a_window_sets_its_own_theme(cx: &mut TestAppContext) {
    let rig = Rig::new("agents-paint", cx);
    let (one, two) = (open(cx), open(cx));
    rig.switch(one, cx, "default");
    rig.pick(one, cx, "github", ThemeMode::Light);
    rig.switch(two, cx, "writer");
    rig.pick(two, cx, "ember", ThemeMode::Dark);
    rig.pick(one, cx, "github", ThemeMode::Light);
    for win in [one, two, one] {
        win.update(cx, |ws, _, cx| {
            before_paint(ws, cx);
            assert_eq!(Theme::current(cx), ws.theme);
        })
        .expect("paint");
    }
}
