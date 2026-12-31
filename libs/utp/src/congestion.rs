//! How much to send and how long to wait: LEDBAT (RFC 6817), which yields to other traffic as
//! soon as the queue it builds delays packets, and the retransmission timeout (RFC 6298).

use crate::Micros;
use crate::connection::PACKET;

/// The queuing delay LEDBAT settles at.
const TARGET: i64 = 100_000;
/// The most the window grows by in a round trip; the same as in libutp, so that neither side
/// starves the other on a shared link.
const GROWTH: i64 = 3000;
const MIN_WINDOW: usize = 2 * PACKET;
const INITIAL_WINDOW: usize = 10 * PACKET;
/// Far above what the send buffer lets out; only keeps the arithmetic small.
const MAX_WINDOW: usize = 1 << 24;

const MINUTE: Micros = 60_000_000;
const MIN_TIMEOUT: Micros = 500_000;
const MAX_TIMEOUT: Micros = 16_000_000;

pub struct Ledbat {
    window: usize,
    /// Below it the window doubles every round trip.
    threshold: usize,
    /// The least delay of each of the last minutes, the current one first. The clocks of the two
    /// sides differ and drift, so an old minimum must be forgotten.
    base: [u32; 10],
    minute: Micros,
    /// The last delays: the least of them is not a delay of the receiver's own scheduling.
    recent: [u32; 4],
    samples: usize,
}

/// The earlier of two readings of a clock that wraps.
fn least(a: u32, b: u32) -> u32 {
    if (a.wrapping_sub(b) as i32) < 0 { a } else { b }
}

impl Ledbat {
    pub fn new() -> Ledbat {
        Ledbat {
            window: INITIAL_WINDOW,
            threshold: usize::MAX,
            base: [0; 10],
            minute: 0,
            recent: [0; 4],
            samples: 0,
        }
    }

    pub fn window(&self) -> usize {
        self.window
    }

    /// Takes the delay a packet of the peer reports and returns how much of it is queuing. Zero
    /// is what a peer reports before it has a delay to report.
    fn queuing(&mut self, delay: u32, now: Micros) -> i64 {
        if delay == 0 {
            return 0;
        }
        if self.samples == 0 {
            (self.base, self.recent, self.minute) = ([delay; 10], [delay; 4], now);
        }
        if now - self.minute >= MINUTE {
            self.base.rotate_right(1);
            self.base[0] = delay;
            self.minute = now;
        }
        self.base[0] = least(self.base[0], delay);
        self.recent[self.samples % 4] = delay;
        self.samples += 1;
        let base = self.base.into_iter().reduce(least).unwrap_or(delay);
        let current = self.recent.into_iter().reduce(least).unwrap_or(delay);
        i64::from(current.wrapping_sub(base) as i32).max(0)
    }

    /// `bytes` have been acknowledged. `full`: the window was what held more from being sent.
    pub fn acked(&mut self, bytes: usize, delay: u32, full: bool, now: Micros) {
        let queuing = self.queuing(delay, now);
        if self.window < self.threshold {
            if queuing < TARGET / 2 {
                if full {
                    self.window = (self.window + bytes).min(MAX_WINDOW);
                }
                return;
            }
            self.threshold = self.window;
        }
        let window = self.window as i64;
        let off = (TARGET - queuing).max(-TARGET);
        if off < 0 || full {
            // `bytes` never exceed the send buffer, so the product stays far below 2^63.
            let change = GROWTH * bytes as i64 / window * off / TARGET;
            self.window = (window + change).clamp(MIN_WINDOW as i64, MAX_WINDOW as i64) as usize;
        }
    }

    pub fn lost(&mut self) {
        self.window = (self.window / 2).max(MIN_WINDOW);
        self.threshold = self.window;
    }

    pub fn timed_out(&mut self) {
        self.threshold = (self.window / 2).max(MIN_WINDOW);
        self.window = MIN_WINDOW;
    }
}

pub struct RoundTrip {
    smooth: Micros,
    variance: Micros,
    pub least: Micros,
}

impl RoundTrip {
    pub fn new() -> RoundTrip {
        RoundTrip {
            smooth: 0,
            variance: 0,
            least: Micros::MAX,
        }
    }

    /// The mean of the last round trips; 0 before the first.
    pub fn smooth(&self) -> Micros {
        self.smooth
    }

    pub fn sample(&mut self, rtt: Micros) {
        if self.least == Micros::MAX {
            (self.smooth, self.variance) = (rtt, rtt / 2);
        } else {
            self.variance = (3 * self.variance + self.smooth.abs_diff(rtt)) / 4;
            self.smooth = (7 * self.smooth + rtt) / 8;
        }
        self.least = self.least.min(rtt);
    }

    /// How long to wait for an acknowledgment after `timeouts` of them in a row.
    pub fn timeout(&self, timeouts: u32) -> Micros {
        let once = match self.least {
            Micros::MAX => 2 * MIN_TIMEOUT,
            _ => (self.smooth + 4 * self.variance).max(MIN_TIMEOUT),
        };
        once.saturating_mul(1 << timeouts.min(16)).min(MAX_TIMEOUT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The delays are differences of two clocks: any number, and they wrap.
    #[test]
    fn only_the_delay_above_the_base_counts() {
        for offset in [0, 1 << 31, u32::MAX - 5000] {
            let at = |delay: u32| offset.wrapping_add(delay);
            let mut ledbat = Ledbat::new();
            ledbat.queuing(at(20_000), 0);
            assert_eq!(ledbat.queuing(at(10_000), 1), 0);
            for now in 2..5 {
                ledbat.queuing(at(70_000), now);
            }
            assert_eq!(ledbat.queuing(at(80_000), 5), 60_000, "offset {offset}");
            let late = (1..=11).map(|i| ledbat.queuing(at(90_000), i * MINUTE + 5));
            assert_eq!(late.last(), Some(0), "the old base is still there");
        }
    }

    #[test]
    fn the_window_grows_below_the_target_and_shrinks_above() {
        let mut ledbat = Ledbat::new();
        ledbat.acked(PACKET, 7, true, 0);
        assert_eq!(ledbat.window(), INITIAL_WINDOW + PACKET);
        ledbat.lost();
        let start = ledbat.window();
        ledbat.acked(start, 7, false, 1);
        assert_eq!(ledbat.window(), start, "grew without being full");
        ledbat.acked(start, 7, true, 2);
        let grown = ledbat.window();
        assert!(grown > start && grown <= start + GROWTH as usize);
        for now in 3..99 {
            ledbat.acked(grown, 300_000, true, now);
        }
        assert_eq!(ledbat.window(), MIN_WINDOW);
    }

    #[test]
    fn the_timeout_follows_the_round_trip_and_doubles() {
        let mut rtt = RoundTrip::new();
        assert_eq!(rtt.timeout(0), 1_000_000);
        rtt.sample(1_000);
        assert_eq!(rtt.timeout(0), MIN_TIMEOUT);
        assert_eq!(rtt.timeout(2), 4 * MIN_TIMEOUT);
        assert_eq!(rtt.timeout(u32::MAX), MAX_TIMEOUT);
        (0..100).for_each(|_| rtt.sample(700_000));
        assert!((700_000..710_000).contains(&rtt.timeout(0)));
    }
}
