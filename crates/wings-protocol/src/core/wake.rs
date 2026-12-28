//! Sleep/wake, network-online, and window focus/visibility recovery coordinator.
//! Mirrors Desktop's `app/gateway/hooks/wake-recovery.ts`.
use super::*;
use std::time::{Duration, Instant, SystemTime};

#[path = "wake_word.rs"]
pub mod wake_word;

/// Paired tab-wake signals (visibility + focus) coalesce within 250ms.
pub const PAIRED_WAKE_COALESCE: Duration = Duration::from_millis(250);
/// After this long the gateway has given up on a connection that answers nothing.
const GIVEN_UP_AFTER: Duration = Duration::from_secs(45);
const GONE: &str = "Gateway stopped responding";
/// Hold off redundant forced wake reconnects within 15s.
pub const WAKE_RECONNECT_HOLDOFF: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WakeSignal {
    PowerResume,
    NetworkOnline,
    WindowFocus,
    Visibility,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WakeAction {
    Ignored,
    Probed,
    Reconnected,
}

#[derive(Default)]
pub struct WakeCoordinator {
    last_tab_wake: Option<Instant>,
    last_forced_reconnect: Option<Instant>,
    /// The time of day and the time awake, taken together.
    clocks: Option<(SystemTime, Instant)>,
    /// Voice wake-word listener state for this client.
    pub word: wake_word::WakeWordState,
}

impl WakeCoordinator {
    /// How long this computer slept since the last call, if that can be told: the clock behind
    /// `Instant` stands still during sleep on macOS and Linux.
    fn slept(&mut self, day: SystemTime, awake: Instant) -> Option<Duration> {
        let (d, a) = self.clocks.replace((day, awake))?;
        let gone = day.duration_since(d).ok()?;
        let slept = gone.saturating_sub(awake.saturating_duration_since(a));
        (slept >= Duration::from_secs(1)).then_some(slept)
    }

    pub fn allow(&mut self, signal: WakeSignal, now: Instant) -> bool {
        match signal {
            WakeSignal::WindowFocus | WakeSignal::Visibility => {
                if self
                    .last_tab_wake
                    .is_some_and(|t| now.saturating_duration_since(t) < PAIRED_WAKE_COALESCE)
                {
                    return false;
                }
                self.last_tab_wake = Some(now);
                true
            }
            WakeSignal::PowerResume | WakeSignal::NetworkOnline => {
                if self
                    .last_forced_reconnect
                    .is_some_and(|t| now.saturating_duration_since(t) < WAKE_RECONNECT_HOLDOFF)
                {
                    return false;
                }
                self.last_forced_reconnect = Some(now);
                true
            }
        }
    }
}

impl Client {
    fn parked_lost_slots(&self) -> Vec<u64> {
        self.parked
            .iter()
            .filter(|(_, a)| {
                a.phase == Phase::Lost
                    && a.recovery.retryable
                    && !a.one_use
                    && a.connection.is_some()
            })
            .map(|(&slot, _)| slot)
            .collect()
    }

    /// Redials the other agents. After sleep or an outage they come spread over the first step of
    /// the retry ladder, so that they do not all arrive at the gateway in one moment.
    fn nudge_parked_lost(&mut self, slots: &[u64], signal: WakeSignal) {
        let spread = matches!(signal, WakeSignal::PowerResume | WakeSignal::NetworkOnline);
        let old = self.slot;
        for &slot in slots {
            if self.activate(slot) {
                self.recovery.reset_for_retry();
                if spread {
                    self.next_id += 1;
                    self.recovery.retry_soon(self.next_id);
                } else {
                    self.dial();
                }
            }
        }
        self.activate(old);
    }

    /// The computer woke up. After a short sleep the connections still hold, so they are only
    /// checked. After a long one the gateway has given them up, and waiting for an answer
    /// would only take time.
    pub fn woke_up(&mut self, day: SystemTime, now: Instant) -> WakeAction {
        crate::http_proxy::reset_idle_pools();
        let short = self
            .wake
            .slept(day, now)
            .is_some_and(|s| s < GIVEN_UP_AFTER);
        if short {
            self.handle_wake(WakeSignal::PowerResume, now)
        } else {
            self.redial_all(WakeSignal::PowerResume, now)
        }
    }

    /// Starts to measure the next sleep.
    pub fn note_awake(&mut self, day: SystemTime, now: Instant) {
        self.wake.slept(day, now);
    }

    /// The way to the gateway is another one now: its connections cannot answer any more.
    pub fn route_changed(&mut self, now: Instant) -> WakeAction {
        crate::http_proxy::reset_idle_pools();
        self.redial_all(WakeSignal::NetworkOnline, now)
    }

    fn redial_all(&mut self, signal: WakeSignal, now: Instant) -> WakeAction {
        // Waking up and the network coming back are seconds apart: one new connection is enough,
        // and the second signal only checks it.
        if self.phase == Phase::Online && self.wake.allow(signal, now) {
            self.wake.last_forced_reconnect = None;
            let online = |p: &agents::Parked| p.phase == Phase::Online && !p.one_use;
            let mut slots: Vec<u64> = self
                .parked
                .iter()
                .filter(|(_, p)| online(p))
                .map(|(&s, _)| s)
                .collect();
            slots.push(self.slot);
            for slot in slots {
                let event = Box::new(Event::Disconnected(GONE.into()));
                self.event(Event::Agent { slot, event });
            }
        }
        self.handle_wake(signal, now)
    }

    /// Respond to OS sleep/wake, network-online, or window focus/visibility signals:
    /// - When Online: immediately send `Command::ProbeLiveness` (`gateway.ping`) on open sockets.
    /// - When Lost & retryable: bypass remaining backoff and redial immediately.
    /// - Never auto-redial a non-retryable (e.g. expired auth) disconnect.
    pub fn handle_wake(&mut self, signal: WakeSignal, now: Instant) -> WakeAction {
        match self.phase {
            Phase::Online => {
                // Probing liveness on an already-open socket must not consume the
                // 15s forced-reconnect holdoff (a subsequent NetworkOnline after the
                // probe detects a dead socket must still redial immediately).
                if !self.wake.allow(WakeSignal::Visibility, now) {
                    return WakeAction::Ignored;
                }
                let _ = self.tx.send(Command::ProbeLiveness);
                for other in self.parked.values() {
                    if other.phase == Phase::Online {
                        let _ = other.tx.send(Command::ProbeLiveness);
                    }
                }
                let parked_lost = self.parked_lost_slots();
                self.nudge_parked_lost(&parked_lost, signal);
                WakeAction::Probed
            }
            Phase::Lost
                if self.recovery.retryable && !self.one_use && self.connection.is_some() =>
            {
                if !self.wake.allow(signal, now) {
                    return WakeAction::Ignored;
                }
                self.recovery.reset_for_retry();
                self.dial();
                let parked_lost = self.parked_lost_slots();
                self.nudge_parked_lost(&parked_lost, signal);
                WakeAction::Reconnected
            }
            _ => {
                let parked_lost = self.parked_lost_slots();
                if parked_lost.is_empty() || !self.wake.allow(signal, now) {
                    return WakeAction::Ignored;
                }
                self.nudge_parked_lost(&parked_lost, signal);
                WakeAction::Reconnected
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A client that is connected, with a second agent connected as well.
    fn connected() -> (
        Client,
        tokio::sync::mpsc::UnboundedReceiver<Command>,
        tokio::sync::mpsc::UnboundedReceiver<Command>,
    ) {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "https://offline.example.test".into(),
            profile: "default".into(),
            oauth: false,
            token: "synthetic".into(),
        });
        c.event(Event::Connecting(String::new()));
        c.event(Event::Connected);
        c.set_agents_for_test(vec!["default".into(), "beta".into()]);
        while rx.try_recv().is_ok() {}
        let slot = c.ensure_agent("beta").unwrap();
        let Ok(Command::Fork {
            commands: mut beta, ..
        }) = rx.try_recv()
        else {
            panic!("expected fork")
        };
        for event in [Event::Connecting(String::new()), Event::Connected] {
            let event = Box::new(event);
            c.event(Event::Agent { slot, event });
        }
        while beta.try_recv().is_ok() {}
        // An agent that nothing needs would rest instead of connecting again.
        c.note_voice(true);
        (c, rx, beta)
    }

    fn next(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> &'static str {
        match rx.try_recv() {
            Ok(Command::Connect(_)) => "connect",
            Ok(Command::ProbeLiveness) => "check",
            Ok(_) => "other",
            Err(_) => "nothing",
        }
    }

    #[test]
    fn a_long_sleep_connects_again_at_once_and_a_short_one_only_checks() {
        let (day, now) = (SystemTime::now(), Instant::now());
        let after = |s: u64, awake: u64| {
            (
                day + Duration::from_secs(s),
                now + Duration::from_secs(awake),
            )
        };

        let (mut c, mut rx, mut beta) = connected();
        c.note_awake(day, now);
        let (d, a) = after(130, 100);
        assert_eq!(c.woke_up(d, a), WakeAction::Probed, "slept for 30 seconds");
        assert_eq!((next(&mut rx), next(&mut beta)), ("check", "check"));
        assert_eq!(c.phase, Phase::Online);

        let (d, a) = after(4_000, 101);
        assert_eq!(c.woke_up(d, a), WakeAction::Reconnected);
        assert_eq!((next(&mut rx), next(&mut beta)), ("connect", "nothing"));
        assert_eq!(c.phase, Phase::Connecting);
        // Other agents reconnect spread across the first 300 ms step instead of all at once.
        let (id, delay) = c.retry_timer().expect("second agent retries soon");
        assert!(
            !delay.is_zero() && delay <= Duration::from_millis(300),
            "{delay:?}"
        );
        assert!(c.retry_due(id));
        assert_eq!((next(&mut rx), next(&mut beta)), ("nothing", "connect"));
        assert_eq!((next(&mut rx), next(&mut beta)), ("nothing", "nothing"));

        // Where the clocks do not tell, the connection may be gone.
        let (mut c, mut rx, _beta) = connected();
        c.note_awake(day, now);
        let (d, a) = after(500, 500);
        assert_eq!(c.woke_up(d, a), WakeAction::Reconnected);
        assert_eq!(next(&mut rx), "connect");
    }

    #[test]
    fn another_way_to_the_gateway_connects_again_once() {
        let (mut c, mut rx, _beta) = connected();
        let now = Instant::now();
        assert_eq!(c.route_changed(now), WakeAction::Reconnected);
        assert_eq!(next(&mut rx), "connect");
        c.event(Event::Connecting(String::new()));
        c.event(Event::Connected);
        while rx.try_recv().is_ok() {}
        let soon = now + Duration::from_secs(3);
        assert_eq!(c.route_changed(soon), WakeAction::Probed);
        assert_eq!((c.phase, next(&mut rx)), (Phase::Online, "check"));
    }

    #[test]
    fn ignored_phase_does_not_burn_wake_holdoff_and_online_probes() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        c.connection = Some(Connection {
            url: "https://offline.example.test".into(),
            profile: "default".into(),
            oauth: false,
            token: "synthetic".into(),
        });
        let t0 = Instant::now();
        c.phase = Phase::Connecting;
        assert_eq!(
            c.handle_wake(WakeSignal::PowerResume, t0),
            WakeAction::Ignored
        );
        // Transitioning to retryable Lost 1s later must still redial instead of
        // being held off by the ignored wake during Connecting.
        c.phase = Phase::Lost;
        c.recovery.retryable = true;
        assert_eq!(
            c.handle_wake(WakeSignal::NetworkOnline, t0 + Duration::from_secs(1)),
            WakeAction::Reconnected
        );
        assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
        // Within the 15s holdoff, another forced wake is ignored.
        c.phase = Phase::Lost;
        assert_eq!(
            c.handle_wake(WakeSignal::PowerResume, t0 + Duration::from_secs(5)),
            WakeAction::Ignored
        );
        // After 15s, non-retryable Lost stays ignored.
        c.recovery.retryable = false;
        assert_eq!(
            c.handle_wake(WakeSignal::PowerResume, t0 + Duration::from_secs(20)),
            WakeAction::Ignored
        );
        // Online probes liveness and coalesces paired focus/visibility within 250ms.
        c.phase = Phase::Online;
        assert_eq!(
            c.handle_wake(WakeSignal::Visibility, t0 + Duration::from_secs(21)),
            WakeAction::Probed
        );
        assert!(matches!(rx.try_recv(), Ok(Command::ProbeLiveness)));
        assert_eq!(
            c.handle_wake(
                WakeSignal::WindowFocus,
                t0 + Duration::from_secs(21) + Duration::from_millis(100)
            ),
            WakeAction::Ignored
        );
        // Online PowerResume probes without consuming the 15s reconnect holdoff.
        assert_eq!(
            c.handle_wake(WakeSignal::PowerResume, t0 + Duration::from_secs(40)),
            WakeAction::Probed
        );
        assert!(matches!(rx.try_recv(), Ok(Command::ProbeLiveness)));
        c.phase = Phase::Lost;
        c.recovery.retryable = true;
        assert_eq!(
            c.handle_wake(WakeSignal::NetworkOnline, t0 + Duration::from_secs(42)),
            WakeAction::Reconnected
        );
        assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
        // Unconnectable Lost states (one_use or missing connection) do not dial or burn holdoff.
        c.phase = Phase::Lost;
        c.recovery.retryable = true;
        c.one_use = true;
        assert_eq!(
            c.handle_wake(WakeSignal::PowerResume, t0 + Duration::from_secs(60)),
            WakeAction::Ignored
        );
        c.one_use = false;
        c.connection = None;
        assert_eq!(
            c.handle_wake(WakeSignal::PowerResume, t0 + Duration::from_secs(60)),
            WakeAction::Ignored
        );
        c.connection = Some(Connection {
            url: "https://offline.example.test".into(),
            profile: "default".into(),
            oauth: false,
            token: "synthetic".into(),
        });
        assert_eq!(
            c.handle_wake(WakeSignal::PowerResume, t0 + Duration::from_secs(61)),
            WakeAction::Reconnected
        );
    }

    #[test]
    fn manual_retry_and_wake_clear_escalation_and_nudge_parked_slots() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "https://offline.example.test".into(),
            profile: "default".into(),
            oauth: false,
            token: "synthetic".into(),
        });
        let _ = rx.try_recv();
        c.event(Event::Connecting(String::new()));
        c.event(Event::Disconnected("Gateway TLS error".into()));
        assert!(!c.recovery.retryable && c.recovery.escalated);
        assert!(c.tab_can_manual_retry(&c.tabs[0]));
        assert!(c.can_force_reconnect());
        let v0 = c.tabs[0].view_id;
        assert!(c.retry_tab_connection(v0));
        assert!(!c.recovery.escalated && c.recovery.failing_since.is_none());
        assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));

        // Wake clears escalation/failing_since on retryable Lost and nudges parked lost slots.
        c.event(Event::Connecting(String::new()));
        c.event(Event::Connected);
        while rx.try_recv().is_ok() {}
        c.set_agents_for_test(vec!["default".into(), "beta".into()]);
        let beta = c.ensure_agent("beta").expect("beta slot");
        let Command::Fork {
            commands: mut brx, ..
        } = rx.try_recv().unwrap()
        else {
            panic!("expected fork")
        };
        let _ = brx.try_recv();
        c.event(Event::Agent {
            slot: beta,
            event: Box::new(Event::Connecting(String::new())),
        });
        c.event(Event::Agent {
            slot: beta,
            event: Box::new(Event::Disconnected(
                "Gateway closed the connection (code 1000)".into(),
            )),
        });
        c.parked.get_mut(&beta).unwrap().recovery.escalated = true;
        let t0 = Instant::now();
        assert_eq!(
            c.handle_wake(WakeSignal::WindowFocus, t0),
            WakeAction::Probed
        );
        assert!(matches!(rx.try_recv(), Ok(Command::ProbeLiveness)));
        assert!(matches!(brx.try_recv(), Ok(Command::Connect(_))));
        assert!(!c.parked[&beta].recovery.escalated);
        assert!(c.parked[&beta].recovery.failing_since.is_none());

        c.event(Event::Disconnected("Gateway stopped responding".into()));
        c.recovery.escalated = true;
        assert!(c.recovery.failing_since.is_some());
        assert_eq!(
            c.handle_wake(WakeSignal::Visibility, t0 + Duration::from_secs(1)),
            WakeAction::Reconnected
        );
        assert!(!c.recovery.escalated && c.recovery.failing_since.is_none());
        assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
    }
}
