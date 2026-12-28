//! 60-second multi-window status-RPC rate matrix (1–4 windows, rest and streaming).
use super::*;
#[derive(Clone, Copy)]
enum Mode {
    RestDistinct,
    RestSharedActive,
    Streaming,
    StreamingDistinct,
    StreamingDelegate,
}
impl Mode {
    fn is_streaming(self) -> bool {
        matches!(
            self,
            Self::Streaming | Self::StreamingDistinct | Self::StreamingDelegate
        )
    }
}
fn run_rate_case(cx: &mut TestAppContext, nwin: usize, mode: Mode) -> BTreeMap<String, usize> {
    let live_sub = matches!(mode, Mode::RestSharedActive);
    let live_bg = matches!(mode, Mode::RestSharedActive);
    let (mut rig, _) = rig_settled(cx, live_sub, live_bg);
    select_tab(cx, rig.a, "long");
    let long_view = view_of(cx, "long");
    let mut wins = vec![rig.a];
    match mode {
        Mode::RestDistinct | Mode::StreamingDistinct => {
            if nwin >= 2 {
                wins.push(spawn_window(cx, rig.a, "tiny", true));
            }
            if nwin >= 3 {
                wins.push(spawn_window(cx, rig.a, "", false));
            }
            if nwin >= 4 {
                add_chat(cx, "fourth", "Fourth");
                wins.push(spawn_window(cx, rig.a, "fourth", true));
            }
        }
        Mode::RestSharedActive | Mode::Streaming | Mode::StreamingDelegate => {
            if nwin >= 2 {
                wins.push(spawn_window(cx, rig.a, "long", true));
            }
            while wins.len() < nwin {
                wins.push(spawn_shared_view_window(cx, rig.a, "long", long_view));
            }
        }
    }
    assert_eq!(wins.len(), nwin);
    for &win in &wins {
        set_bar(cx, win, true, true);
    }

    // Disable push mail so subagent.list 5s polling runs when live subagents exist.
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.mail.pushes = false;
    });
    let mut warmup = BTreeMap::new();
    let mut warm_sid = BTreeMap::new();
    for _ in 0..3 {
        if drain_and_reply(&mut rig, cx, &mut warmup, &mut warm_sid, live_sub, live_bg) == 0 {
            break;
        }
    }

    if live_sub || live_bg {
        let (has_sub, has_bg) = cx.read(|cx| {
            let t = cx
                .global::<Pcg>()
                .0
                .tabs
                .iter()
                .find(|t| t.view_id == long_view)
                .unwrap();
            (
                t.chat.subagents.iter().any(|s| s.status.is_live()),
                !t.chat.status_stack.background.is_empty(),
            )
        });
        assert!(has_sub, "positive control: live subagent not loaded");
        assert!(
            has_bg,
            "positive control: live background process not loaded"
        );
    }

    let mut seq = 20u64;
    if mode.is_streaming() {
        seq += 1;
        rig.send(
            cx,
            [ev_notif(
                "message.start",
                "rt-long",
                "sub-long",
                seq,
                json!({"turn_id": "t1"}),
            )],
        );
        let busy = cx.read(|cx| {
            cx.global::<Pcg>()
                .0
                .tabs
                .iter()
                .find(|t| t.view_id == long_view)
                .unwrap()
                .chat
                .busy
        });
        assert!(busy, "positive control: long must be busy while streaming");
    }
    if matches!(mode, Mode::StreamingDelegate) {
        cx.update(|cx| {
            let c = &mut cx.global_mut::<Pcg>().0;
            let idx = c.tabs.iter().position(|t| t.view_id == long_view).unwrap();
            let row_idx = c.tabs[idx].chat.push("tool", String::new());
            c.tabs[idx].chat.rows[row_idx].streaming = true;
            c.tabs[idx].chat.rows[row_idx].tool_name = "delegate_task".into();
            c.tabs[idx].chat.rows[row_idx].tool = Some(ToolData {
                name: "delegate_task".into(),
                tool_call_id: "call-1".into(),
                ..ToolData::default()
            });
        });
    }

    // 60 simulated seconds, 1s step, staggering each window by 150ms so independent per-window
    // timers cannot hide behind a single simultaneous in-flight request.
    let base = Instant::now();
    let mut counts = BTreeMap::new();
    let mut by_sid = BTreeMap::new();
    for sec in 0..60u64 {
        if mode.is_streaming() {
            seq += 1;
            let delta = ev_notif(
                "message.delta",
                "rt-long",
                "sub-long",
                seq,
                json!({"text": "x"}),
            );
            seq += 1;
            let usage = ev_notif(
                "session.usage",
                "rt-long",
                "sub-long",
                seq,
                json!({"usage": {"context_used": 100 + sec, "context_max": 1000}}),
            );
            rig.send(cx, [delta, usage]);
        }
        for (wi, &win) in wins.iter().enumerate() {
            let now = base + Duration::from_secs(sec) + Duration::from_millis((wi as u64) * 150);
            let now_ms = 1_700_000_000_000i64 + (sec as i64) * 1000 + (wi as i64) * 150;
            cx.update(|cx| {
                tick_all_status_hooks(cx, win, now, now_ms);
                provider_setup::on_wake(&[], false, &wins, cx);
            });
            cx.run_until_parked();
            // Reply immediately (cap 3 waves per tick so an unpatched storm finishes fast).
            for _ in 0..3 {
                if drain_and_reply(&mut rig, cx, &mut counts, &mut by_sid, live_sub, live_bg) == 0 {
                    break;
                }
            }
        }
    }

    let label = match mode {
        Mode::RestDistinct => "rest_distinct",
        Mode::RestSharedActive => "rest_shared_active",
        Mode::Streaming => "streaming",
        Mode::StreamingDistinct => "streaming_distinct",
        Mode::StreamingDelegate => "streaming_delegate",
    };
    println!("{}", format_rate_line(label, nwin, &counts));
    for w in wins.into_iter().skip(1).rev() {
        close_win(cx, w);
    }
    counts
}

