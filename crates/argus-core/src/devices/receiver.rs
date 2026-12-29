use super::{Battery, Connection};
use std::time::{Duration, Instant};

// 373B:10C9, vendor collection FF02:0002, output report 8.
// Only the battery request is supported; no configuration reports.
pub(super) const QUERY: [u8; 17] = [8, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x49];

pub(super) fn parse(reply: &[u8], now: Instant) -> Option<Battery> {
    if reply.len() != 17
        || !reply.starts_with(&[8, 4])
        || reply.iter().copied().fold(0u8, u8::wrapping_add) != 0x55
        || reply[6] > 100
        || reply[7] > 1
    {
        return None;
    }
    let mv = u16::from_be_bytes([reply[8], reply[9]]);
    (mv != 0).then_some(Battery {
        percent: reply[6],
        charging: Some(reply[7] == 1),
        millivolts: Some(mv),
        measured: now,
    })
}

#[derive(Default)]
pub(super) struct Receiver {
    last: Option<(Instant, Option<Battery>)>,
    failures: u8,
    slow_reply: bool,
}
impl Receiver {
    // When idle the radio can reply only once per ~1024 ms. One pending
    // read across that window costs less than several cancelled requests.
    pub(super) fn read_ms(&self) -> u32 {
        match self.failures {
            3.. => 350,
            0 if self.slow_reply => 850,
            // A 400 ms enumeration read timed out before the first reply.
            1 if self.last.is_some_and(|(_, b)| b.is_none()) => 660,
            _ => 205,
        }
    }

    pub(super) fn active_delay(&self) -> Duration {
        Duration::from_millis(match self.failures {
            0 => 220,
            1 | 2 => 10,
            _ => 100,
        })
    }

    pub(super) fn probe(
        &mut self,
        now: Instant,
        battery: Option<Battery>,
    ) -> (Connection, Option<Battery>) {
        let previous = self.last.and_then(|(_, b)| b);
        if let Some(b) = battery {
            self.slow_reply = previous.is_none_or(|old| {
                b.measured.saturating_duration_since(old.measured) >= Duration::from_millis(500)
            });
            self.failures = 0;
        } else {
            self.failures = self.failures.saturating_add(1);
            if self.slow_reply
                && previous.is_some_and(|old| {
                    now.saturating_duration_since(old.measured) >= Duration::from_millis(1040)
                })
            {
                self.failures = 3;
            }
            if self.failures < 3 {
                return match self.last.and_then(|(_, b)| b) {
                    Some(b) => (Connection::Connected, Some(b)),
                    None => (Connection::Unresponsive, None),
                };
            }
        }
        self.last = Some((now, battery));
        (
            if battery.is_some() {
                Connection::Connected
            } else {
                Connection::Disconnected
            },
            battery,
        )
    }

    pub(super) fn invalidate(&mut self) {
        self.last = None;
    }

    /// A receiver asleep through two background scans may need the first
    /// request to wake. Give it one prompt confirmation on return.
    pub(super) fn resume(&mut self) {
        self.invalidate();
        self.failures = 0;
    }

