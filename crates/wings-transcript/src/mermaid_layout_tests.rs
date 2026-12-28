//! Layout non-overlap, hard resource limit, hostile SVG sanitization, and bundled-font tests.

use std::time::Duration;

use wings_ui::Theme;

use super::model::{Deadline, DiagramError, FenceKind, RenderLimits};
use super::raster::bundled_font_face_count;
use super::xml::DiagramPalette;
use super::{emit_diagram_svg, parse_mermaid, render_diagram_to_png, render_diagram_to_svg};

fn assert_no_overlap(label: &str, src: &str) {
    let limits = RenderLimits::default();
    let diagram = parse_mermaid(src, &limits).expect(label);
    let pal = DiagramPalette::from_theme(&Theme::dark());
    let mut deadline = Deadline::start(limits.max_time).expect("deadline");
    let (_, rects) =
        emit_diagram_svg(&diagram, &pal, limits.max_svg_bytes, &mut deadline).expect(label);
    assert!(!rects.is_empty(), "{label}: expected non-empty node rects");
    for i in 0..rects.len() {
        assert!(
            rects[i].w > 0.0 && rects[i].h > 0.0,
            "{label}: zero size node {i}"
        );
        for j in (i + 1)..rects.len() {
            assert!(
                !rects[i].overlaps(rects[j]),
                "{label}: node {i} ({:?}) overlaps node {j} ({:?})",
                rects[i],
                rects[j]
            );
        }
    }
}

#[test]
fn layered_layouts_never_overlap_across_directions_and_types() {
    for dir in ["TD", "TB", "BT", "LR", "RL"] {
        let src = format!(
            "flowchart {dir}\n  A[Start Here] --> B[Validate Input]\n  A --> C{{Branch?}}\n  B --> D[(Database)]\n  C -->|yes| D\n  C -->|no| E([Retry])\n  E -.-> A\n"
        );
        assert_no_overlap(&format!("flow-{dir}"), &src);
    }
    assert_no_overlap(
        "flow-subgraphs",
        "flowchart TD\n  subgraph s1 [Auth]\n    A[Login] --> B[Token]\n  end\n  subgraph s2 [Core]\n    C[Orders] --> D[Billing]\n  end\n  B --> C\n  B --> D\n",
    );
    assert_no_overlap(
        "class",
        "classDiagram\n  class Base { +int id }\n  class Left { +run() }\n  class Right { +stop() }\n  class Leaf { +String name }\n  Base <|-- Left\n  Base <|-- Right\n  Left --> Leaf\n  Right --> Leaf\n",
    );
    assert_no_overlap(
        "state",
        "stateDiagram-v2\n  [*] --> Idle\n  Idle --> Active : go\n  Idle --> Failed : err\n  Active --> Done\n  Failed --> Idle : reset\n  Done --> [*]\n",
    );
    assert_no_overlap(
        "er",
        "erDiagram\n  ORG ||--o{ USER : employs\n  USER ||--o{ ORDER : places\n  ORDER ||--|{ ITEM : holds\n  ORG { int id PK }\n  USER { int id PK }\n  ORDER { int id PK }\n  ITEM { int id PK }\n",
    );
}

#[test]
fn enforces_every_hard_limit() {
    let theme = Theme::dark();

    // 1. Source size limit.
    let tight_src = RenderLimits {
        max_source_bytes: 32,
        ..Default::default()
    };
    assert_eq!(
        parse_mermaid(
            "flowchart TD\n  LongNodeA --> LongNodeB --> LongNodeC",
            &tight_src
        )
        .unwrap_err(),
        DiagramError::SourceTooLarge
    );

    // 2. Node count limit.
    let tight_nodes = RenderLimits {
        max_nodes: 3,
        ..Default::default()
    };
    assert_eq!(
        parse_mermaid("flowchart TD\n  A --> B --> C --> D", &tight_nodes).unwrap_err(),
        DiagramError::TooManyNodes
    );
    assert_eq!(
        parse_mermaid(
            "pie\n  \"A\": 1\n  \"B\": 2\n  \"C\": 3\n  \"D\": 4",
            &tight_nodes
        )
        .unwrap_err(),
        DiagramError::TooManyNodes
    );

    // 3. Edge count limit.
    let tight_edges = RenderLimits {
        max_edges: 2,
        ..Default::default()
    };
    assert_eq!(
        parse_mermaid(
            "flowchart TD\n  A --> B\n  B --> C\n  A --> C",
            &tight_edges
        )
        .unwrap_err(),
        DiagramError::TooManyEdges
    );

    // 4. Subgraph nesting depth limit.
    let tight_depth = RenderLimits {
        max_subgraph_depth: 2,
        ..Default::default()
    };
    assert_eq!(
        parse_mermaid(
            "flowchart TD\n  subgraph a\n    subgraph b\n      subgraph c\n        X\n      end\n    end\n  end",
            &tight_depth
        )
        .unwrap_err(),
        DiagramError::NestingTooDeep
    );

    // 5. Generated SVG byte limit.
    let tight_svg = RenderLimits {
        max_svg_bytes: 64,
        ..Default::default()
    };
    assert_eq!(
        render_diagram_to_svg(
            FenceKind::Mermaid,
            "flowchart TD\n  A --> B",
            &theme,
            &tight_svg
        )
        .unwrap_err(),
        DiagramError::SvgTooLarge
    );

    // 6. Output pixel & dimension limits clamp rendered pixmap strictly within budget.
    let tight_px = RenderLimits {
        max_raster_dim: 64,
        max_raster_pixels: 2048,
        ..Default::default()
    };
    let png = render_diagram_to_png(
        FenceKind::Mermaid,
        "flowchart LR\n  Alpha --> Beta --> Gamma --> Delta",
        &theme,
        2.0,
        &tight_px,
    )
    .expect("clamped render");
    assert!(png.pixel_width <= 64 && png.pixel_height <= 64);
    assert!(u64::from(png.pixel_width) * u64::from(png.pixel_height) <= 2048);

    let zero_px = RenderLimits {
        max_raster_pixels: 0,
        ..Default::default()
    };
    assert_eq!(
        render_diagram_to_png(
            FenceKind::Mermaid,
            "flowchart TD\n  A --> B",
            &theme,
            1.0,
            &zero_px
        )
        .unwrap_err(),
        DiagramError::DimensionsTooLarge
    );

    // 7. Time limit.
    let zero_time = RenderLimits {
        max_time: Duration::ZERO,
        ..Default::default()
    };
    assert_eq!(
        render_diagram_to_png(
            FenceKind::Mermaid,
            "flowchart TD\n  A --> B",
            &theme,
            1.0,
            &zero_time
        )
        .unwrap_err(),
        DiagramError::Timeout
    );
}

