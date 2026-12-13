//! Output behavior while capture is offline.
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum LossPolicy {
    #[default]
    Release,
    Hold {
        duration_ms: u16,
    },
    Fade {
        duration_ms: u16,
    },
}

impl LossPolicy {
    pub fn validate(self) -> Result<(), &'static str> {
        match self {
            Self::Hold { duration_ms } | Self::Fade { duration_ms }
                if !(50..=2000).contains(&duration_ms) =>
            {
                Err("camera loss duration must be between 50 and 2000 ms")
            }
            _ => Ok(()),
        }
    }

    pub(crate) fn duration(self) -> Duration {
        let ms = match self {
            Self::Release => 0,
            Self::Hold { duration_ms } | Self::Fade { duration_ms } => duration_ms,
        };
        Duration::from_millis(u64::from(ms))
    }

    pub(crate) fn sample(self, elapsed: Duration, last: &[[u8; 3]], frame: &mut [[u8; 3]]) {
        let remaining = match self {
            Self::Fade { .. } => {
                let duration = self.duration();
                duration.saturating_sub(elapsed).as_secs_f32() / duration.as_secs_f32()
            }
            _ => 1.0,
        };
        for (dst, color) in frame.iter_mut().zip(last) {
            *dst = color.map(|channel| (f32::from(channel) * remaining).round() as u8);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShutdownPolicy {
    #[default]
    Release,
    ControllerTimeout,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loss_policies_scale_against_the_last_complete_frame() {
        let color = [[250, 100, 0]];
        let mut frame = [[0; 3]];
        let hold = LossPolicy::Hold { duration_ms: 100 };
        hold.sample(Duration::from_millis(50), &color, &mut frame);
        assert_eq!(frame, color);
        let fade = LossPolicy::Fade { duration_ms: 100 };
        fade.sample(Duration::from_millis(50), &color, &mut frame);
        assert_eq!(frame, [[125, 50, 0]]);
        fade.sample(Duration::from_millis(100), &color, &mut frame);
        assert_eq!(frame, [[0; 3]]);
        assert!(LossPolicy::Fade { duration_ms: 0 }.validate().is_err());
    }
}
