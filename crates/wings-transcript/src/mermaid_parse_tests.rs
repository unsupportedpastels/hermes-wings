//! Parser unit tests covering all supported Mermaid diagram types, real-world syntax,
//! fence classification, invalid inputs, and unsupported grammar fallbacks.

use super::model::{
    Diagram, DiagramError, Direction, EdgeMarker, FenceKind, GanttStatus, LineStyle, NodeShape,
    ParticipantKind, RenderLimits, SeqArrow, SeqEvent,
};
use super::{classify_fence, parse_mermaid};

fn limits() -> RenderLimits {
    RenderLimits::default()
}

#[test]
fn classifies_mermaid_mmd_and_svg_fences_only() {
    assert_eq!(classify_fence(Some("mermaid")), Some(FenceKind::Mermaid));
    assert_eq!(classify_fence(Some("MERMAID")), Some(FenceKind::Mermaid));
    assert_eq!(classify_fence(Some("mmd")), Some(FenceKind::Mermaid));
    assert_eq!(classify_fence(Some("MmD")), Some(FenceKind::Mermaid));
    assert_eq!(
        classify_fence(Some("mermaid,title=x")),
        Some(FenceKind::Mermaid)
    );
    assert_eq!(classify_fence(Some("svg")), Some(FenceKind::Svg));
    assert_eq!(classify_fence(Some("SVG")), Some(FenceKind::Svg));
    assert_eq!(classify_fence(Some("rust")), None);
    assert_eq!(classify_fence(Some("json")), None);
    assert_eq!(classify_fence(Some("html")), None);
    assert_eq!(classify_fence(Some("")), None);
    assert_eq!(classify_fence(None), None);
}

#[test]
fn parses_flowchart_directions_shapes_edges_chains_and_subgraphs() {
    for (tok, expected) in [
        ("TD", Direction::TopDown),
        ("TB", Direction::TopDown),
        ("BT", Direction::BottomTop),
        ("LR", Direction::LeftRight),
        ("RL", Direction::RightLeft),
    ] {
        let src = format!("flowchart {tok}\n  A --> B");
        let Diagram::Flow(g) = parse_mermaid(&src, &limits()).expect(tok) else {
            panic!("expected flow for {tok}");
        };
        assert_eq!(g.direction, expected, "{tok}");
        assert_eq!(g.nodes.len(), 2);
        assert_eq!(g.edges.len(), 1);
    }

    let rich = r#"---
title: Release Pipeline
---
%%{init: {"theme": "neutral"}}%%
flowchart TD
  %% leading comment
  start([Start]):::accent --> req[Build Request]
  req --> rnd(Rounded Step)
  rnd --> sub[[Subroutine]]
  sub --> db[(Primary DB)]
  db --> circ((Event))
  circ --> dcirc(((Terminal)))
  dcirc --> dec{Checks Pass?}
  dec -->|Yes| hex{{Deploy}}
  dec -- No --> flag>Alert Ops]
  hex -.->|async| p1[/Input/]
  p1 == fast ==> p2[\Output\]
  p2 <--> t1[/Build\]
  t1 --o t2[\Verify/]
  t2 --x done([Done])
  A & B --> C & D;
  subgraph edge_tier [Edge Tier]
    direction LR
    gw[API Gateway] -. route .-> svc["Auth Service<br/>v2"]
    subgraph inner ["Inner Pool"]
      w1["`Worker One`"]
    end
  end
  edge_tier --> done
  classDef accent fill:#00f,color:#fff
  class start accent
  style req stroke-width:2px
  click gw "https://example.com" "Docs"