    pub(super) fn sample(
        &mut self,
        now: Instant,
        query: impl FnOnce() -> Option<Battery>,
    ) -> (Connection, Option<Battery>) {
        // The dongle stays enumerated when the mouse changes radio mode.
        // Confirm one miss promptly, then limit requests while it is asleep.
        let interval = Duration::from_secs(match self.failures {
            0 => 4,
            1 => 2,
            _ => 8,
        });
        if self
            .last
            .is_none_or(|(then, _)| now.saturating_duration_since(then) >= interval)
        {
            let battery = query();
            self.slow_reply = battery.is_some();
            self.failures = if battery.is_some() {
                0
            } else {
                self.failures.saturating_add(1)
            };
            self.last = Some((now, battery));
        }
        match self.last.and_then(|(_, b)| b) {
            Some(b) => (Connection::Connected, Some(b)),
            None if self.failures >= 2 => (Connection::Disconnected, None),
            None => (Connection::Unresponsive, None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn report(percent: u8, charging: u8, mv: u16) -> [u8; 17] {
        let mut bytes = QUERY;
        bytes[6] = percent;
        bytes[7] = charging;
        bytes[8..10].copy_from_slice(&mv.to_be_bytes());
        bytes[16] = bytes[..16]
            .iter()
            .fold(0x55u8, |sum, b| sum.wrapping_sub(*b));
        bytes
    }
    #[test]
    fn active_probe_tolerates_radio_sleep_and_recovers_on_first_reply() {
        let t = Instant::now();
        let mut rx = Receiver::default();
        let b = parse(&report(70, 0, 3900), t);
        let online = (Connection::Connected, b);
        assert_eq!(rx.probe(t, b), online);
        for _ in 0..2 {
            assert_eq!(rx.probe(t, None), online);
            assert_eq!(rx.active_delay(), Duration::from_millis(10));
        }
        assert_eq!(rx.probe(t, b), online);
        for _ in 0..2 {
            assert_eq!(rx.probe(t, None), online);
        }
        assert_eq!(rx.probe(t, None), (Connection::Disconnected, None));
        assert_eq!(rx.active_delay(), Duration::from_millis(100));
        assert_eq!(rx.probe(t, b), online);
        assert_eq!(rx.active_delay(), Duration::from_millis(220));
    }
    #[test]
    fn active_timeouts_fit_within_one_second() {
        let t = Instant::now();
        let mut rx = Receiver::default();
        rx.probe(t, parse(&report(70, 0, 3900), t));
        let t = t + Duration::from_millis(230);
        rx.probe(t, parse(&report(70, 0, 3900), t));
        let mut elapsed = Duration::ZERO;
        for _ in 0..3 {
            elapsed += rx.active_delay() + Duration::from_millis(rx.read_ms().into());
            rx.probe(t + elapsed, None);
        }
        assert!(elapsed < Duration::from_millis(900));
        assert!(
            rx.active_delay() + Duration::from_millis(rx.read_ms().into())
                < Duration::from_millis(500)
        );
    }
    #[test]
    fn idle_radio_gets_one_full_wake_window() {
        let t = Instant::now();
        let mut rx = Receiver::default();
        let reply = |at| parse(&report(70, 0, 3900), at);
        rx.sample(t, || reply(t));
        let wake = t + Duration::from_millis(1024);
        let window = rx.active_delay() + Duration::from_millis(rx.read_ms().into());
        assert!(window >= wake - t && window <= Duration::from_millis(1100));
        assert_eq!(rx.probe(wake, reply(wake)).0, Connection::Connected);
        assert_eq!(rx.probe(wake + window, None).0, Connection::Disconnected);
        assert_eq!(rx.read_ms(), 350);
    }
    #[test]
    fn validates_frames() {
        let t = Instant::now();
        assert_eq!(QUERY.iter().copied().fold(0u8, u8::wrapping_add), 0x55);
        let mut r = report(0, 1, 3300);
        let b = parse(&r, t).unwrap();
        assert_eq!(
            (b.percent, b.charging, b.millivolts),
            (0, Some(true), Some(3300))
        );
        r[6] = 1;
        assert!(parse(&r, t).is_none());
        for invalid in [report(101, 0, 3900), report(80, 0, 0), report(50, 2, 3900)] {
            assert!(parse(&invalid, t).is_none());
        }
        assert!(parse(&r[..9], t).is_none());
    }
    #[test]
    fn coming_back_from_idle_gives_a_sleeping_receiver_a_prompt_retry() {
        let t = Instant::now();
        let mut rx = Receiver::default();
        rx.sample(t, || None);
        let later = t + Duration::from_secs(120);
        assert_eq!(rx.sample(later, || None).0, Connection::Disconnected);
        rx.resume();
        assert_eq!(rx.sample(later, || None).0, Connection::Unresponsive);
        let wake = later + Duration::from_secs(2);
        assert_eq!(
            rx.sample(wake, || parse(&report(64, 0, 3888), wake)).0,
            Connection::Connected
        );
    }
    #[test]
    fn explicit_refresh_does_not_reuse_a_success_or_backoff() {
        let t = Instant::now();
        let ok = || parse(&report(70, 0, 3900), t);
        let mut rx = Receiver::default();
        assert_eq!(rx.sample(t, ok).0, Connection::Connected);
        rx.invalidate();
        assert_eq!(rx.sample(t, || None), (Connection::Unresponsive, None));
        rx.invalidate();
        assert_eq!(rx.sample(t, ok).0, Connection::Connected);
    }
    #[test]
    fn sleep_invalidates_then_backs_off_and_recovers() {
        let t = Instant::now();
        let mut rx = Receiver::default();
        let at = |secs| t + Duration::from_secs(secs);
        let ok = || parse(&report(70, 0, 3900), t);
        assert_eq!(rx.sample(t, ok).0, Connection::Connected);
        assert_eq!(rx.sample(at(3), || panic!()).1, ok());
        assert_eq!(rx.sample(at(4), || None), (Connection::Unresponsive, None));
        assert_eq!(rx.sample(at(5), || panic!()).1, None);
        assert_eq!(rx.sample(at(6), || None), (Connection::Disconnected, None));
        assert_eq!(rx.sample(at(13), || panic!()).1, None);
        assert_eq!(rx.sample(at(14), ok).0, Connection::Connected);
        assert_eq!(rx.sample(at(18), || None).0, Connection::Unresponsive);
        assert_eq!(rx.sample(at(20), ok).0, Connection::Connected);
    }
}
