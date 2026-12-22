//! The room clock: the relay's clock (in a LAN jam, the creator's), which every app estimates from
//! pings the way NTP does, so that "start at room time T" means the same moment everywhere.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Pings remembered, and how many of the quickest of them count.
const KEPT: usize = 32;
const BEST: usize = 8;

/// The room clock as far as something needs to read it.
pub trait RoomClock {
    /// Room time minus local time in µs; `None` before the first ping came back.
    fn offset(&self) -> Option<i64>;
    fn base(&self) -> Instant;

    fn local_us(&self, at: Instant) -> u64 {
        u64::try_from(at.saturating_duration_since(self.base()).as_micros()).unwrap_or(u64::MAX)
    }

    fn room_now(&self, now: Instant) -> Option<u64> {
        Some(self.local_us(now).saturating_add_signed(self.offset()?))
    }

    /// When room time `room_us` happens here.
    fn to_instant(&self, room_us: u64) -> Option<Instant> {
        let local = i128::from(room_us) - i128::from(self.offset()?);
        let local = u64::try_from(local.max(0)).unwrap_or(u64::MAX);
        Some(self.base() + Duration::from_micros(local))
    }
}

pub struct Clock {
    /// (round trip, offset) in µs, newest last.
    samples: VecDeque<(u64, i64)>,
    base: Instant,
    offset: Option<i64>,
    one_way_ms: Option<u32>,
}

/// A copy of what a [`Clock`] knows, for the app.
#[derive(Clone, Copy, Debug)]
pub struct ClockView {
    base: Instant,
    offset: Option<i64>,
}

impl Default for ClockView {
    /// Nothing measured yet.
    fn default() -> Self {
        Self { base: Instant::now(), offset: None }
    }
}

impl RoomClock for Clock {
    fn offset(&self) -> Option<i64> {
        self.offset
    }
    fn base(&self) -> Instant {
        self.base
    }
}

impl RoomClock for ClockView {
    fn offset(&self) -> Option<i64> {
        self.offset
    }
    fn base(&self) -> Instant {
        self.base
    }
}

impl Clock {
    pub fn new() -> Self {
        Self { samples: VecDeque::with_capacity(KEPT), base: Instant::now(), offset: None, one_way_ms: None }
    }

    pub fn view(&self) -> ClockView {
        ClockView { base: self.base, offset: self.offset }
    }

    pub fn local_us(&self, at: Instant) -> u64 {
        RoomClock::local_us(self, at)
    }

    /// A ping came back: sent and received on the local clock, `server` on the room clock (µs).
    pub fn sample(&mut self, sent: u64, server: u64, received: u64) {
        let Some(rtt) = received.checked_sub(sent) else { return };
        let midpoint = i128::from(sent) + i128::from(rtt / 2);
        let Ok(offset) = i64::try_from(i128::from(server) - midpoint) else { return };
        if self.samples.len() == KEPT {
            self.samples.pop_front();
        }
        self.samples.push_back((rtt, offset));
        let mut quick: Vec<(u64, i64)> = self.samples.iter().copied().collect();
        quick.sort_unstable_by_key(|s| s.0);
        quick.truncate(BEST);
        let n = i64::try_from(quick.len()).unwrap_or(1);
        self.offset = Some(quick.iter().map(|s| s.1).sum::<i64>() / n);
        self.one_way_ms = quick.first().map(|s| u32::try_from(s.0 / 2 / 1000).unwrap_or(u32::MAX));
    }

    pub fn offset(&self) -> Option<i64> {
        self.offset
    }

    /// The relay's clock started anew (it was restarted): what was measured no longer holds.
    pub fn forget(&mut self) {
        self.samples.clear();
        self.offset = None;
        self.one_way_ms = None;
    }

    /// Half the quickest round trip, in ms.
    pub fn one_way_ms(&self) -> Option<u32> {
        self.one_way_ms
    }

    pub fn room_now(&self, now: Instant) -> Option<u64> {
        RoomClock::room_now(self, now)
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ping that took `rtt` µs, sent at local `sent`, with the room clock `ahead` µs ahead,
    /// `share` of the trip spent on the way there.
    fn ping(c: &mut Clock, sent: u64, rtt: u64, ahead: i64, share: f64) {
        let there = (rtt as f64 * share) as u64;
        let server = (sent + there).checked_add_signed(ahead).unwrap();
        c.sample(sent, server, sent + rtt);
    }

    #[test]
    fn symmetric_delay_gives_the_exact_offset() {
        let mut c = Clock::new();
        ping(&mut c, 10_000_000, 20_000, 5_000_000, 0.5);
        assert_eq!(c.offset(), Some(5_000_000));
        assert_eq!(c.one_way_ms(), Some(10));
    }

    #[test]
    fn slow_samples_do_not_spoil_it() {
        let mut c = Clock::new();
        let mut t = 10_000_000;
        for i in 0..28 {
            if i % 3 == 0 && i < 24 {
                ping(&mut c, t, 10_000, -3_000_000, 0.5);
            } else {
                // slow and lopsided: most of the time spent on the way back
                ping(&mut c, t, 400_000, -3_000_000, 0.1);
            }
            t += 1_000_000;
        }
        let off = c.offset().unwrap();
        assert!((off + 3_000_000).abs() < 1_000, "{off}");
    }

    #[test]
    fn instants_and_room_time_round_trip() {
        let mut c = Clock::new();
        let now = Instant::now();
        let local = c.local_us(now);
        ping(&mut c, local, 2_000, 123_456_789, 0.5);
        let room = c.room_now(now).unwrap();
        assert_eq!(room, local + 123_456_789);
        let back = c.to_instant(room).unwrap();
        let diff = if back > now { back - now } else { now - back };
        assert!(diff <= Duration::from_micros(1), "{diff:?}");
    }

    #[test]
    fn nothing_known_without_samples() {
        let mut c = Clock::new();
        assert_eq!(c.offset(), None);
        assert_eq!(c.room_now(Instant::now()), None);
        assert_eq!(c.to_instant(5), None);
        c.sample(10, 5, 9);
        assert_eq!(c.offset(), None, "a pong back before its ping is ignored");
    }

    #[test]
    fn samples_are_bounded() {
        let mut c = Clock::new();
        for i in 0..1000 {
            ping(&mut c, i * 1000, 100, 0, 0.5);
        }
        assert!(c.samples.len() <= 32);
    }
}