fn assert_no_rate_multiplication(counts: &BTreeMap<String, usize>, mode: Mode, nwin: usize) {
    let g = |m: &str| counts.get(m).copied().unwrap_or(0);
    assert!(
        g("session.context_breakdown") <= nwin,
        "nwin={nwin} breakdown repeated: {counts:?}"
    );
    assert!(
        g("session.control.read") <= 2,
        "nwin={nwin} control.read repeated: {counts:?}"
    );
    assert!(
        g("session.active_list") <= 4,
        "nwin={nwin} active_list repeated: {counts:?}"
    );
    assert!(
        g("setup.status") <= 1,
        "nwin={nwin} setup.status repeated: {counts:?}"
    );
    assert!(
        g("commands.catalog") <= 1,
        "nwin={nwin} commands.catalog repeated: {counts:?}"
    );
    match mode {
        Mode::RestSharedActive | Mode::StreamingDelegate => {
            let sub = g("subagent.list");
            assert!(
                (8..=15).contains(&sub),
                "nwin={nwin} subagent.list expected 8..=15 in 60s, got {sub}: {counts:?}"
            );
        }
        _ => assert!(
            g("subagent.list") <= 4,
            "nwin={nwin} subagent.list: {counts:?}"
        ),
    }
    match mode {
        Mode::RestSharedActive => {
            let proc = g("process.list");
            assert!(
                (8..=15).contains(&proc),
                "nwin={nwin} process.list expected 8..=15 in 60s, got {proc}: {counts:?}"
            );
        }
        _ => assert!(
            g("process.list") <= 4,
            "nwin={nwin} process.list: {counts:?}"
        ),
    }
}

macro_rules! rate_test {
    ($name:ident, $mode:expr, $nwin:expr) => {
        #[gpui::test]
        fn $name(cx: &mut TestAppContext) {
            let c = run_rate_case(cx, $nwin, $mode);
            assert_no_rate_multiplication(&c, $mode, $nwin);
        }
    };
}

rate_test!(status_rpc_rates_rest_distinct_1w, Mode::RestDistinct, 1);
rate_test!(status_rpc_rates_rest_distinct_2w, Mode::RestDistinct, 2);
rate_test!(status_rpc_rates_rest_distinct_3w, Mode::RestDistinct, 3);
rate_test!(status_rpc_rates_rest_distinct_4w, Mode::RestDistinct, 4);
rate_test!(
    status_rpc_rates_rest_shared_active_1w,
    Mode::RestSharedActive,
    1
);
rate_test!(
    status_rpc_rates_rest_shared_active_2w,
    Mode::RestSharedActive,
    2
);
rate_test!(
    status_rpc_rates_rest_shared_active_3w,
    Mode::RestSharedActive,
    3
);
rate_test!(
    status_rpc_rates_rest_shared_active_4w,
    Mode::RestSharedActive,
    4
);
rate_test!(status_rpc_rates_streaming_1w, Mode::Streaming, 1);
rate_test!(status_rpc_rates_streaming_2w, Mode::Streaming, 2);
rate_test!(status_rpc_rates_streaming_3w, Mode::Streaming, 3);
rate_test!(status_rpc_rates_streaming_4w, Mode::Streaming, 4);
rate_test!(
    status_rpc_rates_streaming_distinct_2w,
    Mode::StreamingDistinct,
    2
);
rate_test!(
    status_rpc_rates_streaming_distinct_4w,
    Mode::StreamingDistinct,
    4
);
rate_test!(
    status_rpc_rates_streaming_delegate_1w,
    Mode::StreamingDelegate,
    1
);
rate_test!(
    status_rpc_rates_streaming_delegate_2w,
    Mode::StreamingDelegate,
    2
);
rate_test!(
    status_rpc_rates_streaming_delegate_3w,
    Mode::StreamingDelegate,
    3
);
rate_test!(
    status_rpc_rates_streaming_delegate_4w,
    Mode::StreamingDelegate,
    4
);
