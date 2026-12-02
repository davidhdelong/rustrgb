use serde::Deserialize;
use std::time::Duration;

#[derive(Deserialize)]
pub struct Sample {
    title: String,
    position_ms: u64,
    duration_ms: u64,
    anchor_age_ms: u64,
}

impl Sample {
    pub fn correction(
        &self,
        title: &str,
        duration: f64,
        current: f64,
        age: Duration,
    ) -> Option<f64> {
        if title.is_empty()
            || !self.title.trim().eq_ignore_ascii_case(title.trim())
            || age > Duration::from_millis(500)
            || self.anchor_age_ms > 30_000
            || (self.duration_ms != 0 && (self.duration_ms as f64 / 1000.0 - duration).abs() > 5.0)
        {
            return None;
        }
        let position = self.position_ms as f64 / 1000.0 + age.as_secs_f64();
        let error = position - current;
        (position <= duration + 0.5 && error.abs() <= 1.5).then(|| {
            if error.abs() < 0.035 {
                0.0
            } else {
                error.clamp(-0.15, 0.15)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_matching_fresh_timing_and_rejects_an_implausible_jump() {
        let mut sample = Sample {
            title: "Avatar".into(),
            position_ms: 65_090,
            duration_ms: 7_000_000,
            anchor_age_ms: 250,
        };
        let age = Duration::ZERO;
        assert!((sample.correction("Avatar", 7000.0, 65.0, age).unwrap() - 0.09).abs() < 0.001);
        assert!(
            sample
                .correction("Other movie", 7000.0, 65.0, age)
                .is_none()
        );
        sample.position_ms = 3_000;
        assert!(sample.correction("Avatar", 7000.0, 65.0, age).is_none());
    }
}
