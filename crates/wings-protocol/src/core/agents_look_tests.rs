//! How the look of each agent is read.
use super::*;

#[test]
fn agent_profile_appearances_parse_gateway_rows() {
    use agents::{AgentAppearance, parse_profile_appearances};
    let img = "data:image/png;base64,AA==";
    let payload = json!({"profiles": [
        {"name":"default","is_default":true,"has_avatar":true,"last_session":null,"worker_session":null,"canonical_session":null,"ui_meta":{"hermes-bots":{"color":" #3b82f6 ","shape":"orb:30:inv","imageKind":"photo"}}},
        {"name":"fable","has_avatar":false,"last_session":null,"worker_session":null,"canonical_session":null,"ui_meta":{"hermes-bots":{"shape":"orb:12","image":img,"icon":"spark","emoji":"🦊"}}},
        {"name":"monitor","has_avatar":true,"ui_meta":{"hermes-bots":{"color":"green"}}},
        {"name":"sec-audit","has_avatar":false,"last_session":null,"worker_session":null,"canonical_session":null,"ui_meta":{"hermes-bots":{"shape":"  ","color":""}}},
        {"name":"temp-agent","has_avatar":true,"last_session":null,"worker_session":null,"canonical_session":null},
        {"name":"temp-agent","color":"red","last_session":null,"worker_session":null,"canonical_session":null},
        {"name":"test-model","avatar_mask":"orb:7","avatar_url":"https://x.test/a.png","color":"cyan","last_session":null,"worker_session":null,"canonical_session":null},
        {"name":"bad/name","has_avatar":true}
    ]});
    let map = parse_profile_appearances(&payload);
    let check = |k, mask, col, icon, emoji, url, has_avatar, kind| {
        let opt = |v: &str| (!v.is_empty()).then(|| v.to_owned());
        assert_eq!(
            map.get(k),
            Some(&AgentAppearance {
                avatar_mask: opt(mask),
                color: opt(col),
                icon: opt(icon),
                emoji: opt(emoji),
                avatar_url: opt(url),
                has_avatar,
                image_kind: opt(kind),
            })
        );
    };
    check(
        "default",
        "orb:30:inv",
        "#3b82f6",
        "",
        "",
        "",
        true,
        "photo",
    );
    check("fable", "orb:12", "", "spark", "🦊", img, false, "");
    check("monitor", "", "green", "", "", "", true, "");
    check(
        "test-model",
        "orb:7",
        "cyan",
        "",
        "",
        "https://x.test/a.png",
        false,
        "",
    );
    assert!(
        ["sec-audit", "temp-agent", "bad/name", "missing"]
            .into_iter()
            .all(|k| !map.contains_key(k))
    );
    assert!(parse_profile_appearances(&json!({})).is_empty());
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.roster(&payload);
    assert_eq!(
        c.agent_profiles(),
        ["default", "fable", "sec-audit", "test-model"]
    );
    assert!(c.roster_rows[0].orb_inverted && c.roster_rows[0].has_avatar);
}
