use std::time::Duration;

/// The wait between two attempts of a path: exponential from `initial`, at most `max`, with
/// jitter so that many devices do not retry in step.
#[derive(Debug, Clone, Copy)]
pub struct Backoff {
    initial: Duration,
    max: Duration,
    jitter: fn() -> f64,
}

impl Backoff {
    /// `jitter` returns a number from 0 to 1: 1 waits the full exponential time, 0 half of it.
    pub const fn new(initial: Duration, max: Duration, jitter: fn() -> f64) -> Self {
        Self {
            initial,
            max,
            jitter,
        }
    }

    /// The wait after `attempts` failed attempts (at least one): between half of the exponential
    /// time and all of it, never below `initial` and never above `max`.
    pub fn delay(&self, attempts: u32) -> Duration {
        let doublings = attempts.saturating_sub(1).min(32);
        let exponential = self
            .initial
            .saturating_mul(2_u32.saturating_pow(doublings))
            .min(self.max);
        let jitter = (self.jitter)().clamp(0.0, 1.0);
        exponential.mul_f64(0.5 + 0.5 * jitter).max(self.initial)
    }

    pub const fn max(&self) -> Duration {
        self.max
    }
}

/// Random jitter from the system. Without random bytes the full wait is used.
pub fn system_jitter() -> f64 {
    getrandom::u32().map_or(1.0, |n| f64::from(n) / f64::from(u32::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn full() -> f64 {
        1.0
    }
    const fn none() -> f64 {
        0.0
    }

    #[test]
    fn the_wait_stops_at_the_maximum_and_jitter_stays_within_half_of_it() {
        let seconds = Duration::from_secs;
        let full = Backoff::new(seconds(5), seconds(600), full);
        let low = Backoff::new(seconds(5), seconds(600), none);

        let waits: Vec<_> = [1, 8, 100]
            .iter()
            .map(|&attempts| (full.delay(attempts), low.delay(attempts)))
            .collect();

        assert_eq!(
            waits,
            vec![
                (seconds(5), seconds(5)),
                (seconds(600), seconds(300)),
                (seconds(600), seconds(300)),
            ]
        );
    }
}