"#;
    let Diagram::Flow(g) = parse_mermaid(rich, &limits()).expect("rich flowchart") else {
        panic!("expected flow");
    };
    assert_eq!(g.title.as_deref(), Some("Release Pipeline"));
    let shape_of = |id: &str| g.nodes.iter().find(|n| n.id == id).expect(id).shape;
    assert_eq!(shape_of("start"), NodeShape::Stadium);
    assert_eq!(shape_of("req"), NodeShape::Rect);
    assert_eq!(shape_of("rnd"), NodeShape::Rounded);
    assert_eq!(shape_of("sub"), NodeShape::Subroutine);
    assert_eq!(shape_of("db"), NodeShape::Cylinder);
    assert_eq!(shape_of("circ"), NodeShape::Circle);
    assert_eq!(shape_of("dcirc"), NodeShape::DoubleCircle);
    assert_eq!(shape_of("dec"), NodeShape::Diamond);
    assert_eq!(shape_of("hex"), NodeShape::Hexagon);
    assert_eq!(shape_of("flag"), NodeShape::Asymmetric);
    assert_eq!(shape_of("p1"), NodeShape::Parallelogram);
    assert_eq!(shape_of("p2"), NodeShape::ParallelogramAlt);
    assert_eq!(shape_of("t1"), NodeShape::Trapezoid);
    assert_eq!(shape_of("t2"), NodeShape::TrapezoidAlt);

    let svc = g.nodes.iter().find(|n| n.id == "svc").expect("svc");
    assert_eq!(svc.label, "Auth Service\nv2");
    assert_eq!(g.subgraphs.len(), 2);
    assert_eq!(g.subgraphs[1].parent, Some(0));
    assert!(
        g.edges
            .iter()
            .any(|e| e.style == LineStyle::Dotted && e.label.as_deref() == Some("async"))
    );
    assert!(
        g.edges
            .iter()
            .any(|e| e.style == LineStyle::Thick && e.label.as_deref() == Some("fast"))
    );
    assert!(
        g.edges
            .iter()
            .any(|e| e.start_marker == EdgeMarker::Arrow && e.end_marker == EdgeMarker::Arrow)
    );
    assert!(g.edges.iter().any(|e| e.end_marker == EdgeMarker::Circle));
    assert!(g.edges.iter().any(|e| e.end_marker == EdgeMarker::Cross));
    // A & B --> C & D expands to 4 edges.
    let fan_edges = g
        .edges
        .iter()
        .filter(|e| {
            matches!(g.nodes[e.from].id.as_str(), "A" | "B")
                && matches!(g.nodes[e.to].id.as_str(), "C" | "D")
        })
        .count();
    assert_eq!(fan_edges, 4);
}

#[test]
fn parses_sequence_diagram_with_actors_blocks_notes_and_activations() {
    let src = r#"
sequenceDiagram
  autonumber
  actor U as User
  participant FE as Web App
  participant API as Gateway
  U->>+FE: Submit form
  FE->>+API: POST /orders
  Note over FE,API: Retries up to 3 times
  alt Valid token
    API-->>FE: 201 Created
  else Expired
    API--xFE: 401 Unauthorized
  end
  deactivate API
  FE->>FE: Refresh cache
  loop Every 5s
    FE-)API: Heartbeat
  end
  Note right of API: Stateless check
  FE-->>-U: Done
"#;
    let Diagram::Sequence(seq) = parse_mermaid(src, &limits()).expect("sequence") else {
        panic!("expected sequence");
    };
    assert!(seq.autonumber);
    assert_eq!(seq.participants.len(), 3);
    assert_eq!(seq.participants[0].kind, ParticipantKind::Actor);
    assert_eq!(seq.participants[1].label, "Web App");
    assert!(seq.events.iter().any(|e| matches!(
        e,
        SeqEvent::Message {
            arrow: SeqArrow::DottedCross,
            ..
        }
    )));
    assert!(seq.events.iter().any(|e| matches!(
        e,
        SeqEvent::Message {
            arrow: SeqArrow::SolidAsync,
            ..
        }
    )));
    assert!(
        seq.events
            .iter()
            .any(|e| matches!(e, SeqEvent::Note { .. }))
    );
    assert!(
        seq.events
            .iter()
            .any(|e| matches!(e, SeqEvent::BlockStart { kind, .. } if kind == "alt"))
    );
    assert!(
        seq.events
            .iter()
            .any(|e| matches!(e, SeqEvent::BlockDivider { kind, .. } if kind == "else"))
    );
}