#[test]
fn rejects_hostile_svg_payloads_and_accepts_safe_local_svg() {
    let theme = Theme::dark();
    let limits = RenderLimits::default();
    let hostile: &[(&str, &str)] = &[
        (
            "external-href-image",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><image href="https://example.com/a.png" width="10" height="10"/></svg>"#,
        ),
        (
            "xlink-file-url",
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="100" height="100"><use xlink:href="file:///etc/passwd#x"/></svg>"#,
        ),
        (
            "external-use-href",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><use href="https://example.com/s.svg#x"/></svg>"#,
        ),
        (
            "protocol-relative",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><use href="//example.com/s.svg#x"/></svg>"#,
        ),
        (
            "data-uri",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><rect fill="url(data:image/svg+xml;base64,PHN2Zz4=)"/></svg>"#,
        ),
        (
            "entity-expansion",
            r#"<!DOCTYPE svg [<!ENTITY a "aaaaaaaaaa"><!ENTITY b "&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;">]><svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><text>&b;</text></svg>"#,
        ),
        (
            "system-entity",
            r#"<!DOCTYPE svg [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><text>&xxe;</text></svg>"#,
        ),
        (
            "unknown-entity",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><text>&secret;</text></svg>"#,
        ),
        (
            "xml-stylesheet-pi",
            r#"<?xml-stylesheet type="text/css" href="https://example.com/a.css"?><svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"/>"#,
        ),
        (
            "script-tag",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><script>alert(1)</script></svg>"#,
        ),
        (
            "foreign-object",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><foreignObject><div>x</div></foreignObject></svg>"#,
        ),
        (
            "event-handler",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect onload="alert(1)" width="5" height="5"/></svg>"#,
        ),
        (
            "css-import",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><style>@import url("https://example.com/x.css");</style></svg>"#,
        ),
        (
            "css-font-face",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><style>@font-face{font-family:X;src:url("file:///tmp/x.ttf");}</style></svg>"#,
        ),
        (
            "huge-dimensions",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="999999" height="999999"><rect width="10" height="10"/></svg>"#,
        ),
        (
            "null-byte",
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\">\0</svg>",
        ),
        (
            "zero-dimensions",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="0" height="10"><rect width="5" height="5"/></svg>"#,
        ),
    ];
    for (name, payload) in hostile {
        assert!(
            render_diagram_to_png(FenceKind::Svg, payload, &theme, 1.0, &limits).is_err(),
            "hostile SVG must be rejected: {name}"
        );
    }

    let deep = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\">{}{}</svg>",
        "<g>".repeat(80),
        "</g>".repeat(80)
    );
    assert_eq!(
        render_diagram_to_png(FenceKind::Svg, &deep, &theme, 1.0, &limits).unwrap_err(),
        DiagramError::NestingTooDeep
    );

    let safe = r##"<svg xmlns="http://www.w3.org/2000/svg" width="160" height="80" viewBox="0 0 160 80">
  <defs>
    <linearGradient id="g-1" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="rgb(80,120,240)"/>
      <stop offset="100%" stop-color="rgb(40,190,150)"/>
    </linearGradient>
    <circle id="dot-1" cx="24" cy="40" r="10" fill="url(#g-1)"/>
  </defs>
  <use href="#dot-1"/>
  <text x="48" y="45" fill="currentColor" font-size="14">Safe &amp; crisp</text>
</svg>"##;
    let out = render_diagram_to_png(FenceKind::Svg, safe, &theme, 1.0, &limits).expect("safe svg");
    assert_eq!((out.pixel_width, out.pixel_height), (160, 80));
    assert!(out.png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
}

#[test]
fn fontdb_loads_only_the_four_bundled_fonts() {
    assert_eq!(bundled_font_face_count(), 4);
}
