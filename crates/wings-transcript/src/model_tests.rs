//! Unit tests for [`crate::model`].
use super::*;
use wings_protocol::link_previews::{GitHubPrState, LinearIssueStateType};
fn sample_pr() -> GitHubPrPreview {
    GitHubPrPreview {
        owner: "acme".into(),
        repo: "widget".into(),
        number: 252,
        state: GitHubPrState::Merged,
        title: "Refine transcript rendering".into(),
        draft: false,
        merged: true,
        body_excerpt: "Adds native markdown blocks.".into(),
        head_ref: "feat/transcript".into(),
        base_ref: "main".into(),
        author: "alex".into(),
        updated_at: "2h ago".into(),
        additions: Some(120),
        deletions: Some(18),
        changed_files: Some(5),
        is_private: false,
        url: "https://github.com/acme/widget/pull/252".into(),
    }
}
fn sample_linear() -> LinearIssuePreview {
    LinearIssuePreview {
        workspace: "acme".into(),
        identifier: "ENG-418".into(),
        title: "Fix hover card clamping".into(),
        description_excerpt: "Clamp within viewport edges.".into(),
        state_name: "In Progress".into(),
        state_type: LinearIssueStateType::Started,
        state_color: String::new(),
        priority: 2,
        priority_label: "High".into(),
        assignee: "sam".into(),
        team_key: "ENG".into(),
        team_name: "Engineering".into(),
        project_name: "Portal".into(),
        labels: Vec::new(),
        updated_at: "1h ago".into(),
        url: "https://linear.app/acme/issue/ENG-418".into(),
    }
}
#[test]
fn state_toggles_tool_and_reasoning_and_tracks_hover() {
    let mut state = TranscriptState {
        messages: vec![TranscriptMessage {
            id: "m1".into(),
            role: MessageRole::Assistant,
            reasoning_summary: Some("Checked layout tokens.".into()),
            reasoning_expanded: false,
            tool_calls: vec![ToolCallItem {
                id: "t1".into(),
                name: "read_file".into(),
                title: "Read file".into(),
                expanded: false,
                ..Default::default()
            }],
            ..Default::default()
        }]
        .into(),
        ..Default::default()
    };
    let (pr, issue) = (sample_pr(), sample_linear());
    let (pp, lp) = (&mut state.pr_previews, &mut state.linear_previews);
    pp.insert("acme/widget#252".into(), pr.clone());
    lp.insert("acme/ENG-418".into(), issue.clone());
    assert!(state.apply_action(&TranscriptAction::ToggleTool("t1".into())));
    assert!(state.messages[0].tool_calls[0].expanded && state.toggle_tool("t1"));
    assert!(!state.messages[0].tool_calls[0].expanded && !state.toggle_tool("missing"));
    assert!(state.apply_action(&TranscriptAction::ToggleReasoning("m1".into())));
    assert!(state.messages[0].reasoning_expanded && state.toggle_reasoning("m1"));
    assert!(!state.messages[0].reasoning_expanded && !state.toggle_reasoning("missing"));
    let pr_url = "https://github.com/acme/widget/pull/252";
    assert!(state.apply_action(&TranscriptAction::HoverPr(pr_url.into())));
    assert_eq!(
        state.active_hover,
        LinkHoverState::GitHubPr(pr_url.into(), Some(pr))
    );
    assert!(!state.apply_action(&TranscriptAction::HoverPr(pr_url.into())));
    let lin_url = "https://linear.app/acme/issue/ENG-418/fix-hover";
    state.hover_linear(lin_url);
    assert_eq!(
        state.active_hover,
        LinkHoverState::LinearIssue(lin_url.into(), Some(issue))
    );
    assert!(state.apply_action(&TranscriptAction::ClearHover));
    assert_eq!(state.active_hover, LinkHoverState::None);
    assert!(!state.apply_action(&TranscriptAction::ClearHover));
    state.pr_loading.insert("acme/widget#99".into());
    assert!(state.is_pr_loading("https://github.com/acme/widget/pull/99"));
    assert!(!state.is_pr_loading("https://github.com/acme/widget/pull/100"));
}
#[test]
fn on_click_action_clones_handler_and_stops_propagation_before_dispatch() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    assert_eq!(Rc::strong_count(&handler), 1);
    let click = on_click_action(&handler, TranscriptAction::ScrollToBottom);
    assert_eq!(Rc::strong_count(&handler), 2);
    drop(click);
    assert_eq!(Rc::strong_count(&handler), 1);
    // `wings-transcript` omits `gpui/test-support`, so check the exact helper body directly.
    let src = include_str!("model.rs");
    let rest = &src[src.find("pub(crate) fn on_click_action(").expect("def")..];
    let body = &rest[..rest.find("\n}\n").expect("closing brace")];
    assert!(
        body.find("cx.stop_propagation();").unwrap()
            < body.find("handler(action.clone(), window, cx);").unwrap()
    );
}
#[test]
fn toggle_code_block_and_select_clarify_stay_bounded_and_prune_stale_entries() {
    fn get<'a>(s: &'a TranscriptState, k: &str) -> Option<&'a str> {
        s.clarify_selections.get(k).map(String::as_str)
    }
    let mut state = TranscriptState::default();
    for i in 0..(MAX_EXPANDED_CODE_BLOCKS + 5) {
        assert!(state.toggle_code_block(&format!("k{i:04}")));
    }
    assert_eq!(state.expanded_code_blocks.len(), MAX_EXPANDED_CODE_BLOCKS);
    assert!(!state.is_code_block_expanded("k0000"));
    assert!(state.is_code_block_expanded(&format!("k{:04}", MAX_EXPANDED_CODE_BLOCKS + 4)));
    // Newly toggled key stays present even when lexicographically smallest, then collapses cleanly.
    assert!(state.toggle_code_block("0000") && state.is_code_block_expanded("0000"));
    assert_eq!(state.expanded_code_blocks.len(), MAX_EXPANDED_CODE_BLOCKS);
    assert!(state.toggle_code_block("0000") && !state.is_code_block_expanded("0000"));
    // When messages are present, reaching the cap prunes stale session keys before active ones.
    state.messages.push(TranscriptMessage {
        id: "a_live".into(),
        clarify: Some(ClarifyCardModel {
            id: "a_clr".into(),
            ..Default::default()
        }),
        ..Default::default()
    });
    state.expanded_code_blocks.clear();
    state.expanded_code_blocks.insert("a_live:code:0".into());
    for i in 0..(MAX_EXPANDED_CODE_BLOCKS - 1) {
        state
            .expanded_code_blocks
            .insert(format!("z_old_{i:04}:code:0"));
    }
    assert!(state.toggle_code_block("a_live:code:1"));
    assert_eq!(state.expanded_code_blocks.len(), 2);
    assert!(state.is_code_block_expanded("a_live:code:0"));
    assert!(state.is_code_block_expanded("a_live:code:1"));
    // Same pruning and deterministic cap for clarify_selections; updates do not evict.
    state
        .clarify_selections
        .insert("a_clr".into(), "first".into());
    for i in 0..(MAX_CLARIFY_SELECTIONS - 1) {
        state
            .clarify_selections
            .insert(format!("z_clr_{i:04}"), "old".into());
    }
    assert!(!state.select_clarify("a_clr", "first") && state.select_clarify("a_clr", "second"));
    assert_eq!(state.clarify_selections.len(), MAX_CLARIFY_SELECTIONS);
    assert!(state.select_clarify("b_clr", "yes") && state.clarify_selections.len() == 2);
    assert_eq!(
        (get(&state, "a_clr"), get(&state, "b_clr")),
        (Some("second"), Some("yes"))
    );
    let mut empty_msgs = TranscriptState::default();
    for i in 0..(MAX_CLARIFY_SELECTIONS + 5) {
        assert!(empty_msgs.select_clarify(&format!("c{i:04}"), "v"));
    }
    assert_eq!(empty_msgs.clarify_selections.len(), MAX_CLARIFY_SELECTIONS);
    assert!(!empty_msgs.clarify_selections.contains_key("c0000"));
    assert!(empty_msgs.select_clarify("0000", "v") && get(&empty_msgs, "0000") == Some("v"));
    assert_eq!(empty_msgs.clarify_selections.len(), MAX_CLARIFY_SELECTIONS);
    // Structured batch entries share the same cap, in-place non-evicting update, and stale prune.
    let (p1, p2) = (
        encode_clarify_pick("q1", "a", false),
        encode_clarify_pick("q2", "b", true),
    );
    let mut cap = TranscriptState::default();
    let mut lm = TranscriptMessage {
        id: "live".into(),
        ..Default::default()
    };
    lm.clarify = Some(ClarifyCardModel {
        id: "b1".into(),
        ..Default::default()
    });
    cap.messages.push(lm);
    assert!(cap.select_clarify("b1", &p1));
    for i in 0..(MAX_CLARIFY_SELECTIONS - 1) {
        assert!(cap.select_clarify(&format!("z{i:04}"), &p1));
    }
    assert!(
        cap.select_clarify("b1", &p2) && cap.clarify_selections.len() == MAX_CLARIFY_SELECTIONS
    );
    assert!(cap.select_clarify("new", &p1) && cap.clarify_selections.len() == 2);
    assert!(get(&cap, "b1").is_some() && get(&cap, "new").is_some());
    let mut ecap = TranscriptState::default();
    for i in 0..(MAX_CLARIFY_SELECTIONS + 5) {
        assert!(ecap.select_clarify(&format!("b{i:04}"), &p1));
    }
    assert_eq!(ecap.clarify_selections.len(), MAX_CLARIFY_SELECTIONS);
    assert!(!ecap.clarify_selections.contains_key("b0000"));
    assert!(ecap.select_clarify("0000", &p1) && get(&ecap, "0000").is_some());
}
#[test]
fn bubble_order_hover_suppresses_clear_and_unmounted_sources_prune() {
    use crate::hover::{
        ChipBoundsMap, HoverSource, begin_render, bind_hover, chip_source_key, finish_render,
    };
    use crate::view::{render_transcript, render_transcript_with_bounds};
    use gpui::{Bounds, ElementId, IntoElement, SharedString, point, px, size};
    use wings_ui::Theme;
    let map = ChipBoundsMap::new();
    assert!(map.tracks_bounds());
    let (u1, u2) = (
        "https://github.com/acme/widget/pull/1",
        "https://github.com/acme/widget/pull/2",
    );
    let lin = "https://linear.app/acme/issue/ENG-7/title";
    let c1_id = chip_source_key(&ElementId::Name(SharedString::from("m1-i1")));
    let c2_id = chip_source_key(&ElementId::Name(SharedString::from("m1-i3")));
    assert!(c1_id != c2_id && c1_id != "github-pr-hover-card");
    let c1 = HoverSource::chip(c1_id, u1, Some("acme/widget#1"));
    let c2 = HoverSource::chip(c2_id, u2, Some("acme/widget#2"));
    let card = HoverSource::Card("github-pr-hover-card");
    let (a1, a2) = (
        TranscriptAction::HoverPr(u1.into()),
        TranscriptAction::HoverPr(u2.into()),
    );
    let (clr, none) = (Some(TranscriptAction::ClearHover), LinkHoverState::None);
    let mut st = TranscriptState::default();
    let step = |st: &mut TranscriptState, e, s: &HoverSource, a: &TranscriptAction| {
        let out = map.transition_hover(e, s, a);
        if let Some(act) = &out {
            st.apply_action(act);
        }
        out
    };
    let gh = |u: &str| LinkHoverState::GitHubPr(u.into(), None);
    // Enter chip 1, then reverse-paint bubble transition: HoverPr(2) before leave(1).
    assert_eq!(step(&mut st, true, &c1, &a1), Some(a1.clone()));
    assert_eq!(step(&mut st, true, &c2, &a2), Some(a2.clone()));
    assert!(step(&mut st, false, &c1, &a1).is_none() && st.active_hover == gh(u2));
    // Bubble transition chip 2 -> hover card suppresses ClearHover; leaving card clears.
    assert_eq!(step(&mut st, true, &card, &a2), Some(a2.clone()));
    assert!(step(&mut st, false, &c2, &a2).is_none() && st.active_hover == gh(u2));
    assert!(step(&mut st, false, &card, &a2) == clr && st.active_hover == none);
    // Linear duplicate chips also resolve pinned occurrences via get_linear and retain pin
    // while active hover stays mounted during the hide-grace window, clearing once inactive.
    let mask = Bounds::new(point(px(0.0), px(0.0)), size(px(800.0), px(600.0)));
    let l1_b = Bounds::new(point(px(10.0), px(40.0)), size(px(64.0), px(19.0)));
    let l2_b = Bounds::new(point(px(10.0), px(200.0)), size(px(64.0), px(19.0)));
    map.record_chip("chip:l1", lin, Some("acme/ENG-7"), l1_b, mask);
    map.record_chip("chip:l2", lin, Some("acme/ENG-7"), l2_b, mask);
    let l1 = HoverSource::chip("chip:l1".into(), lin, Some("acme/ENG-7"));
    let la = TranscriptAction::HoverLinear(lin.into());
    let noop: ActionHandler = Rc::new(|_, _, _| {});
    assert!(map.transition_hover(true, &l1, &la) == Some(la.clone()));
    assert!(map.get_linear("acme/ENG-7") == Some(l1_b));
    assert_eq!(map.transition_hover(false, &l1, &la), clr);
    for (keep, want) in [(true, l1_b), (false, l2_b)] {
        assert!(begin_render(Some(&map)).is_none());
        let _ = bind_hover(l1.clone(), Some(&map), &noop, la.clone());
        finish_render(Some(&map), keep);
        assert_eq!(map.get_linear("acme/ENG-7"), Some(want));
    }
    // Unmounted card (e.g. Escape) is pruned on next render so future leaves still clear.
    assert_eq!(map.transition_hover(true, &card, &a2), Some(a2.clone()));
    assert!(begin_render(Some(&map)).is_none());
    let _ = bind_hover(c1.clone(), Some(&map), &noop, a1.clone());
    finish_render(Some(&map), false);
    assert_eq!(map.transition_hover(true, &c2, &a2), Some(a2.clone()));
    assert_eq!(map.transition_hover(false, &c2, &a2), clr);
    // Card -> chip1 forward order clears then enters chip1; leaving chip1 clears.
    assert_eq!(step(&mut st, true, &card, &a2), Some(a2.clone()));
    assert_eq!(step(&mut st, false, &card, &a2), clr);
    assert!(step(&mut st, true, &c1, &a1) == Some(a1.clone()) && st.active_hover == gh(u1));
    assert!(step(&mut st, false, &c1, &a1) == clr && st.active_hover == none);
    // Direct record clears stale pinned chip for the updated key.
    let explicit = Bounds::new(point(px(5.0), px(5.0)), size(px(30.0), px(16.0)));
    assert_eq!(map.transition_hover(true, &l1, &la), Some(la));
    map.record("acme/ENG-7", explicit);
    let alt = "https://linear.app/acme/issue/ENG-7/other";
    assert!(
        (map.get_linear("acme/ENG-7"), map.get_linear(alt)) == (Some(explicit), Some(explicit))
    );
    // Hover-only fallback (when bounds_sink is None) skips bounds tracking but suppresses bubble clear.
    let local = begin_render(None).expect("hover-only tracker");
    assert!(!local.tracks_bounds() && local.transition_hover(true, &c2, &a2) == Some(a2));
    assert!(local.transition_hover(false, &c1, &a1).is_none());
    assert_eq!(local.transition_hover(false, &c2, &a1), clr);
    // Smoke-check transcript rendering both with and without an external ChipBoundsMap.
    let theme = Theme::dark();
    st.messages.push(TranscriptMessage {
        id: "m1".into(),
        content: format!("Compare {u1} and {u1}"),
        ..Default::default()
    });
    st.hover_pr(u1);
    let _ = render_transcript(&st, &theme, |_, _, _| {}).into_any_element();
    let _ = render_transcript_with_bounds(&st, Some(&map), &theme, |_, _, _| {}).into_any_element();
}

#[test]
fn live_reasoning_can_manually_collapse_when_expanded_by_default() {
    let mut state = TranscriptState {
        reasoning_collapsed_by_default: false,
        messages: vec![TranscriptMessage {
            id: "live-1".into(),
            role: MessageRole::Assistant,
            streaming: true,
            reasoning_summary: Some("Working through options".into()),
            ..Default::default()
        }]
        .into(),
        ..Default::default()
    };
    let fp = |s: &TranscriptState| crate::windowing::compute_fingerprints(s, &[], &[0.0], 0)[0];
    assert!(state.is_reasoning_expanded(&state.messages[0], true));
    let before = fp(&state);
    assert!(state.toggle_reasoning("live-1"));
    assert_eq!(state.reasoning_overrides.get("live-1"), Some(&false));
    assert!(!state.is_reasoning_expanded(&state.messages[0], true));
    assert_ne!(fp(&state), before);
    assert!(state.toggle_reasoning("live-1"));
    assert_eq!(state.reasoning_overrides.get("live-1"), Some(&true));
    assert!(state.is_reasoning_expanded(&state.messages[0], true));
    assert_eq!(fp(&state), before);
}