#[test]
fn parses_class_diagram_with_stereotypes_generics_and_relations() {
    let src = r#"
classDiagram
  direction LR
  namespace Domain {
    class Repository~T~ {
      <<interface>>
      +findById(id: String) T
      +save(item: T) void
    }
    class Order {
      -String id
      #int total
      +confirm() bool
    }
  }
  class LineItem
  LineItem : +String sku
  Order "1" *-- "1..*" LineItem : contains
  Repository <|.. OrderRepo : implements
  OrderRepo --> Order : persists
"#;
    let Diagram::Class(cd) = parse_mermaid(src, &limits()).expect("class") else {
        panic!("expected class");
    };
    assert_eq!(cd.direction, Direction::LeftRight);
    assert_eq!(cd.classes.len(), 4);
    assert_eq!(cd.namespaces.len(), 1);
    let repo = cd
        .classes
        .iter()
        .find(|c| c.id == "Repository")
        .expect("repo");
    assert_eq!(repo.label, "Repository<T>");
    assert_eq!(repo.stereotype.as_deref(), Some("interface"));
    assert_eq!(repo.methods.len(), 2);
    let rel = cd
        .edges
        .iter()
        .find(|e| e.label.as_deref() == Some("contains"))
        .expect("contains");
    assert_eq!(rel.from_card.as_deref(), Some("1"));
    assert_eq!(rel.to_card.as_deref(), Some("1..*"));
    assert_eq!(rel.start_marker, EdgeMarker::FilledDiamond);
}

