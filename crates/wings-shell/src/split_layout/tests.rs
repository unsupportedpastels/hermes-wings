use super::*;

const AREA: Area = Area::new(0.0, 0.0, 1600.0, 900.0);
const END: Place = Place::END;

fn chat(id: &str) -> Tab {
    Tab::chat(id)
}

fn tab(name: &str) -> Tab {
    if name == "*" { Tab::Main } else { chat(name) }
}

fn before(name: &str) -> Place {
    Place::Strip {
        before: Some(tab(name)),
    }
}

fn number(value: f64) -> String {
    let text = format!("{value:.4}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn show_node(node: &Node) -> String {
    match node {
        Node::Pane(pane) => {
            let tabs = pane.tabs().iter().map(|t| {
                let name = match t {
                    Tab::Main => "*",
                    Tab::Chat(id) => id,
                };
                format!("{name}{}", if t == pane.active() { "!" } else { "" })
            });
            format!("[{}]", tabs.collect::<Vec<_>>().join(" "))
        }
        Node::Split(split) => {
            let sum: f64 = split.weights().iter().sum();
            let children = split.children().iter().zip(split.weights());
            let parts = children.map(|(c, w)| number(w / sum) + &show_node(c));
            let name = match split.axis() {
                Axis::Row => "row",
                Axis::Column => "column",
            };
            format!("{name}({})", parts.collect::<Vec<_>>().join(" "))
        }
    }
}

/// The splits as text, such as `row(0.5[*!] 0.5[a b!])`; `!` marks the tab in front.
fn show(layout: &SplitLayout) -> String {
    show_node(layout.root())
}

fn pane_at(layout: &SplitLayout, index: usize) -> PaneId {
    layout.panes()[index].id()
}

fn seams(layout: &SplitLayout) -> Vec<Seam> {
    layout.arrange(AREA, AREA.width).seams
}

fn widths(layout: &SplitLayout, area: Area, window: f64) -> Vec<f64> {
    let panes = layout.arrange(area, window).panes;
    panes.iter().map(|(_, a)| a.width.round()).collect()
}

/// `[*]`, `[a]` and `[b]` side by side, each opened to the right of the one before.
fn three() -> SplitLayout {
    let mut layout = SplitLayout::new(Some("m".into()));
    layout.open("a", None, Place::Edge(Edge::Right));
    layout.open("b", None, Place::Edge(Edge::Right));
    layout
}

fn split_ids(node: &Node, out: &mut Vec<(SplitId, usize)>) {
    if let Node::Split(split) = node {
        out.push((split.id(), split.children().len()));
        split.children().iter().for_each(|c| split_ids(c, out));
    }
}

fn replay(layout: &mut SplitLayout, action: &str) {
    let words: Vec<&str> = action.split(' ').collect();
    let index = |at: usize| words[at].parse::<usize>().expect("a number");
    match words[0] {
        "open" => {
            let place = match words[3] {
                "end" => END,
                "before" => before(words[4]),
                "left" => Place::Edge(Edge::Left),
                "right" => Place::Edge(Edge::Right),
                "top" => Place::Edge(Edge::Top),
                _ => Place::Edge(Edge::Bottom),
            };
            let pane = pane_at(layout, index(2));
            layout.open(words[1], Some(pane), place);
        }
        "select" => assert!(layout.select(&tab(words[1]))),
        "close" => _ = layout.close(&tab(words[1])),
        "pane" => assert!(layout.close_pane(pane_at(layout, index(1)))),
        "reopen" => _ = layout.reopen(),
        "size" => {
            let mut ids = Vec::new();
            split_ids(layout.root(), &mut ids);
            let (id, count) = ids[index(1)];
            let weights: Vec<f64> = (0..count).map(|i| index(i + 2) as f64).collect();
            layout.root.set_weights(id, &weights);
        }
        "replace" => {
            assert!(layout.select(&tab(words[1])));
            layout.show_in_place(words[2], words[3] == "keep");
        }
        other => panic!("unknown action {other}"),
    }
}

/// Whether two layouts written as text are equal, with sizes compared as numbers: the recorded
/// text and this one round the last digit differently.
fn same(got: &str, expected: &str) -> bool {
    let is_size = |c: char| c.is_ascii_digit() || c == '.';
    let sizes = |text: &str| {
        let words: Vec<f64> = text
            .split(|c| !is_size(c))
            .filter_map(|word| word.parse().ok())
            .collect();
        words
    };
    let shape = |text: &str| text.replace(is_size, "");
    let (a, b) = (sizes(got), sizes(expected));
    let close = a.iter().zip(&b).all(|(a, b)| (a - b).abs() < 0.0002);
    shape(got) == shape(expected) && a.len() == b.len() && close
}

/// Every action of 40 recorded sequences gives what Hermes Desktop's layout code gives: the
/// same panes, tab order, front tabs, sizes, main chat and order of open chats.
#[test]
fn same_results_as_hermes_desktop() {
    let mut layout = SplitLayout::default();
    let (mut actions, mut wrong) = (0, Vec::new());
    let mut lines = include_str!("main_rules.txt").lines().enumerate();
    while let Some((at, line)) = lines.next() {
        let Some((action, expected)) = line.split_once(" => ") else {
            layout = SplitLayout::new(Some("m".into()));
            continue;
        };
        replay(&mut layout, action);
        actions += 1;
        let open: Vec<&str> = layout.open.iter().map(|open| open.id.as_str()).collect();
        let main = layout.main_chat().unwrap_or("-");
        let got = format!("{} main={main} open={}", show(&layout), open.join(","));
        if !same(&got, expected) {
            wrong.push(format!("line {}: {line}\n  got {got}", at + 1));
            // What follows depends on this action, so go on with the next sequence.
            lines.by_ref().find(|(_, line)| *line == "new");
            layout = SplitLayout::new(Some("m".into()));
            continue;
        }
        // A saved layout comes back the same after every action.
        let restored = SplitLayout::restore(&layout.save(), |_| true).expect("a saved layout");
        assert_eq!(show(&restored), show(&layout), "line {}", at + 1);
        assert_eq!(restored.open, layout.open, "line {}", at + 1);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert_eq!(actions, 636);
}

#[test]
fn a_new_window_has_one_pane() {
    let layout = SplitLayout::default();
    assert_eq!(show(&layout), "[*!]");
    assert!(!layout.is_split() && layout.on_screen().is_empty());
    assert_eq!(
        (layout.main_chat(), layout.focused_tab()),
        (None, &Tab::Main)
    );
    assert_eq!(layout.focused_pane(), pane_at(&layout, 0));
}

#[test]
fn opens_on_each_side_and_focuses_the_new_chat() {
    for (edge, expected) in [
        (Edge::Right, "row(0.5[*!] 0.5[a!])"),
        (Edge::Left, "row(0.5[a!] 0.5[*!])"),
        (Edge::Bottom, "column(0.5[*!] 0.5[a!])"),
        (Edge::Top, "column(0.5[a!] 0.5[*!])"),
    ] {
        let mut layout = SplitLayout::new(Some("m".into()));
        assert_eq!(layout.open("a", None, Place::Edge(edge)), Opened::Added);
        assert_eq!(show(&layout), expected);
        assert_eq!(layout.focused_tab(), &chat("a"));
        assert_eq!(Some(layout.focused_pane()), layout.pane_of("a"));
    }
}

#[test]
fn a_chat_is_never_open_twice() {
    let mut layout = three();
    assert_eq!(
        layout.open("m", None, Place::Edge(Edge::Top)),
        Opened::InMain
    );
    let main = pane_at(&layout, 0);
    assert_eq!(layout.open("b", Some(main), END), Opened::Moved);
    assert_eq!(show(&layout), "row(0.6667[* b!] 0.3333[a!])");
    assert_eq!(layout.focused_pane(), main);
    assert_eq!(layout.set_main_chat(Some("a")), chat("a"));
    assert_eq!(layout.show_in_place("m", false), Tab::Main);
    assert_eq!(layout.main_chat(), Some("m"));
}

#[test]
fn dropping_a_tab_where_it_is_changes_nothing() {
    let mut layout = three();
    let (saved, last) = (show(&layout), pane_at(&layout, 2));
    layout.open("b", Some(last), Place::Edge(Edge::Right));
    let middle = pane_at(&layout, 1);
    layout.open("b", Some(middle), Place::Edge(Edge::Right));
    assert_eq!(show(&layout), saved);
    assert_eq!(pane_at(&layout, 2), last);
}

#[test]
fn a_missing_pane_falls_back_to_the_focused_one() {
    let mut layout = three();
    let gone = pane_at(&layout, 2);
    layout.close(&chat("b"));
    assert!(!layout.focus(gone) && !layout.close_pane(gone));
    layout.focus(layout.pane_of("a").expect("a"));
    layout.open("c", Some(gone), END);
    assert_eq!(show(&layout), "row(0.6667[*!] 0.3333[a c!])");
}

#[test]
fn the_main_chat_stays_but_a_new_chat_and_a_bot_can_move() {
    let mut layout = three();
    let last = pane_at(&layout, 2);
    assert!(!layout.move_blank_main(last, END));
    assert!(layout.move_main_chat(last, Place::Edge(Edge::Bottom)));
    assert_eq!(layout.main_chat(), Some("a"));
    assert_eq!(
        show(&layout),
        "row(0.6667[*!] 0.3333column(0.5[b!] 0.5[m!]))"
    );
    assert_eq!(layout.focused_tab(), &chat("m"));

    let mut alone = SplitLayout::new(Some("m".into()));
    let pane = pane_at(&alone, 0);
    assert!(alone.move_main_chat(pane, Place::Edge(Edge::Right)));
    assert_eq!(
        (show(&alone).as_str(), alone.main_chat()),
        ("row(0.5[*!] 0.5[m!])", None)
    );
    let right = pane_at(&alone, 1);
    assert!(alone.move_blank_main(right, END));
    assert_eq!(show(&alone), "[m *!]");
    assert!(!alone.move_main_chat(right, END));
}

#[test]
fn closing_gives_the_space_back_and_moves_the_focus() {
    let mut layout = three();
    assert_eq!(layout.close(&chat("a")), Closed::Removed);
    assert_eq!(show(&layout), "row(0.6667[*!] 0.3333[b!])");
    assert_eq!(layout.focused_tab(), &chat("b"));
    assert_eq!(layout.close(&chat("b")), Closed::Removed);
    assert_eq!(
        (show(&layout).as_str(), layout.focused_tab()),
        ("[*!]", &Tab::Main)
    );
    assert_eq!(layout.close(&chat("b")), Closed::Nothing);
}

#[test]
fn the_main_tab_never_goes_away() {
    let mut layout = three();
    assert_eq!(layout.close(&Tab::Main), Closed::MainNow("a".into()));
    assert_eq!(layout.close(&Tab::Main), Closed::MainNow("b".into()));
    assert_eq!(layout.close(&Tab::Main), Closed::MainBlank);
    assert_eq!(layout.close(&Tab::Main), Closed::Nothing);
    assert_eq!(show(&layout), "[*!]");
    assert!(!layout.close_pane(pane_at(&layout, 0)));
}

#[test]
fn closing_a_just_opened_tab_returns_to_where_it_was_opened() {
    let mut layout = SplitLayout::new(Some("m".into()));
    let pane = pane_at(&layout, 0);
    layout.open("a", None, END);
    layout.open("b", None, END);
    layout.select(&Tab::Main);
    layout.open("c", Some(pane), before("a"));
    assert_eq!(show(&layout), "[* c! a b]");
    layout.close(&chat("c"));
    assert_eq!(show(&layout), "[*! a b]");
    // Without that history, the tab that fills the slot comes to the front.
    layout.select(&chat("a"));
    layout.close(&chat("a"));
    assert_eq!(show(&layout), "[* b!]");
}

#[test]
fn reopening_restores_place_and_size_newest_first() {
    let mut layout = SplitLayout::new(Some("m".into()));
    layout.open("a", None, Place::Edge(Edge::Right));
    assert!(layout.move_seam(&seams(&layout)[0], 400.0, AREA, AREA.width));
    assert_eq!(show(&layout), "row(0.75[*!] 0.25[a!])");
    let main = pane_at(&layout, 0);
    layout.open("b", Some(main), END);
    layout.close(&chat("a"));
    layout.close(&chat("b"));
    assert_eq!(layout.reopen().as_deref(), Some("b"));
    assert_eq!(show(&layout), "[* b!]");
    layout.close(&chat("b"));
    layout.open("b", None, END);
    // `b` is open again, so the next one is reopened.
    assert_eq!(layout.reopen().as_deref(), Some("a"));
    assert_eq!(show(&layout), "row(0.75[* b!] 0.25[a!])");
    assert_eq!(layout.reopen(), None);
}

#[test]
fn remembered_closed_chats_are_limited() {
    let mut layout = SplitLayout::default();
    for at in 0..400 {
        let id = format!("c{at}");
        layout.open(&id, None, Place::Edge(Edge::Right));
        layout.close(&chat(&id));
    }
    assert_eq!(
        (layout.closed.len(), layout.shares.len()),
        (MAX_CLOSED, MAX_SHARES)
    );
    assert_eq!(layout.reopen().as_deref(), Some("c399"));
    assert!(SplitLayout::restore(&layout.save(), |_| true).is_some());
}

#[test]
fn closing_a_pane_keeps_its_tabs() {
    let mut layout = three();
    let last = pane_at(&layout, 2);
    layout.open("c", Some(last), END);
    assert!(layout.close_pane(last));
    assert_eq!(show(&layout), "row(0.6667[*! b c] 0.3333[a!])");
    assert_eq!(layout.focused_tab(), &Tab::Main);
    // Closing the main pane moves the main tab first in the other strip.
    assert!(layout.close_pane(pane_at(&layout, 0)));
    assert_eq!(show(&layout), "[* b c a!]");
    assert!(!layout.is_split());
}

#[test]
fn focus_follows_presses_tabs_and_lost_panes() {
    let mut layout = three();
    let (main, a) = (pane_at(&layout, 0), pane_at(&layout, 1));
    assert!(layout.focus(main));
    assert_eq!(layout.focused_tab(), &Tab::Main);
    assert!(layout.show("a"));
    assert_eq!(
        (layout.focused_pane(), layout.focused_tab()),
        (a, &chat("a"))
    );
    assert!(!layout.show("nowhere") && layout.focused_pane() == a);
    // The focused chat keeps the focus when it moves to another pane.
    layout.open("a", Some(main), END);
    assert_eq!(layout.focused_pane(), main);
    // A closed pane hands the focus to the main one.
    layout.show("b");
    layout.close(&chat("b"));
    assert_eq!(layout.focused_pane(), main);
}

#[test]
fn tab_shortcuts_try_the_pointer_then_the_focus_then_the_main_pane() {
    let mut layout = three();
    let (main, a, b) = (
        pane_at(&layout, 0),
        pane_at(&layout, 1),
        pane_at(&layout, 2),
    );
    assert_eq!(layout.cycle(None, true), None);
    layout.open("c", Some(main), END);
    layout.open("d", Some(a), END);
    layout.focus(b);
    // The focused pane has one tab, so the main pane answers.
    assert_eq!(layout.cycle(None, true), Some(Tab::Main));
    assert_eq!(layout.cycle(None, false), Some(chat("c")));
    assert_eq!(layout.select_nth(Some(a), 1), Some(chat("a")));
    assert_eq!(layout.select_nth(Some(b), 1), Some(Tab::Main));
    assert_eq!(layout.select_nth(None, 3), None);
    assert_eq!(layout.select_nth(None, 0), None);
    assert_eq!(layout.focused_pane(), b);
    // Closing works on a pane with a single tab too.
    assert_eq!(layout.close_front(Some(a)), Closed::Removed);
    assert_eq!(layout.close_front(None), Closed::Removed);
    assert_eq!(show(&layout), "row(0.6667[*! c] 0.3333[d!])");
}

#[test]
fn a_sidebar_click_replaces_the_focused_split_unless_it_must_stay() {
    let mut layout = three();
    layout.show("a");
    let pane = layout.focused_pane();
    assert_eq!(layout.show_in_place("c", false), chat("c"));
    assert_eq!(show(&layout), "row(0.5[*!] 0.25[c!] 0.25[b!])");
    assert_eq!(layout.focused_pane(), pane);
    assert_eq!(layout.show_in_place("d", true), chat("d"));
    assert_eq!(show(&layout), "row(0.5[*!] 0.25[d! c] 0.25[b!])");
    // Replacing is not closing.
    assert_eq!(layout.reopen(), None);
    layout.select(&Tab::Main);
    assert_eq!(layout.show_in_place("e", false), Tab::Main);
    assert_eq!(layout.main_chat(), Some("e"));
    // One strip without splits uses the main tab.
    let mut single = SplitLayout::new(Some("m".into()));
    single.open("a", None, END);
    assert_eq!(single.show_in_place("c", false), Tab::Main);
    assert_eq!(
        (show(&single).as_str(), single.main_chat()),
        ("[*! a]", Some("c"))
    );
}

#[test]
fn a_chat_deleted_elsewhere_disappears_for_good() {
    let mut layout = three();
    assert!(layout.forget("b") && !layout.forget("b"));
    assert_eq!(show(&layout), "row(0.6667[*!] 0.3333[a!])");
    assert_eq!(layout.reopen(), None);
    layout.close(&chat("a"));
    // Deleted after it was closed: it does not come back either.
    layout.forget("a");
    assert_eq!(layout.reopen(), None);
    // The main tab becomes a new chat; other chats stay where they are.
    let mut layout = three();
    assert!(layout.forget("m"));
    assert_eq!((layout.main_chat(), layout.panes().len()), (None, 3));
}

#[test]
fn a_chat_that_changes_its_id_keeps_its_place() {
    let mut layout = three();
    let shown = show(&layout);
    assert!(layout.rename("a", "a2") && !layout.rename("a", "a3"));
    assert_eq!(show(&layout), shown.replace("a!", "a2!"));
    assert!(layout.rename("b", "b2"));
    assert_eq!(layout.focused_tab(), &chat("b2"));
    assert!(layout.rename("m", "m2"));
    assert_eq!(layout.main_chat(), Some("m2"));
    // The new id is open already: one tab is left.
    assert!(layout.rename("a2", "b2"));
    assert_eq!(show(&layout), "row(0.6667[*!] 0.3333[b2!])");
    assert!(layout.rename("m2", "b2"));
    assert_eq!(
        (show(&layout).as_str(), layout.main_chat()),
        ("[*!]", Some("b2"))
    );
    // A closed chat is reopened under its new id.
    let mut layout = three();
    layout.close(&chat("b"));
    layout.rename("b", "b2");
    assert_eq!(layout.reopen().as_deref(), Some("b2"));
}

#[test]
fn corners_belong_to_the_top_panes() {
    let mut layout = three();
    let last = pane_at(&layout, 2);
    layout.open("c", Some(last), Place::Edge(Edge::Bottom));
    assert_eq!(layout.corners(), (pane_at(&layout, 0), last));
    assert_eq!(layout.on_screen(), ["m", "a", "b", "c"]);
}

#[test]
fn panes_and_seams_fill_the_area() {
    let mut layout = three();
    let last = pane_at(&layout, 2);
    layout.open("c", Some(last), Place::Edge(Edge::Bottom));
    let area = Area::new(100.0, 40.0, 1600.0, 900.0);
    let out = layout.arrange(area, 1700.0);
    let areas: Vec<Area> = out.panes.iter().map(|(_, a)| *a).collect();
    assert_eq!(
        areas,
        [
            Area::new(100.0, 40.0, 800.0, 900.0),
            Area::new(900.0, 40.0, 400.0, 900.0),
            Area::new(1300.0, 40.0, 400.0, 450.0),
            Area::new(1300.0, 490.0, 400.0, 450.0),
        ]
    );
    let lines: Vec<Area> = out.seams.iter().map(|s| s.line).collect();
    assert_eq!(
        lines,
        [
            Area::new(900.0, 40.0, 0.0, 900.0),
            Area::new(1300.0, 40.0, 0.0, 900.0),
            Area::new(1300.0, 490.0, 400.0, 0.0),
        ]
    );
}

#[test]
fn chats_keep_their_smallest_width_until_nothing_fits() {
    let layout = three();
    // Half, a quarter and a quarter would leave 250 for `a` and `b`.
    let area = Area::new(0.0, 0.0, 1000.0, 600.0);
    assert_eq!(widths(&layout, area, 1000.0), [360.0, 320.0, 320.0]);
    assert_eq!(layout.min_width(1000.0), 860.0);
    // Below that they all shrink alike and still fill the area.
    let small = Area::new(0.0, 0.0, 430.0, 600.0);
    assert_eq!(widths(&layout, small, 1000.0), [110.0, 160.0, 160.0]);
    // Weights are untouched, so a wider window brings the sizes back.
    assert_eq!(widths(&layout, AREA, 1600.0), [800.0, 400.0, 400.0]);
    for area in [Area::default(), Area::new(0.0, 0.0, 1.0, 1.0)] {
        let panes = layout.arrange(area, 1600.0).panes;
        assert!(
            panes
                .iter()
                .all(|(_, a)| a.width.is_finite() && a.width >= 0.0)
        );
    }
}

#[test]
fn a_stack_needs_the_width_of_its_widest_tab() {
    let mut layout = SplitLayout::default();
    assert_eq!(layout.min_width(1000.0), 220.0);
    layout.open("a", None, END);
    assert_eq!(layout.min_width(1000.0), 320.0);
    layout.open("b", None, Place::Edge(Edge::Bottom));
    assert_eq!(layout.min_width(1000.0), 320.0);
    layout.open("c", None, Place::Edge(Edge::Right));
    assert_eq!(layout.min_width(1000.0), 640.0);
}

#[test]
fn a_seam_takes_from_the_next_pane_and_then_the_ones_behind() {
    let start = three();
    let seam = seams(&start)[0];
    let moved = |shift: f64| {
        let mut layout = start.clone();
        layout.move_seam(&seam, shift, AREA, AREA.width);
        widths(&layout, AREA, AREA.width)
    };
    assert_eq!(moved(50.0), [850.0, 350.0, 400.0]);
    assert_eq!(moved(130.0), [930.0, 320.0, 350.0]);
    assert_eq!(moved(5000.0), [960.0, 320.0, 320.0]);
    assert_eq!(moved(-100.0), [700.0, 500.0, 400.0]);
    assert_eq!(moved(-5000.0), [352.0, 848.0, 400.0]);
    assert_eq!(moved(f64::NAN), [800.0, 400.0, 400.0]);
}

#[test]
fn a_nested_seam_uses_its_own_space_and_the_floor() {
    let mut layout = three();
    let last = pane_at(&layout, 2);
    layout.open("c", Some(last), Place::Edge(Edge::Bottom));
    let seam = seams(&layout)[2];
    assert_eq!(seam.axis, Axis::Column);
    assert!(layout.move_seam(&seam, 1000.0, AREA, AREA.width));
    let heights = |l: &SplitLayout| {
        let panes = l.arrange(AREA, AREA.width).panes;
        panes[2..]
            .iter()
            .map(|(_, a)| a.height.round())
            .collect::<Vec<_>>()
    };
    assert_eq!(heights(&layout), [820.0, PANE_FLOOR]);
    assert!(!layout.move_seam(&seam, 1.0, AREA, AREA.width));
    layout.reset_seam(&seam);
    assert_eq!(heights(&layout), [450.0, 450.0]);
    // A seam of a split that is gone does nothing.
    layout.close(&chat("c"));
    assert!(!layout.move_seam(&seam, 10.0, AREA, AREA.width));
}

#[test]
fn seam_keys_step_and_go_to_the_limits() {
    let mut layout = SplitLayout::default();
    layout.open("a", None, Place::Edge(Edge::Right));
    let seam = seams(&layout)[0];
    for (key, expected) in [
        (SeamKey::Forward { large: false }, [816.0, 784.0]),
        (SeamKey::Back { large: true }, [752.0, 848.0]),
        (SeamKey::End, [1280.0, 320.0]),
        (SeamKey::Home, [352.0, 1248.0]),
    ] {
        assert!(layout.key_seam(&seam, key, AREA, AREA.width));
        assert_eq!(widths(&layout, AREA, AREA.width), expected);
    }
    assert!(!layout.key_seam(&seam, SeamKey::Home, AREA, AREA.width));
}

#[test]
fn saving_keeps_everything_a_restart_needs() {
    let mut layout = three();
    layout.move_seam(&seams(&layout)[1], 33.3, AREA, AREA.width);
    let main = pane_at(&layout, 0);
    layout.open("odd id=%/\u{e9}\n*", Some(main), END);
    layout.close(&chat("b"));
    let text = layout.save();
    let mut back = SplitLayout::restore(&text, |_| true).expect("a layout");
    assert_eq!(back.root().panes().len(), layout.root().panes().len());
    assert_eq!((show(&back), back.save()), (show(&layout), text));
    assert_eq!(
        (back.main_chat(), back.focused_tab()),
        (Some("m"), back.panes()[0].active())
    );
    // `b` gets the size it had.
    layout.reopen();
    back.show("a");
    back.open("b", None, Place::Edge(Edge::Right));
    assert_eq!(
        widths(&back, AREA, AREA.width),
        widths(&layout, AREA, AREA.width)
    );
}

#[test]
fn restoring_leaves_out_chats_that_are_gone() {
    let text = three().save();
    let layout = SplitLayout::restore(&text, |id| id != "a").expect("a layout");
    assert_eq!(show(&layout), "row(0.6667[*!] 0.3333[b!])");
    let layout = SplitLayout::restore(&text, |id| id == "b").expect("a layout");
    assert_eq!((layout.main_chat(), layout.on_screen()), (None, vec!["b"]));
    let layout = SplitLayout::restore(&text, |_| false).expect("a layout");
    assert_eq!((show(&layout).as_str(), layout.main_chat()), ("[*!]", None));
}

#[test]
fn restoring_the_main_chat_drops_a_second_tab_for_it() {
    let text = three().save().replace("main =m", "main =a");
    let layout = SplitLayout::restore(&text, |_| true).expect("a layout");
    assert_eq!(show(&layout), "row(0.6667[*!] 0.3333[b!])");
    assert_eq!(layout.main_chat(), Some("a"));
}

#[test]
fn damaged_or_other_text_gives_no_layout() {
    let good = three().save();
    assert!(SplitLayout::restore(&good, |_| true).is_some());
    let broken = |text: &str| SplitLayout::restore(text, |_| true).is_none();
    // Cut off after any line.
    let lines: Vec<&str> = good.lines().collect();
    for count in 0..lines.len() {
        assert!(broken(&lines[..count].join("\n")), "{count} lines");
    }
    for (from, to) in [
        ("wings-splits 1", "wings-splits 2"),
        ("wings-splits 1", "{\"type\":\"split\"}"),
        ("main =m", "main m"),
        ("main =m", "main =%zz"),
        ("row 3", "row 0"),
        ("row 3", "row 2"),
        ("row 3", "row 4"),
        ("row 3 0.5", "row 3 -1"),
        ("row 3 0.5", "row 3 NaN"),
        ("row 3 0.5", "row 3 inf"),
        ("row 3 0.5", "row 3 1e300"),
        ("row 3 0.5", "row 3 1e-300"),
        ("tabs 0 *", "tabs 0 =z"),
        ("tabs 0 *", "tabs 1 *"),
        ("tabs 0 *", "tabs 0"),
        ("tabs 0 =a", "tabs 0 =b"),
        ("tabs 0 =a", "tabs 0 ="),
        ("chat =a", "chat =z"),
        ("chat =a", "chat =b"),
        ("* right", "* sideways"),
        ("* right", "* right now"),
        ("end", "share =a 1.5 -\nend"),
    ] {
        assert!(good.contains(from), "{from}");
        assert!(broken(&good.replacen(from, to, 1)), "{from} to {to}");
    }
    let deep = format!(
        "wings-splits 1\nmain -\n{}tabs 0 *\nend\n",
        "row 1 1\n".repeat(100_000)
    );
    assert!(broken(&deep));
}

/// No single changed byte may crash the reader or give a layout that cannot be used.
#[test]
fn any_changed_byte_is_safe() {
    let mut layout = three();
    layout.close(&chat("b"));
    let good = layout.save().into_bytes();
    for at in 0..good.len() {
        for byte in *b" 9*=-.%e\n" {
            let mut bytes = good.clone();
            bytes[at] = byte;
            let text = String::from_utf8(bytes).expect("text");
            if let Some(layout) = SplitLayout::restore(&text, |_| true) {
                let panes = layout.panes();
                let mains = panes.iter().filter(|p| p.tabs().contains(&Tab::Main));
                assert_eq!(mains.count(), 1);
                let areas = layout.arrange(AREA, AREA.width).panes;
                assert!(areas.iter().all(|(_, a)| a.width.is_finite()), "{text}");
            }
        }
    }
}
