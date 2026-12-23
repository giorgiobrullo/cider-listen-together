//! Estimates the host's clock
//!
//! Playback messages carry the host's wall-clock time. Two computers can
//! easily disagree by seconds, so a listener measures the difference with
//! ping/pong, like NTP: `offset = host_time - (sent + rtt / 2)`. The sample
//! with the shortest round trip is the most accurate one.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// Number of recent samples to pick the best one from
const SAMPLES: usize = 8;

/// One-way delay assumed until the first pong arrives
const DEFAULT_LATENCY_MS: u64 = 50;

/// Pings that get no answer within this time are forgotten
const PING_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy)]
struct Sample {
    rtt_ms: u64,
    offset_ms: i64,
}

/// Clock of the current host, as seen from here
#[derive(Debug, Default)]
pub struct HostClock {
    pending: HashMap<u64, Instant>,
    samples: VecDeque<Sample>,
}

impl HostClock {
    /// Forget everything (new room or new host)
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Whether at least one measurement is in
    pub fn is_synced(&self) -> bool {
        !self.samples.is_empty()
    }

    /// Register an outgoing ping. `now_ms` identifies it.
    pub fn ping_sent(&mut self, now_ms: u64) {
        self.pending.retain(|_, t| t.elapsed() < PING_TIMEOUT);
        self.pending.insert(now_ms, Instant::now());
    }

    /// Handle the host's answer. Returns the round-trip time if it was ours.
    pub fn pong_received(&mut self, ping_ms: u64, host_ms: u64) -> Option<u64> {
        let rtt_ms = self.pending.remove(&ping_ms)?.elapsed().as_millis() as u64;
        self.add_sample(ping_ms, host_ms, rtt_ms);
        Some(rtt_ms)
    }

    fn add_sample(&mut self, ping_ms: u64, host_ms: u64, rtt_ms: u64) {
        if self.samples.len() == SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back(Sample {
            rtt_ms,
            offset_ms: host_ms as i64 - (ping_ms + rtt_ms / 2) as i64,
        });
    }

    fn best(&self) -> Option<Sample> {
        self.samples.iter().min_by_key(|s| s.rtt_ms).copied()
    }

    /// Estimated one-way delay to the host
    pub fn latency_ms(&self) -> u64 {
        self.best().map_or(DEFAULT_LATENCY_MS, |s| s.rtt_ms / 2)
    }

    /// Time that has passed since the host stamped a message.
    ///
    /// `now_ms` is our clock, `since_received` the time since the message
    /// arrived. The latter is all we have before the first measurement.
    pub fn age_ms(&self, stamped_ms: u64, now_ms: u64, since_received: Duration) -> u64 {
        match self.best() {
            Some(s) => (now_ms as i64 + s.offset_ms)
                .saturating_sub(stamped_ms as i64)
                .max(0) as u64,
            None => since_received.as_millis() as u64 + DEFAULT_LATENCY_MS,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_skew_does_not_change_the_age() {
        for skew in [-10_000i64, 0, 10_000] {
            let mut clock = HostClock::default();
            // ping at 1_000_000, 80 ms round trip, host clock is off by `skew`
            clock.add_sample(1_000_000, (1_000_040 + skew) as u64, 80);
            // stamped by the host 500 ms (true time) before now
            let stamped = (1_001_000 - 500 + skew) as u64;
            assert_eq!(clock.age_ms(stamped, 1_001_000, Duration::ZERO), 500);
        }
    }

    #[test]
    fn shortest_round_trip_wins() {
        let mut clock = HostClock::default();
        clock.add_sample(1_000, 1_900, 1_000); // delayed on one leg
        clock.add_sample(5_000, 5_010, 20);
        assert_eq!(clock.latency_ms(), 10);
        assert_eq!(clock.age_ms(6_000, 6_300, Duration::ZERO), 300);
    }

    #[test]
    fn without_samples_the_clock_is_not_trusted() {
        let clock = HostClock::default();
        let age = clock.age_ms(0, 9_999_999, Duration::from_millis(200));
        assert_eq!(age, 200 + DEFAULT_LATENCY_MS);
    }

    #[test]
    fn unknown_pong_is_ignored() {
        let mut clock = HostClock::default();
        clock.ping_sent(1);
        assert!(clock.pong_received(2, 2).is_none());
        assert!(clock.pong_received(1, 1).is_some());
        assert!(clock.pong_received(1, 1).is_none());
    }
}