#[test]
fn parses_state_diagram_v2_and_er_diagram() {
    let state_src = r#"
stateDiagram-v2
  [*] --> Idle
  state "Running Job" as Running {
    [*] --> Fetch
    Fetch --> Process : ok
    Process --> [*]
  }
  state check <<choice>>
  Idle --> Running : start
  Running --> check
  check --> Done : valid
  check --> Idle : retry
  Done : completed cleanly
  Done --> [*]
"#;
    let Diagram::Flow(st) = parse_mermaid(state_src, &limits()).expect("state") else {
        panic!("expected state flow");
    };
    assert!(st.is_state);
    assert_eq!(st.subgraphs.len(), 1);
    assert_eq!(st.subgraphs[0].title, "Running Job");
    assert!(!st.nodes.iter().any(|n| n.id == "Running"));
    let fwd = "stateDiagram-v2\n  [*] --> Idle\n  Idle --> Run : go\n  state \"Run\" as Run {\n    A --> B\n  }\n  Run --> Done\n";
    let Diagram::Flow(fwd_g) = parse_mermaid(fwd, &limits()).expect("fwd state") else {
        panic!("expected flow");
    };
    assert!(!fwd_g.nodes.iter().any(|n| n.id == "Run"));
    assert_eq!(fwd_g.subgraphs.len(), 1);
    assert!(st.nodes.iter().any(|n| n.shape == NodeShape::StateStart));
    assert!(st.nodes.iter().any(|n| n.shape == NodeShape::StateEnd));
    assert!(
        st.nodes
            .iter()
            .any(|n| n.id == "check" && n.shape == NodeShape::Diamond)
    );
    let done = st.nodes.iter().find(|n| n.id == "Done").expect("Done");
    assert_eq!(done.detail_lines, vec!["completed cleanly"]);

    let er_src = r#"
erDiagram
  CUSTOMER ||--o{ ORDER : places
  ORDER ||--|{ "LINE ITEM" : contains
  CUSTOMER {
    uuid id PK
    string email UK "unique login"
  }
  ORDER {
    uuid id PK
    uuid customer_id FK
    decimal total
  }
"#;
    let Diagram::Er(er) = parse_mermaid(er_src, &limits()).expect("er") else {
        panic!("expected er");
    };
    assert_eq!(er.entities.len(), 3);
    assert_eq!(er.edges.len(), 2);
    assert_eq!(er.edges[0].start_marker, EdgeMarker::ErOnlyOne);
    assert_eq!(er.edges[0].end_marker, EdgeMarker::ErZeroOrMore);
    let cust = er
        .entities
        .iter()
        .find(|e| e.id == "CUSTOMER")
        .expect("cust");
    assert_eq!(cust.attributes.len(), 2);
    assert_eq!(cust.attributes[0].key.as_deref(), Some("PK"));
}

#[test]
fn parses_pie_and_gantt_charts() {
    let pie_src = r#"
pie showData title Browser Share
  "Desktop" : 62.5
  "Mobile" : 30
  "Tablet" : 7.5
"#;
    let Diagram::Pie(pie) = parse_mermaid(pie_src, &limits()).expect("pie") else {
        panic!("expected pie");
    };
    assert!(pie.show_data);
    assert_eq!(pie.title.as_deref(), Some("Browser Share"));
    assert_eq!(pie.slices.len(), 3);

    let gantt_src = r#"
gantt
  title Q1 Launch Plan
  dateFormat YYYY-MM-DD
  section Design
    Architecture spec :done, spec, 2026-01-05, 5d
    UI prototype      :active, proto, after spec, 1w
  section Build
    Core engine       :crit, core, after spec, 14d
    Integration       :after proto core, 2026-01-28
    Beta release      :milestone, after core, 0d
"#;
    let Diagram::Gantt(g) = parse_mermaid(gantt_src, &limits()).expect("gantt") else {
        panic!("expected gantt");
    };
    assert_eq!(g.title.as_deref(), Some("Q1 Launch Plan"));
    assert_eq!(g.tasks.len(), 5);
    assert_eq!(g.tasks[0].status, GanttStatus::Done);
    assert_eq!(g.tasks[1].status, GanttStatus::Active);
    assert_eq!(g.tasks[2].status, GanttStatus::Crit);
    assert_eq!(g.tasks[4].status, GanttStatus::Milestone);
    assert_eq!(g.tasks[1].start_day, g.tasks[0].start_day + 5.0);
    assert_eq!(g.tasks[1].duration_days, 7.0);
}

#[test]
fn rejects_unsupported_types_math_and_invalid_syntax() {
    for unsupported in [
        "gitGraph\n  commit\n  branch dev",
        "mindmap\n  root((Idea))",
        "xychart-beta\n  line [1, 2, 3]",
        "journey\n  title Day",
        "not a diagram at all",
    ] {
        assert_eq!(
            parse_mermaid(unsupported, &limits()).unwrap_err(),
            DiagramError::Unsupported,
            "{unsupported}"
        );
    }
    assert_eq!(
        parse_mermaid("   \n%% only a comment\n", &limits()).unwrap_err(),
        DiagramError::Empty
    );
    assert_eq!(
        parse_mermaid("flowchart TD\n  A[\"$$E = mc^2$$\"] --> B", &limits()).unwrap_err(),
        DiagramError::UnsupportedMath
    );
    for invalid in [
        "flowchart NOPE\n  A --> B",
        "flowchart TD\n  subgraph Unclosed\n    A --> B",
        "flowchart TD\n  A[unclosed --> B",
        "flowchart TD\n  A -->",
        "---\ntitle: unclosed\nflowchart TD\n  A --> B",
        "sequenceDiagram\n  alt unclosed\n    A->>B: hi",
        "classDiagram\n  class Broken {\n    +int x",
        "pie\n  \"Neg\" : -5",
        "pie\n  \"Zero\" : 0",
        "gantt\n  title Empty",
    ] {
        assert!(
            parse_mermaid(invalid, &limits()).is_err(),
            "should fail: {invalid}"
        );
    }
}
