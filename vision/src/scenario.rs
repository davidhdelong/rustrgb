//! A monotonic fault schedule shared by reopened synthetic camera instances.
use std::time::{Duration, Instant};

use serde::Deserialize;

#[derive(Clone, Copy, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Outage {
    pub start_ms: u64,
    pub duration_ms: u64,
}

#[derive(Clone, Debug, Default, Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Faults {
    pub outages: Vec<Outage>,
    pub drop_every: Option<u32>,
}

#[derive(Clone)]
pub struct Scenario {
    started: Instant,
    faults: Faults,
}

impl Scenario {
    pub fn new(started: Instant, faults: Faults) -> Result<Self, &'static str> {
        let mut previous_end = 0;
        if faults.outages.len() > 32 || faults.drop_every.is_some_and(|n| n < 2) {
            return Err("invalid synthetic camera fault schedule");
        }
        for outage in &faults.outages {
            if outage.start_ms < previous_end || !(10..=60_000).contains(&outage.duration_ms) {
                return Err(
                    "synthetic outages must be sorted, non-overlapping and 10–60000 ms long",
                );
            }
            previous_end = outage
                .start_ms
                .checked_add(outage.duration_ms)
                .filter(|&end| end <= 86_400_000)
                .ok_or("synthetic outages must occur within 24 hours")?;
        }
        Ok(Self { started, faults })
    }

    pub fn offline(&self, now: Instant) -> bool {
        let ms = now.saturating_duration_since(self.started).as_millis();
        self.faults.outages.iter().any(|outage| {
            (u128::from(outage.start_ms)..u128::from(outage.start_ms + outage.duration_ms))
                .contains(&ms)
        })
    }

    pub(crate) fn elapsed(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.started)
    }

    pub(crate) fn drop_frame(&self, sequence: u64) -> bool {
        self.faults
            .drop_every
            .is_some_and(|n| sequence != 0 && sequence.is_multiple_of(u64::from(n)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fault_boundaries_and_drop_sequence_are_deterministic() {
        let start = Instant::now();
        let from = |ms| start + Duration::from_millis(ms);
        let test = Scenario::new(
            start,
            Faults {
                outages: vec![Outage {
                    start_ms: 100,
                    duration_ms: 200,
                }],
                drop_every: Some(4),
            },
        )
        .unwrap();
        for (ms, expected) in [(99, false), (100, true), (299, true), (300, false)] {
            assert_eq!(test.offline(from(ms)), expected);
        }
        assert_eq!(
            (0..10).filter(|&i| test.drop_frame(i)).collect::<Vec<_>>(),
            [4, 8]
        );
        assert!(
            Scenario::new(
                start,
                Faults {
                    drop_every: Some(1),
                    ..Faults::default()
                }
            )
            .is_err()
        );
    }
}
