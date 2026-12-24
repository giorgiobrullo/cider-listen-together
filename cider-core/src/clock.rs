//! Estimates the host's clock
//!
//! Playback messages carry the host's wall-clock time. Two computers can
//! easily disagree by seconds, so a listener measures the difference with
//! ping/pong, like NTP: `offset = host_time - (sent + rtt / 2)`. The sample
//! with the shortest round trip is the most accurate one.
//!
//! Our side of the measurement uses a clock that nobody can set, so only a
//! change of the host's clock matters. The next sample reveals that one.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// Number of recent samples to pick the best one from
const SAMPLES: usize = 8;

/// One-way delay assumed until the first pong arrives
const DEFAULT_LATENCY_MS: u64 = 50;

/// Pings that get no answer within this time are forgotten
const PING_TIMEOUT: Duration = Duration::from_secs(10);

/// Disagreement between samples, beyond what their round trips explain, that
/// means the host's clock was changed
const CLOCK_CHANGE_MS: u64 = 250;

/// A message cannot plausibly be older than this when it arrives. If it seems
/// to be, or seems to come from the future, the clock was just changed.
const MAX_TRANSIT_MS: i64 = 10_000;
const MAX_FUTURE_MS: i64 = 1_000;

#[derive(Debug, Clone, Copy)]
struct Sample {
    rtt_ms: u64,
    /// Host's wall clock minus our monotonic clock
    offset_ms: i64,
}

/// Clock of the current host, as seen from here
#[derive(Debug)]
pub struct HostClock {
    start: Instant,
    pending: HashMap<u64, Instant>,
    samples: VecDeque<Sample>,
}

impl Default for HostClock {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            pending: HashMap::new(),
            samples: VecDeque::new(),
        }
    }
}

impl HostClock {
    /// Forget everything (new room or new host)
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Milliseconds on our monotonic clock
    fn local_ms(&self, at: Instant) -> i64 {
        at.duration_since(self.start).as_millis() as i64
    }

    /// Register an outgoing ping. `id` has to be unique.
    pub fn ping_sent(&mut self, id: u64) {
        self.pending.retain(|_, t| t.elapsed() < PING_TIMEOUT);
        self.pending.insert(id, Instant::now());
    }

    /// Handle the host's answer. Returns the round-trip time if it was ours.
    pub fn pong_received(&mut self, id: u64, host_ms: u64) -> Option<u64> {
        let sent = self.pending.remove(&id)?;
        let rtt_ms = sent.elapsed().as_millis() as u64;
        self.add_sample(self.local_ms(sent), host_ms, rtt_ms);
        Some(rtt_ms)
    }

    fn add_sample(&mut self, sent_ms: i64, host_ms: u64, rtt_ms: u64) {
        let offset_ms = host_ms as i64 - (sent_ms + rtt_ms as i64 / 2);
        if let Some(best) = self.best() {
            // Each sample is off by half its round trip at most
            let explained = (rtt_ms + best.rtt_ms) / 2 + CLOCK_CHANGE_MS;
            if offset_ms.abs_diff(best.offset_ms) > explained {
                self.samples.clear();
            }
        }
        if self.samples.len() == SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back(Sample { rtt_ms, offset_ms });
    }

    fn best(&self) -> Option<Sample> {
        self.samples.iter().min_by_key(|s| s.rtt_ms).copied()
    }

    /// Estimated one-way delay to the host
    pub fn latency_ms(&self) -> u64 {
        self.best().map_or(DEFAULT_LATENCY_MS, |s| s.rtt_ms / 2)
    }

    /// Time that has passed since the host stamped a message, which arrived
    /// `since_received` ago. The latter is all we have to go by before the
    /// first measurement.
    pub fn age_ms(&self, stamped_ms: u64, since_received: Duration) -> u64 {
        self.age_at(self.local_ms(Instant::now()), stamped_ms, since_received)
    }

    fn age_at(&self, local_ms: i64, stamped_ms: u64, since_received: Duration) -> u64 {
        let since = since_received.as_millis() as i64;
        self.best()
            .map(|s| local_ms + s.offset_ms - stamped_ms as i64)
            .filter(|age| (since - MAX_FUTURE_MS..=since + MAX_TRANSIT_MS).contains(age))
            .unwrap_or(since + self.latency_ms() as i64)
            .max(0) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: u64 = 1_000_000_000;

    #[test]
    fn clock_skew_does_not_change_the_age() {
        for skew in [0, 10_000, 86_400_000] {
            let mut clock = HostClock::default();
            // ping at 1000, 80 ms round trip
            clock.add_sample(1_000, HOST + 1_040 + skew, 80);
            // stamped by the host 500 ms before 2000
            assert_eq!(
                clock.age_at(2_000, HOST + 1_500 + skew, Duration::ZERO),
                500
            );
        }
    }

    #[test]
    fn shortest_round_trip_wins() {
        let mut clock = HostClock::default();
        clock.add_sample(1_000, HOST + 1_900, 1_000); // delayed on one leg
        clock.add_sample(5_000, HOST + 5_010, 20);
        assert_eq!(clock.latency_ms(), 10);
        assert_eq!(clock.age_at(6_300, HOST + 6_000, Duration::ZERO), 300);
    }

    #[test]
    fn without_samples_the_clock_is_not_trusted() {
        let clock = HostClock::default();
        let age = clock.age_at(9_999_999, HOST, Duration::from_millis(200));
        assert_eq!(age, 200 + DEFAULT_LATENCY_MS);
    }

    #[test]
    fn a_changed_host_clock_is_noticed() {
        for jump in [-3_600_000i64, 3_600_000] {
            let mut clock = HostClock::default();
            clock.add_sample(1_000, HOST + 1_010, 20);
            let host = |ms: i64| (HOST as i64 + jump + ms) as u64;
            // Before the next pong: no absurd age
            assert_eq!(clock.age_at(2_000, host(1_990), Duration::ZERO), 10);
            // After it: exact again, although its round trip is longer
            clock.add_sample(3_000, host(3_050), 100);
            assert_eq!(clock.age_at(4_000, host(3_800), Duration::ZERO), 200);
        }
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
