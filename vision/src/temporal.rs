use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::{color::luminance, synthetic::Rgb};

#[derive(Clone, Copy, Debug, Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Timing {
    pub attack_ms: f32,
    pub decay_ms: f32,
    pub scene_threshold: f32,
    pub dark_multiplier: f32,
    pub suppress_flashes: bool,
    pub screen_off_ms: u32,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            attack_ms: 25.,
            decay_ms: 45.,
            scene_threshold: 0.28,
            dark_multiplier: 1.5,
            suppress_flashes: false,
            screen_off_ms: 800,
        }
    }
}

pub struct Filter {
    settings: Timing,
    output: Vec<Option<Rgb>>,
    previous: Vec<Option<Rgb>>,
    last: Option<Instant>,
    dark_since: Option<Instant>,
}

impl Filter {
    pub fn new(settings: Timing, zones: usize) -> Result<Self, &'static str> {
        if !(0.0..=2000.).contains(&settings.attack_ms)
            || !(0.0..=2000.).contains(&settings.decay_ms)
            || !(0.01..=1.).contains(&settings.scene_threshold)
            || !(1.0..=8.).contains(&settings.dark_multiplier)
            || settings.screen_off_ms > 60_000
        {
            return Err("invalid temporal settings");
        }
        Ok(Self {
            settings,
            output: vec![None; zones],
            previous: vec![None; zones],
            last: None,
            dark_since: None,
        })
    }

    pub fn reset(&mut self) {
        self.last = None;
        self.dark_since = None;
        self.output.fill(None);
        self.previous.fill(None);
    }

    pub fn apply(&mut self, now: Instant, target: &[Option<Rgb>]) -> &[Option<Rgb>] {
        assert_eq!(target.len(), self.output.len());
        let elapsed = self
            .last
            .replace(now)
            .map(|last| now.saturating_duration_since(last).as_secs_f32() * 1000.);
        let mut delta = 0.;
        let mut brighter = 0.;
        let mut count = 0;
        let mut lit = false;
        for (&next, &previous) in target.iter().zip(&self.previous) {
            if let Some(next) = next {
                lit |= next.into_iter().any(|v| v > 0.008);
                if let Some(previous) = previous {
                    delta += next
                        .into_iter()
                        .zip(previous)
                        .map(|(x, y)| (x - y).abs())
                        .sum::<f32>()
                        / 3.;
                    brighter += luminance(next) - luminance(previous);
                    count += 1;
                }
            }
        }
        let divisor = (count as f32).max(1.);
        let flash =
            self.settings.suppress_flashes && brighter / divisor > self.settings.scene_threshold;
        let scene_change = delta / divisor >= self.settings.scene_threshold && !flash;
        if lit {
            self.dark_since = None;
        } else {
            self.dark_since.get_or_insert(now);
        }
        let screen_off = self.dark_since.is_some_and(|since| {
            now.saturating_duration_since(since)
                >= Duration::from_millis(u64::from(self.settings.screen_off_ms))
        });
        let rates = elapsed.map(|elapsed| {
            let attack = if flash {
                self.settings.attack_ms.max(180.)
            } else {
                self.settings.attack_ms
            };
            let alpha = |tau: f32| {
                if tau == 0. {
                    1.
                } else {
                    -(-elapsed / tau).exp_m1()
                }
            };
            [1., self.settings.dark_multiplier]
                .map(|scale| [alpha(attack * scale), alpha(self.settings.decay_ms * scale)])
        });
        for (&color, displayed) in target.iter().zip(&mut self.output) {
            *displayed = color.map(|color| {
                if screen_off {
                    return [0.; 3];
                }
                let (Some(old), Some(rates)) = (*displayed, rates) else {
                    return color;
                };
                if scene_change {
                    return color;
                }
                let rates = rates[usize::from(luminance(color) < 0.03)];
                std::array::from_fn(|i| {
                    let alpha = rates[usize::from(color[i] <= old[i])];
                    old[i] + alpha * (color[i] - old[i])
                })
            });
        }
        if !flash {
            self.previous.copy_from_slice(target);
        }
        &self.output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoothing_depends_on_elapsed_time() {
        let make = || {
            Filter::new(
                Timing {
                    scene_threshold: 1.,
                    ..Timing::default()
                },
                1,
            )
            .unwrap()
        };
        let mut once = make();
        let mut twice = make();
        let start = Instant::now();
        for filter in [&mut once, &mut twice] {
            filter.apply(start, &[Some([0.1; 3])]);
        }
        twice.apply(start + Duration::from_millis(10), &[Some([0.2; 3])]);
        let now = start + Duration::from_millis(20);
        let a = once.apply(now, &[Some([0.2; 3])])[0].unwrap()[0];
        let b = twice.apply(now, &[Some([0.2; 3])])[0].unwrap()[0];
        assert!((a - b).abs() < 1e-6);
    }

    #[test]
    fn fast_cut_bypasses_smoothing_but_brightness_flash_can_be_suppressed() {
        let start = Instant::now();
        for suppress in [false, true] {
            let mut filter = Filter::new(
                Timing {
                    suppress_flashes: suppress,
                    ..Timing::default()
                },
                1,
            )
            .unwrap();
            filter.apply(start, &[Some([0.01; 3])]);
            let output =
                filter.apply(start + Duration::from_millis(16), &[Some([1.; 3])])[0].unwrap();
            if suppress {
                assert!(output[0] < 0.15);
            } else {
                assert_eq!(output, [1.; 3]);
            }
            filter.reset();
            assert_eq!(filter.apply(start, &[None]), &[None]);
        }
    }
}
