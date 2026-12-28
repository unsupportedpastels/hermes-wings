//! Diagrams of the kind an agent writes, used by the geometry and drawing checks.

/// Name and source of each diagram.
pub(super) const CASES: &[(&str, &str)] = &[
    (
        "flow-ci-pipeline",
        r##"flowchart TD
    push([Developer pushes branch]) --> ci{CI passes?}
    ci -->|No| fix[Fix failing tests]
    fix --> push
    ci -->|Yes| review[Code review]
    review -->|Changes requested| fix
    review -->|Approved| merge[Merge to main]
    merge --> build[[Build container image]]
    build --> scan{Vulnerabilities found?}
    scan -->|Critical| fix
    scan -->|None| staging[Deploy to staging]
    staging --> smoke{Smoke tests OK?}
    smoke -->|No| rollback[Roll back staging]
    rollback --> fix
    smoke -->|Yes| prod[(Production)]
    prod -.-> monitor((Monitoring))
    monitor -.->|Alert| rollback
"##,
    ),
    (
        "flow-microservices",
        r##"flowchart LR
    subgraph clients [Clients]
        web[Web app]
        ios[iOS app]
        cli[CLI]
    end
    subgraph edge [Edge]
        cdn[CDN] --> gw[API gateway]
        gw --> auth[Auth service]
    end
    subgraph core [Core services]
        orders[Orders] --> pay[Payments]
        orders --> inv[Inventory]
        pay --> ledger[Ledger]
        inv --> wh[Warehouse sync]
    end
    subgraph data [Data stores]
        pg[(Postgres)]
        redis[(Redis)]
        s3[(Object storage)]
    end
    web --> cdn
    ios --> gw
    cli --> gw
    gw --> orders
    auth --> redis
    orders --> pg
    pay --> pg
    ledger --> pg
    inv --> redis
    wh --> s3
    pay -->|webhook retry| gw
"##,
    ),
    (
        "flow-nested-subgraphs",
        r##"flowchart TB
    user([User]) --> lb
    subgraph cloud [Cloud account]
        lb[Load balancer]
        subgraph vpc [Private network]
            subgraph app [App tier]
                a1[Worker 1]
                a2[Worker 2]
                a3[Worker 3]
            end
            subgraph db [Database tier]
                p[(Primary)] -->|streams WAL| r[(Replica)]
            end
            a1 --> p
            a2 --> p
            a3 --> r
        end
        lb --> a1 & a2 & a3
        logs[Log sink]
        a1 -.-> logs
        a3 -.-> logs
    end
    logs --> dash[Dashboard]
    dash -.->|scales| app
"##,
    ),
    (
        "flow-self-loops",
        r##"flowchart LR
    idle[Idle] -->|job| busy[Busy]
    busy -->|poll| busy
    busy -->|done| idle
    idle -->|heartbeat every 30s| idle
    busy --> failed[Failed]
    failed -->|retry| busy
    failed --> failed
"##,
    ),
    (
        "er-shop-10-tables",
        r##"erDiagram
    CUSTOMER ||--o{ ADDRESS : has
    CUSTOMER ||--o{ ORDER : places
    CUSTOMER ||--o{ REVIEW : writes
    ORDER ||--|{ ORDER_LINE : contains
    ORDER ||--o| PAYMENT : "paid by"
    ORDER }o--|| ADDRESS : "ships to"
    PRODUCT ||--o{ ORDER_LINE : "ordered as"
    PRODUCT }o--|| CATEGORY : "belongs to"
    PRODUCT ||--o{ REVIEW : receives
    PRODUCT ||--o{ STOCK : "stocked as"
    WAREHOUSE ||--o{ STOCK : holds
    CUSTOMER {
        uuid id PK
        string email UK "login name"
        timestamp created_at
    }
    ORDER {
        uuid id PK
        uuid customer_id FK
        uuid address_id FK
        decimal total
        string status "open, paid or shipped"
    }
    ORDER_LINE {
        uuid order_id PK,FK
        uuid product_id PK,FK
        int quantity
    }
    PRODUCT {
        uuid id PK
        uuid category_id FK
        string name
        decimal price
    }
    STOCK {
        uuid product_id FK
        uuid warehouse_id FK
        int on_hand
    }
    PAYMENT {
        uuid id PK
        uuid order_id FK
        string provider
    }
"##,
    ),
    (
        "seq-nested-alt-loop",
        r##"sequenceDiagram
    autonumber
    actor U as User
    participant W as Web client
    participant G as Gateway
    participant M as Model
    participant T as Tool runner
    U->>+W: Ask a question
    W->>+G: prompt.submit
    loop Until the turn ends
        G->>+M: Stream completion
        alt Model asks for a tool
            M-->>G: tool_use
            G->>G: Check permissions
            alt Needs approval from the person at the keyboard
                G-->>W: approval.request
                W->>U: Show the approval card
                U-->>W: Approve
                W-->>G: approval.respond
            else Already allowed
                G->>T: Run it
            end
            T-->>G: Result
        else Plain text
            M-->>-G: text delta
        end
    end
    G-->>-W: turn.complete
    W-->>-U: Render the answer
"##,
    ),
    (
        "seq-notes-and-self",
        r##"sequenceDiagram
    title Token refresh with a very long title that is wider than the diagram itself
    participant C as Client
    participant S as Server
    Note left of C: Stored in the keychain
    C->>C: Is the token expired?<br/>Check the clock skew too
    Note over C: Only one refresh may run at a time, others wait for it
    C->>S: POST /token
    S->>S: Rotate refresh token
    S--xC: 401 when reused
    Note over C,S: Both sides log the event
    critical Persist
        C->>C: Write to disk
    option Disk full
        C->>C: Keep in memory
    end
    par Notify tabs
        C-)S: Beacon
    and Update UI
        C->>C: Redraw
    end
"##,
    ),
    (
        "class-hierarchy",
        r##"classDiagram
    class Shape {
        <<abstract>>
        +Point origin
        +area() float
        +draw(ctx: Canvas) void
    }
    class Circle { +float radius }
    class Rect { +float w; +float h }
    class Square
    class Polygon { +List~Point~ points }
    class Triangle
    class Drawable { <<interface>> +draw(ctx: Canvas) void }
    class Canvas { +Color fill; +stroke(path: Path) void }
    class Path
    Shape <|-- Circle
    Shape <|-- Rect
    Shape <|-- Polygon
    Rect <|-- Square
    Polygon <|-- Triangle
    Drawable <|.. Shape
    Shape ..> Canvas : draws on
    Canvas "1" o-- "0..*" Path : strokes
    Polygon "1" *-- "3..*" Path : outline
"##,
    ),
    (
        "state-composite",
        r##"stateDiagram-v2
    direction LR
    [*] --> Offline
    Offline --> Connecting : dial
    state Connecting {
        [*] --> Dns
        Dns --> Tcp
        Tcp --> Tls
        Tls --> Hello
        Hello --> [*]
    }
    Connecting --> Online : hello ok
    Connecting --> Backoff : error
    Backoff --> Connecting : timer
    state Online {
        [*] --> Idle
        Idle --> Busy : prompt
        Busy --> Idle : done
        Busy --> Busy : delta
    }
    Online --> Offline : close
    Online --> Backoff : dropped
"##,
    ),
    (
        "gantt-long",
        r##"gantt
    title Native client release plan for the first half of the year
    dateFormat YYYY-MM-DD
    axisFormat %b %d
    section Foundations
        Protocol crate            :done, a1, 2026-01-05, 30d
        Transport and reconnect   :done, a2, after a1, 21d
        Token pipeline            :done, a3, 2026-01-12, 14d
    section Surfaces
        Sidebar                   :active, b1, after a1, 25d
        Transcript with virtual rows and markdown :active, b2, after a1, 45d
        Composer                  :b3, after b1, 20d
        Right panel               :b4, after b3, 18d
    section Platform
        macOS signing             :crit, c1, after b2, 7d
        Windows build             :crit, c2, after b2, 21d
        Linux packages            :c3, after c2, 10d
    section Launch
        Private beta              :milestone, m1, after b4, 0d
        Bug bash                  :d1, after m1, 14d
        Docs                      :d2, after b4, 28d
        Public release            :milestone, m2, after d2, 0d
"##,
    ),
];
